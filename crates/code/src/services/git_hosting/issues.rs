//! Issues Service
//!
//! Handles fetching and publishing NIP-34 Git issue events (Kind 1621),
//! status events (Kind 1630-1633), NIP-32 labels (Kind 1985), and NIP-22/1622 comments.
use nostrblue_protocol::CompactSortExt;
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

async fn publish_issue_builder(
    repository: &Coordinate,
    builder: EventBuilder,
) -> Result<EventId, String> {
    let relays = repo_relays_for_coordinate(repository);
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    cache_issue_events(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Build a NIP-34 Git issue (`Kind 1621`) event builder via typed `nostr::nips::nip34::GitIssue`,
/// attaching the repository's `r` EUC tag (when provided), assignees, `alt`, and extra tags.
fn build_issue_event_builder(
    repository: &Coordinate,
    subject: Option<&str>,
    content: &str,
    labels: &[&str],
    assignees: &[PublicKey],
    euc: Option<&str>,
    extra_tags: &[Tag],
) -> EventBuilder {
    use nostr::nips::nip34::{GitIssue, Nip34Tag};
    let clean_subject = subject
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let issue = GitIssue {
        repository: repository.clone(),
        content: content.to_string(),
        subject: clean_subject.clone(),
        labels: labels
            .iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect(),
    };
    let mut builder = issue.into_event_builder();

    if let Some(euc_val) = euc.map(str::trim).filter(|s| !s.is_empty()) {
        let euc_tag = std::str::FromStr::from_str(euc_val)
            .map(|sha1| Tag::from(Nip34Tag::Reference(sha1)))
            .unwrap_or_else(|_| Tag::custom("r", [euc_val.to_string()]));
        builder = builder.tag(euc_tag);
    }
    for pk in assignees {
        builder = builder.tag(Tag::public_key(*pk));
    }
    builder
        .tag(Tag::custom(
            "alt",
            [format!(
                "Git issue: {}",
                clean_subject.as_deref().unwrap_or("Untitled")
            )],
        ))
        .tags(extra_tags.iter().cloned())
}

/// Publish a new issue (Kind 1621) including the cached repository's `r` EUC tag
/// and optional Nostr options tags (CW, NIP-70 protected, zap splits, etc.).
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

    let coord_key = format!(
        "{}:{}:{}",
        repository.kind.as_u16(),
        repository.public_key.to_hex(),
        repository.identifier
    );
    let euc = get_cached_repo(&coord_key).and_then(|repo| repo.euc);

    let builder = build_issue_event_builder(
        repository,
        subject,
        content,
        labels,
        &parsed_assignees,
        euc.as_deref(),
        extra_tags,
    );
    publish_issue_builder(repository, builder).await
}

/// Build a NIP-34 issue status event (Kind 1630-1633) with `"root"` marker,
/// `a`, `p`, optional `r` (earliest unique commit), and `k` tags.
pub(crate) fn build_issue_status_event_builder(
    issue_id: EventId,
    status: IssueStatus,
    repo_coord: Option<&Coordinate>,
    issue_author: Option<PublicKey>,
    euc: Option<&str>,
) -> EventBuilder {
    use nostr::nips::nip34::Nip34Tag;
    let mut builder = EventBuilder::new(status.to_kind(), "").tag(Tag::custom(
        "e",
        [issue_id.to_hex(), String::new(), "root".to_string()],
    ));
    if let Some(coord) = repo_coord {
        builder = builder
            .tag(Tag::coordinate(coord.clone(), None))
            .tag(Tag::public_key(coord.public_key));
    }
    if let Some(author_pk) = issue_author {
        builder = builder.tag(Tag::public_key(author_pk));
    }
    if let Some(euc_val) = euc.map(str::trim).filter(|s| !s.is_empty()) {
        let euc_tag = std::str::FromStr::from_str(euc_val)
            .map(|sha1| Tag::from(Nip34Tag::Reference(sha1)))
            .unwrap_or_else(|_| Tag::custom("r", [euc_val.to_string()]));
        builder = builder.tag(euc_tag);
    }
    builder
        .tag(Tag::custom("k", [Kind::GitIssue.as_u16().to_string()]))
        .tag(Tag::custom("alt", [format!("Issue status: {}", status.label())]))
}

/// Update issue status (Kind 1630-1633) with NIP-34 `"root"` marker, `a`, `p`, `r` (EUC), and `k`.
pub async fn update_issue_status(
    issue_id: EventId,
    status: IssueStatus,
) -> Result<EventId, String> {
    let issue_hex = issue_id.to_hex();
    let cached = get_cached_issue(&issue_hex);
    let (repo_coord, relays) = issue_repo_context(&issue_hex);
    let issue_author = cached
        .as_ref()
        .and_then(|issue| PublicKey::from_hex(&issue.pubkey).ok());
    let euc = repo_coord.as_ref().and_then(|coord| {
        let coord_key = format!(
            "{}:{}:{}",
            coord.kind.as_u16(),
            coord.public_key.to_hex(),
            coord.identifier
        );
        get_cached_repo(&coord_key).and_then(|repo| repo.euc)
    });

    let builder = build_issue_status_event_builder(
        issue_id,
        status,
        repo_coord.as_ref(),
        issue_author,
        euc.as_deref(),
    );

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
    use nostr::nips::nip32::Nip32Tag;
    let mut builder = EventBuilder::new(Kind::Label, "")
        .tag(Tag::event(target_event_id))
        .tag(Tag::from(Nip32Tag::LabelNamespace("#t".to_string())));
    for lbl in &clean {
        builder = builder.tag(Tag::from(Nip32Tag::Label {
            value: lbl.clone(),
            namespace: "#t".to_string(),
        }));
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
    let builder = CommentBuilder::new(content, comment_to)
        .root(root_target)
        .into_event_builder();
    let (_resolved_coord, relays) = if let Some(coord) = repository {
        (Some(coord.clone()), repo_relays_for_coordinate(coord))
    } else {
        issue_repo_context(&issue_id.to_hex())
    };
    // Do NOT attach the repository coordinate as a lowercase `a` tag: in NIP-22
    // `kind:1111`, lowercase `a` declares the direct parent (which is the issue
    // `e`, not the repository). We still publish to `relays` resolved above.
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
    comments.sort_compact_by_key(|c| c.created_at);
    Ok(comments)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_issue_event_builder_includes_euc_and_git_issue_tags() {
        let owner_keys = Keys::generate();
        let owner = owner_keys.public_key();
        let assignee = Keys::generate().public_key();
        let repo = Coordinate::new(Kind::GitRepoAnnouncement, owner).identifier("demo-repo");
        let euc = "0123456789abcdef0123456789abcdef01234567";
        let extra = Tag::custom("content-warning", ["spoiler"]);

        let builder = build_issue_event_builder(
            &repo,
            Some("  Bug report  "),
            "Steps to reproduce",
            &[" Bug ", ""],
            &[assignee],
            Some(euc),
            &[extra],
        );
        let signed = builder.finalize(&owner_keys).unwrap();
        assert_eq!(signed.kind, Kind::GitIssue);
        assert_eq!(signed.content, "Steps to reproduce");

        let tags: Vec<Vec<String>> = signed
            .tags
            .iter()
            .map(|t| t.as_slice().to_vec())
            .collect();
        assert!(tags.iter().any(|t| t.first().map(String::as_str) == Some("subject")
            && t.get(1).map(String::as_str) == Some("Bug report")));
        assert!(tags.iter().any(|t| t.first().map(String::as_str) == Some("t")
            && t.get(1).map(String::as_str) == Some("bug")));
        assert!(tags.iter().any(|t| t.first().map(String::as_str) == Some("r")
            && t.get(1).map(String::as_str) == Some(euc)));
        assert!(tags.iter().any(|t| t.first().map(String::as_str) == Some("p")
            && t.get(1).map(String::as_str) == Some(&assignee.to_hex())));
        assert!(tags.iter().any(|t| t.first().map(String::as_str) == Some("content-warning")));
    }

    #[test]
    fn build_issue_status_event_builder_includes_euc_r_tag_across_1630_to_1633() {
        let owner_keys = Keys::generate();
        let author_keys = Keys::generate();
        let repo =
            Coordinate::new(Kind::GitRepoAnnouncement, owner_keys.public_key()).identifier("demo");
        let issue = EventBuilder::new(Kind::GitIssue, "body")
            .finalize(&author_keys)
            .unwrap();
        let euc = "0123456789abcdef0123456789abcdef01234567";

        for status in [
            IssueStatus::Open,
            IssueStatus::Applied,
            IssueStatus::Closed,
            IssueStatus::Draft,
        ] {
            let signed = build_issue_status_event_builder(
                issue.id,
                status,
                Some(&repo),
                Some(author_keys.public_key()),
                Some(euc),
            )
            .finalize(&owner_keys)
            .unwrap();
            assert_eq!(signed.kind, status.to_kind());
            let tags: Vec<Vec<String>> = signed
                .tags
                .iter()
                .map(|t| t.as_slice().to_vec())
                .collect();
            assert!(
                tags.iter().any(|t| t.first().map(String::as_str) == Some("r")
                    && t.get(1).map(String::as_str) == Some(euc)),
                "status {:?} must include ['r', earliestUniqueCommit]",
                status
            );
            assert!(tags.iter().any(|t| t.first().map(String::as_str) == Some("e")
                && t.get(1).map(String::as_str) == Some(&issue.id.to_hex())
                && t.get(3).map(String::as_str) == Some("root")));
        }
    }
}
