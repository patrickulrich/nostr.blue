//! Issues Service
//!
//! Handles fetching and publishing NIP-34 Git issue events (Kind 1621),
//! status events (Kind 1630-1633), NIP-32 labels (Kind 1985), and NIP-22/1622 comments.
use crate::services::git_hosting::relay_routing::{
    fetch_code_events_multi, fetch_code_events_with_db_merge, publish_code_event,
    repo_relays_for_coordinate, repo_relays_for_naddr, search_code_events,
};
use crate::stores::code_store::{
    apply_label_overlays, cache_issue_events, get_cached_issue, get_cached_repo,
    update_issue_statuses,
};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{decode_event_id, GitComment, Issue, IssueStatus};
use nostr_sdk::prelude::*;

/// Hydrate Kind 1630-1633 statuses and Kind 1985 label overlays for a batch of issue IDs.
async fn hydrate_issue_statuses_and_labels(event_ids: &[EventId], repo_relays: &[String]) {
    if event_ids.is_empty() {
        return;
    }
    let status_filter = Filter::new()
        .kinds(vec![
            Kind::GitStatusOpen,
            Kind::GitStatusApplied,
            Kind::GitStatusClosed,
            Kind::GitStatusDraft,
        ])
        .events(event_ids.to_vec());
    let label_filter = Filter::new().kind(Kind::Label).events(event_ids.to_vec());
    if let Ok(events) =
        fetch_code_events_multi(vec![status_filter, label_filter], repo_relays, FetchProfile::Ui)
            .await
    {
        update_issue_statuses(&events);
        apply_label_overlays(&events);
    }
}

/// Resolve cached repository coordinate & relay hints for an issue event ID.
fn issue_repo_context(issue_id_hex: &str) -> (Option<Coordinate>, Vec<String>) {
    if let Some(issue) = get_cached_issue(issue_id_hex) {
        let relays = repo_relays_for_naddr(&issue.repository_naddr);
        let coord = crate::utils::nip34::decode_naddr(&issue.repository_naddr).ok();
        return (coord, relays);
    }
    (None, Vec::new())
}

/// Fetch an issue by its event ID (hex, note1, or nevent1)
pub async fn fetch_issue(event_ref: &str) -> Result<Issue, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let event_hex = event_id.to_hex();
    let (_, mut relays) = issue_repo_context(&event_hex);
    if let Ok((_, _, _, hint_relays)) = crate::utils::nip34::decode_nevent(event_ref) {
        relays.extend(hint_relays.into_iter().map(|r| r.to_string()));
    }

    if get_cached_issue(&event_hex).is_none() {
        let filter = Filter::new().id(event_id).kind(Kind::GitIssue);
        let events = fetch_code_events_with_db_merge(filter, &relays, FetchProfile::Std)
            .await
            .map_err(|e| format!("Failed to fetch issue: {e}"))?;
        cache_issue_events(&events);
        if let Some(issue) = get_cached_issue(&event_hex) {
            relays.extend(repo_relays_for_naddr(&issue.repository_naddr));
        }
    }

    hydrate_issue_statuses_and_labels(std::slice::from_ref(&event_id), &relays).await;
    get_cached_issue(&event_hex).ok_or_else(|| "Issue not found".to_string())
}

/// Fetch issues for a repository by naddr
pub async fn fetch_repo_issues(naddr: &str) -> Result<Vec<Issue>, String> {
    let (coord, hint_relays) =
        crate::utils::nip34::decode_repo_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let mut relays: Vec<String> = hint_relays.into_iter().map(|r| r.to_string()).collect();
    relays.extend(repo_relays_for_coordinate(&coord));
    fetch_repository_issues_with_relays(&coord, 100, &relays).await
}

/// Fetch issues for a repository coordinate
pub async fn fetch_repository_issues(
    coordinate: &Coordinate,
    limit: usize,
) -> Result<Vec<Issue>, String> {
    let relays = repo_relays_for_coordinate(coordinate);
    fetch_repository_issues_with_relays(coordinate, limit, &relays).await
}

async fn fetch_repository_issues_with_relays(
    coordinate: &Coordinate,
    limit: usize,
    relays: &[String],
) -> Result<Vec<Issue>, String> {
    let filter = Filter::new()
        .kind(Kind::GitIssue)
        .custom_tag(
            SingleLetterTag::from_char('a').unwrap(),
            coordinate.to_string(),
        )
        .limit(limit);
    let events = fetch_code_events_with_db_merge(filter, relays, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch issues: {e}"))?;
    cache_issue_events(&events);
    let event_ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    hydrate_issue_statuses_and_labels(&event_ids, relays).await;
    Ok(events
        .iter()
        .filter_map(|e| get_cached_issue(&e.id.to_hex()).or_else(|| Issue::from_event(e)))
        .collect())
}

/// Fetch issues by author (with status & label hydration)
pub async fn fetch_user_issues(pubkey: &PublicKey, limit: usize) -> Result<Vec<Issue>, String> {
    let filter = Filter::new()
        .kind(Kind::GitIssue)
        .author(*pubkey)
        .limit(limit);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch issues: {e}"))?;
    cache_issue_events(&events);
    let event_ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    hydrate_issue_statuses_and_labels(&event_ids, &[]).await;
    Ok(events
        .iter()
        .filter_map(|e| get_cached_issue(&e.id.to_hex()).or_else(|| Issue::from_event(e)))
        .collect())
}

/// Fetch issues assigned to / referencing a user (tagged with #p), with status hydration
pub async fn fetch_issues_assigned_to(
    pubkey: &PublicKey,
    limit: usize,
) -> Result<Vec<Issue>, String> {
    let filter = Filter::new()
        .kind(Kind::GitIssue)
        .custom_tag(SingleLetterTag::from_char('p').unwrap(), pubkey.to_hex())
        .limit(limit);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch assigned issues: {e}"))?;
    cache_issue_events(&events);
    let event_ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    hydrate_issue_statuses_and_labels(&event_ids, &[]).await;
    Ok(events
        .iter()
        .filter_map(|e| get_cached_issue(&e.id.to_hex()).or_else(|| Issue::from_event(e)))
        .collect())
}

/// Fetches issues mentioning the given pubkey.
pub async fn fetch_issues_mentioning(
    pubkey: &PublicKey,
    limit: usize,
) -> Result<Vec<Issue>, String> {
    fetch_issues_assigned_to(pubkey, limit).await
}

/// Search issues by text (NIP-50 search relays + status hydration)
pub async fn search_issues(query: Option<&str>, limit: usize) -> Result<Vec<Issue>, String> {
    let mut filter = Filter::new().kind(Kind::GitIssue).limit(limit);
    if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
        filter = filter.search(q);
    }
    let events = search_code_events(filter)
        .await
        .map_err(|e| format!("Failed to search issues: {e}"))?;
    cache_issue_events(&events);
    let event_ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    hydrate_issue_statuses_and_labels(&event_ids, &[]).await;
    Ok(events
        .iter()
        .filter_map(|e| get_cached_issue(&e.id.to_hex()).or_else(|| Issue::from_event(e)))
        .collect())
}

/// Publish a new issue (Kind 1621) including `r` EUC tag when cached on the repo.
pub async fn publish_issue(
    repository: &Coordinate,
    subject: Option<&str>,
    content: &str,
    labels: &[&str],
    assignees: &[&str],
) -> Result<EventId, String> {
    use nostr::nips::nip34::GitIssue;
    let issue = GitIssue {
        repository: repository.clone(),
        content: content.to_string(),
        subject: subject.map(|s| s.to_string()),
        labels: labels
            .iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect(),
    };
    let mut builder = issue.into_event_builder();

    // Include `r` EUC tag if present on cached repo announcement.
    let coord_key = format!(
        "{}:{}:{}",
        repository.kind.as_u16(),
        repository.public_key.to_hex(),
        repository.identifier
    );
    if let Some(repo) = get_cached_repo(&coord_key)
        && let Some(ref euc) = repo.euc
    {
        builder = builder.tag(Tag::custom("r", [euc.clone()]));
    }

    // Validate all assignees upfront
    let mut invalid_assignees = Vec::new();
    let mut parsed_assignees = Vec::new();
    for assignee_hex in assignees {
        match PublicKey::parse(assignee_hex) {
            Ok(pk) => parsed_assignees.push(pk),
            Err(_) => invalid_assignees.push(*assignee_hex),
        }
    }
    if !invalid_assignees.is_empty() {
        return Err(format!(
            "Invalid assignee keys: {}",
            invalid_assignees.join(", ")
        ));
    }
    for pk in &parsed_assignees {
        builder = builder.tag(Tag::public_key(*pk));
    }
    builder = builder.tag(Tag::custom(
        "alt",
        [format!("Git issue: {}", subject.unwrap_or("Untitled"))],
    ));
    publish_issue_builder(repository, builder).await
}

async fn publish_issue_builder(
    repository: &Coordinate,
    builder: EventBuilder,
) -> Result<EventId, String> {
    let relays = repo_relays_for_coordinate(repository);
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    cache_issue_events(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Publish a new issue with additional Nostr options tags (CW, NIP-70 protected, zap splits, etc.)
pub async fn publish_issue_with_tags(
    repository: &Coordinate,
    subject: Option<&str>,
    content: &str,
    labels: &[&str],
    assignees: &[&str],
    extra_tags: &[Tag],
) -> Result<EventId, String> {
    let mut parsed_assignees = Vec::with_capacity(assignees.len());
    for assignee in assignees {
        let trimmed = assignee.trim();
        if trimmed.is_empty() {
            continue;
        }
        let pk = PublicKey::parse(trimmed)
            .map_err(|e| format!("Invalid assignee pubkey '{trimmed}': {e}"))?;
        parsed_assignees.push(pk);
    }

    let mut builder = EventBuilder::new(Kind::GitIssue, content)
        .tag(Tag::coordinate(repository.clone(), None))
        .tag(Tag::public_key(repository.public_key));

    if let Some(s) = subject.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("subject", [s]));
    }
    for label in labels {
        let cleaned = label.trim().to_ascii_lowercase();
        if !cleaned.is_empty() {
            builder = builder.tag(Tag::hashtag(cleaned));
        }
    }
    for pk in &parsed_assignees {
        builder = builder.tag(Tag::public_key(*pk));
    }
    builder = builder
        .tag(Tag::custom(
            "alt",
            [format!("Git issue: {}", subject.unwrap_or("Untitled"))],
        ))
        .tags(extra_tags.iter().cloned());

    publish_issue_builder(repository, builder).await
}

/// Update issue status (Kind 1630-1633) with NIP-34 `"root"` marker, `a`, `p`, and `k`.
pub async fn update_issue_status(
    issue_id: EventId,
    status: IssueStatus,
) -> Result<EventId, String> {
    let issue_hex = issue_id.to_hex();
    let cached = get_cached_issue(&issue_hex);
    let (repo_coord, relays) = issue_repo_context(&issue_hex);

    let mut builder = EventBuilder::new(status.to_kind(), "").tag(Tag::custom(
        "e",
        [issue_hex, String::new(), "root".to_string()],
    ));
    if let Some(ref coord) = repo_coord {
        builder = builder
            .tag(Tag::coordinate(coord.clone(), None))
            .tag(Tag::public_key(coord.public_key));
    }
    if let Some(ref issue) = cached
        && let Ok(author_pk) = PublicKey::from_hex(&issue.pubkey)
    {
        builder = builder.tag(Tag::public_key(author_pk));
    }
    builder = builder
        .tag(Tag::custom("k", [Kind::GitIssue.as_u16().to_string()]))
        .tag(Tag::custom("alt", [format!("Issue status: {}", status.label())]));

    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    update_issue_statuses(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Publish a NIP-32 Label Overlay (Kind 1985) on an issue or PR.
pub async fn publish_label_overlay(
    target_event_id: EventId,
    repository: Option<&Coordinate>,
    labels: &[&str],
) -> Result<EventId, String> {
    let clean: Vec<String> = labels
        .iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    if clean.is_empty() {
        return Err("At least one label is required".to_string());
    }
    let mut builder = EventBuilder::new(Kind::Label, "")
        .tag(Tag::event(target_event_id))
        .tag(Tag::custom("L", ["#t"]));
    for lbl in &clean {
        builder = builder.tag(Tag::custom("l", [lbl.as_str(), "#t"]));
    }
    let relays = if let Some(coord) = repository {
        builder = builder.tag(Tag::coordinate(coord.clone(), None));
        repo_relays_for_coordinate(coord)
    } else {
        Vec::new()
    };
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    apply_label_overlays(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Publish a comment on an issue (NIP-22 Comment, Kind 1111)
pub async fn publish_issue_comment(
    issue_id: EventId,
    issue_author: PublicKey,
    repository: Option<&Coordinate>,
    content: &str,
) -> Result<EventId, String> {
    use nostr::nips::nip22::CommentTarget;
    let root_target = CommentTarget::event(issue_id, Kind::GitIssue, Some(issue_author), None);
    let comment_to = CommentTarget::event(issue_id, Kind::GitIssue, Some(issue_author), None);
    let mut builder = CommentBuilder::new(content, comment_to)
        .root(root_target)
        .into_event_builder();
    let (resolved_coord, relays) = if let Some(coord) = repository {
        (Some(coord.clone()), repo_relays_for_coordinate(coord))
    } else {
        issue_repo_context(&issue_id.to_hex())
    };
    if let Some(coord) = resolved_coord {
        builder = builder.tag(Tag::coordinate(coord, None));
    }
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    Ok(event.id)
}

/// Fetch comments for an issue (reads both NIP-22 Kind 1111 and legacy NIP-34 Kind 1622)
pub async fn fetch_issue_comments(issue_id: EventId) -> Result<Vec<GitComment>, String> {
    let (_, relays) = issue_repo_context(&issue_id.to_hex());
    let filter_upper = Filter::new()
        .kinds(vec![Kind::Comment, Kind::GitReply])
        .custom_tag(SingleLetterTag::from_char('E').unwrap(), issue_id.to_hex());
    let filter_lower = Filter::new()
        .kinds(vec![Kind::Comment, Kind::GitReply])
        .event(issue_id);
    let events =
        fetch_code_events_multi(vec![filter_upper, filter_lower], &relays, FetchProfile::Std)
            .await
            .map_err(|e| format!("Failed to fetch comments: {e}"))?;
    let mut comments: Vec<GitComment> = events
        .iter()
        .filter_map(GitComment::from_event)
        .collect();
    comments.sort_by_key(|c| c.created_at);
    Ok(comments)
}

/// Publish issue by naddr string
pub async fn publish_issue_by_naddr(
    naddr: &str,
    subject: Option<&str>,
    content: &str,
    labels: &[&str],
    assignees: &[&str],
) -> Result<String, String> {
    publish_issue_by_naddr_with_tags(naddr, subject, content, labels, assignees, &[]).await
}

/// Publish issue by naddr string with additional Nostr options tags
pub async fn publish_issue_by_naddr_with_tags(
    naddr: &str,
    subject: Option<&str>,
    content: &str,
    labels: &[&str],
    assignees: &[&str],
    extra_tags: &[Tag],
) -> Result<String, String> {
    use crate::utils::nip34::decode_naddr;
    let coord = decode_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let result =
        publish_issue_with_tags(&coord, subject, content, labels, assignees, extra_tags).await?;
    Ok(result.to_hex())
}

/// Update issue status by event ID string
pub async fn update_issue_status_by_id(
    event_ref: &str,
    status: IssueStatus,
) -> Result<String, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let result = update_issue_status(event_id, status).await?;
    Ok(result.to_hex())
}

/// Publish comment on issue by event ID string (auto-attaches cached repo `a` coordinate)
pub async fn publish_comment_by_id(
    event_ref: &str,
    author_hex: &str,
    content: &str,
) -> Result<String, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let author =
        PublicKey::from_hex(author_hex).map_err(|e| format!("Invalid author pubkey: {e}"))?;
    let (repo_coord, _) = issue_repo_context(&event_id.to_hex());
    let result = publish_issue_comment(event_id, author, repo_coord.as_ref(), content).await?;
    Ok(result.to_hex())
}

/// Fetch comments for issue by event ID string
pub async fn fetch_comments_by_id(event_ref: &str) -> Result<Vec<GitComment>, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    fetch_issue_comments(event_id).await
}
