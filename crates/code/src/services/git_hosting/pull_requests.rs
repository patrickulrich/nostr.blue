//! Pull Requests Service
//!
//! Handles fetching and publishing NIP-34 Git Patches (Kind 1617), branch-based
//! Pull Requests (Kind 1618), PR Updates (Kind 1619), status events (1630-1633),
//! NIP-32 label overlays (1985), and NIP-22/1622 general + inline diff comments.
use nostrblue_protocol::CompactSortExt;
use crate::services::git_hosting::relay_routing::{
    fetch_code_events_multi, fetch_code_events_with_db_merge, publish_code_event,
    repo_relays_for_coordinate, repo_relays_for_naddr, search_code_events,
};
use crate::stores::code_store::{
    apply_label_overlays, apply_pr_updates, cache_pr_events, get_cached_pr, get_cached_repo,
    update_pr_statuses,
};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{
    decode_event_id, GitComment, IssueStatus, PullRequest, REVIEW_LABEL_NAMESPACE,
};
use nostr_sdk::prelude::*;

fn normalize_sha1(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(trimmed)
    } else {
        Err(format!("Invalid 40-character SHA-1 commit hash: {raw}"))
    }
}

fn pr_repo_context(pr_id_hex: &str) -> (Option<Coordinate>, Vec<String>) {
    if let Some(pr) = get_cached_pr(pr_id_hex) {
        let relays = repo_relays_for_naddr(&pr.repository_naddr);
        let coord = crate::utils::nip34::decode_naddr(&pr.repository_naddr).ok();
        return (coord, relays);
    }
    (None, Vec::new())
}

/// Fetch status events (1630-1633), PR updates (1619), and label overlays (1985)
/// for a batch of PR event IDs and apply them to the cache.
async fn hydrate_pr_metadata(event_ids: &[EventId], repo_relays: &[String]) {
    if event_ids.is_empty() {
        return;
    }
    let hex_ids: Vec<String> = event_ids.iter().map(|id| id.to_hex()).collect();
    let status_filter = Filter::new()
        .kinds(vec![
            Kind::GitStatusOpen,
            Kind::GitStatusApplied,
            Kind::GitStatusClosed,
            Kind::GitStatusDraft,
        ])
        .events(event_ids.to_vec());
    let updates_upper = Filter::new()
        .kind(Kind::GitPullRequestUpdate)
        .custom_tags(SingleLetterTag::from_char('E').unwrap(), hex_ids);
    let updates_lower = Filter::new()
        .kind(Kind::GitPullRequestUpdate)
        .events(event_ids.to_vec());
    let label_filter = Filter::new().kind(Kind::Label).events(event_ids.to_vec());

    if let Ok(events) = fetch_code_events_multi(
        vec![status_filter, updates_upper, updates_lower, label_filter],
        repo_relays,
        FetchProfile::Ui,
    )
    .await
    {
        apply_pr_updates(&events);
        update_pr_statuses(&events);
        apply_label_overlays(&events);
    }
}

/// Fetch a pull request (Kind 1617 or Kind 1618) by its event ID (hex, note1, or nevent1)
pub async fn fetch_pull_request(event_ref: &str) -> Result<PullRequest, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let event_hex = event_id.to_hex();
    let (_, mut relays) = pr_repo_context(&event_hex);
    if let Ok((_, _, _, hint_relays)) = crate::utils::nip34::decode_nevent(event_ref) {
        relays.extend(hint_relays.into_iter().map(|r| r.to_string()));
    }

    if get_cached_pr(&event_hex).is_none() {
        let filter = Filter::new()
            .id(event_id)
            .kinds(vec![Kind::GitPatch, Kind::GitPullRequest]);
        let events = fetch_code_events_with_db_merge(filter, &relays, FetchProfile::Std)
            .await
            .map_err(|e| format!("Failed to fetch pull request: {e}"))?;
        cache_pr_events(&events);
        if let Some(pr) = get_cached_pr(&event_hex) {
            relays.extend(repo_relays_for_naddr(&pr.repository_naddr));
        }
    }

    hydrate_pr_metadata(std::slice::from_ref(&event_id), &relays).await;
    get_cached_pr(&event_hex).ok_or_else(|| "Pull request not found".to_string())
}

/// Fetch pull requests (1617 + 1618) for a repository by naddr
pub async fn fetch_repo_prs(naddr: &str) -> Result<Vec<PullRequest>, String> {
    let (coord, hint_relays) =
        crate::utils::nip34::decode_repo_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let mut relays: Vec<String> = hint_relays.into_iter().map(|r| r.to_string()).collect();
    relays.extend(repo_relays_for_coordinate(&coord));
    fetch_repository_prs_with_relays(&coord, 100, &relays).await
}

async fn fetch_repository_prs_with_relays(
    coordinate: &Coordinate,
    limit: usize,
    relays: &[String],
) -> Result<Vec<PullRequest>, String> {
    let filter = Filter::new()
        .kinds(vec![Kind::GitPatch, Kind::GitPullRequest])
        .custom_tag(
            SingleLetterTag::from_char('a').unwrap(),
            coordinate.to_string(),
        )
        .limit(limit);
    let events = fetch_code_events_with_db_merge(filter, relays, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch pull requests: {e}"))?;
    cache_pr_events(&events);
    let event_ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    hydrate_pr_metadata(&event_ids, relays).await;
    Ok(events
        .iter()
        .filter_map(|e| get_cached_pr(&e.id.to_hex()).or_else(|| PullRequest::from_event(e)))
        .collect())
}

/// Fetch PRs assigned to / referencing a user (tagged with #p)
pub async fn fetch_prs_assigned_to(
    pubkey: &PublicKey,
    limit: usize,
) -> Result<Vec<PullRequest>, String> {
    let filter = Filter::new()
        .kinds(vec![Kind::GitPatch, Kind::GitPullRequest])
        .custom_tag(SingleLetterTag::from_char('p').unwrap(), pubkey.to_hex())
        .limit(limit);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch assigned PRs: {e}"))?;
    cache_pr_events(&events);
    let event_ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    hydrate_pr_metadata(&event_ids, &[]).await;
    Ok(events
        .iter()
        .filter_map(|e| get_cached_pr(&e.id.to_hex()).or_else(|| PullRequest::from_event(e)))
        .collect())
}

/// Search PRs (1617 + 1618) by text via NIP-50 search relays
pub async fn search_prs(query: Option<&str>, limit: usize) -> Result<Vec<PullRequest>, String> {
    let mut filter = Filter::new()
        .kinds(vec![Kind::GitPatch, Kind::GitPullRequest])
        .limit(limit);
    if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
        filter = filter.search(q);
    }
    let events = search_code_events(filter)
        .await
        .map_err(|e| format!("Failed to search pull requests: {e}"))?;
    cache_pr_events(&events);
    let event_ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    hydrate_pr_metadata(&event_ids, &[]).await;
    Ok(events
        .iter()
        .filter_map(|e| get_cached_pr(&e.id.to_hex()).or_else(|| PullRequest::from_event(e)))
        .collect())
}

/// Fetch pull requests by author (returning hydrated cached entries with statuses & updates)
pub async fn fetch_user_prs(pubkey: &PublicKey, limit: usize) -> Result<Vec<PullRequest>, String> {
    let filter = Filter::new()
        .kinds(vec![Kind::GitPatch, Kind::GitPullRequest])
        .author(*pubkey)
        .limit(limit);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch pull requests: {e}"))?;
    cache_pr_events(&events);
    let event_ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    hydrate_pr_metadata(&event_ids, &[]).await;
    Ok(events
        .iter()
        .filter_map(|e| get_cached_pr(&e.id.to_hex()).or_else(|| PullRequest::from_event(e)))
        .collect())
}

fn parse_linked_issue_ids(closes_issues: &[&str]) -> Result<Vec<EventId>, String> {
    let mut invalid_ids = Vec::new();
    let mut parsed_issue_ids = Vec::new();
    for issue_id in closes_issues {
        if let Ok(eid) = decode_event_id(issue_id) {
            parsed_issue_ids.push(eid);
        } else {
            invalid_ids.push(*issue_id);
        }
    }
    if !invalid_ids.is_empty() {
        return Err(format!("Invalid issue IDs: {}", invalid_ids.join(", ")));
    }
    Ok(parsed_issue_ids)
}

async fn publish_pr_builder(
    repository: &Coordinate,
    builder: EventBuilder,
) -> Result<EventId, String> {
    let relays = repo_relays_for_coordinate(repository);
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    cache_pr_events(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Build a NIP-34 Kind 1617 patch `EventBuilder`.
///
/// Per NIP-34, root patches carry `["t", "root"]` unless the caller already
/// supplied a structural root tag (`root` / `root-revision`) or an `e` `reply`
/// tag indicating a follow-up patch in a series.
#[allow(clippy::too_many_arguments)]
fn build_patch_event_builder(
    repository: &Coordinate,
    euc: Option<&str>,
    content: &str,
    commit: Option<&str>,
    parent_commit: Option<&str>,
    is_cover_letter: bool,
    labels: &[&str],
    closes_issues: &[&str],
    branch_name: Option<&str>,
    extra_tags: &[Tag],
) -> Result<EventBuilder, String> {
    let parsed_issue_ids = parse_linked_issue_ids(closes_issues)?;
    let mut builder = EventBuilder::new(Kind::GitPatch, content)
        .tag(Tag::coordinate(repository.clone(), None))
        .tag(Tag::public_key(repository.public_key));

    if let Some(euc_val) = euc.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("r", [euc_val.to_string()]));
    }
    if let Some(hash) = commit.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("commit", [hash]));
    }
    if let Some(hash) = parent_commit.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("parent-commit", [hash]));
    }

    let extra_has_structural_root_or_reply = extra_tags.iter().any(|tag| {
        let slice = tag.as_slice();
        match slice.first().map(String::as_str) {
            Some("t") => slice
                .get(1)
                .map(|v| v.trim().to_ascii_lowercase())
                .is_some_and(|v| matches!(v.as_str(), "root" | "root-revision")),
            Some("e") => slice.get(3).map(String::as_str) == Some("reply"),
            _ => false,
        }
    });
    let labels_have_structural_root = labels.iter().any(|l| {
        let lowered = l.trim().to_ascii_lowercase();
        matches!(lowered.as_str(), "root" | "root-revision")
    });
    if !extra_has_structural_root_or_reply && !labels_have_structural_root {
        builder = builder.tag(Tag::hashtag("root"));
    }

    if is_cover_letter {
        builder = builder.tag(Tag::hashtag("cover-letter"));
    }
    for label in labels {
        let cleaned = label.trim().to_ascii_lowercase();
        if !cleaned.is_empty() {
            builder = builder.tag(Tag::hashtag(cleaned));
        }
    }
    for eid in &parsed_issue_ids {
        builder = builder.tag(Tag::custom(
            "e",
            [eid.to_hex(), String::new(), "closes".to_string()],
        ));
    }
    if let Some(name) = branch_name.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("branch-name", [name]));
    }
    Ok(builder
        .tag(Tag::custom("alt", ["Git patch submission"]))
        .tags(extra_tags.iter().cloned()))
}

/// Publish a patch (Kind 1617) with extra Nostr options tags
#[allow(clippy::too_many_arguments)]
pub async fn publish_patch_with_tags(
    repository: &Coordinate,
    content: &str,
    commit: Option<&str>,
    parent_commit: Option<&str>,
    is_cover_letter: bool,
    labels: &[&str],
    closes_issues: &[&str],
    branch_name: Option<&str>,
    extra_tags: &[Tag],
) -> Result<EventId, String> {
    let coord_key = format!(
        "{}:{}:{}",
        Kind::GitRepoAnnouncement.as_u16(),
        repository.public_key.to_hex(),
        repository.identifier
    );
    let euc = get_cached_repo(&coord_key).and_then(|repo| repo.euc);
    let builder = build_patch_event_builder(
        repository,
        euc.as_deref(),
        content,
        commit,
        parent_commit,
        is_cover_letter,
        labels,
        closes_issues,
        branch_name,
        extra_tags,
    )?;

    publish_pr_builder(repository, builder).await
}

/// Publish a branch-based PR (Kind 1618) with extra Nostr options tags
#[allow(clippy::too_many_arguments)]
pub async fn publish_pull_request_with_tags(
    repository: &Coordinate,
    subject: &str,
    content: &str,
    current_commit: &str,
    clone_urls: &[&str],
    branch_name: Option<&str>,
    merge_base: Option<&str>,
    labels: &[&str],
    closes_issues: &[&str],
    extra_tags: &[Tag],
) -> Result<EventId, String> {
    let commit_hex = normalize_sha1(current_commit)?;
    let merge_base_hex = match merge_base.map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => Some(normalize_sha1(h)?),
        None => None,
    };
    let parsed_clones: Vec<String> = clone_urls
        .iter()
        .filter_map(|u| url::Url::parse(u.trim()).ok().map(|parsed| parsed.to_string()))
        .collect();
    if parsed_clones.is_empty() {
        return Err("At least one valid clone URL is required for a branch Pull Request".into());
    }
    let parsed_issue_ids = parse_linked_issue_ids(closes_issues)?;

    let mut builder = EventBuilder::new(Kind::GitPullRequest, content)
        .tag(Tag::coordinate(repository.clone(), None))
        .tag(Tag::public_key(repository.public_key))
        .tag(Tag::custom("c", [commit_hex]))
        .tag(Tag::custom("clone", parsed_clones));

    let subj = subject.trim();
    if !subj.is_empty() {
        builder = builder.tag(Tag::custom("subject", [subj]));
    }
    if let Some(branch) = branch_name.map(str::trim).filter(|b| !b.is_empty()) {
        builder = builder.tag(Tag::custom("branch-name", [branch]));
    }
    if let Some(mb) = merge_base_hex {
        builder = builder.tag(Tag::custom("merge-base", [mb]));
    }
    for label in labels {
        let l = label.trim().to_ascii_lowercase();
        if !l.is_empty() {
            builder = builder.tag(Tag::hashtag(l));
        }
    }
    for eid in &parsed_issue_ids {
        builder = builder.tag(Tag::custom(
            "e",
            [eid.to_hex(), String::new(), "closes".to_string()],
        ));
    }
    builder = builder
        .tag(Tag::custom("alt", [format!("Pull request: {subj}")]))
        .tags(extra_tags.iter().cloned());

    publish_pr_builder(repository, builder).await
}

/// Publish a NIP-34 PR Update event (Kind 1619) with spec-compliant `E`/`P`/`c`/`clone`/`merge-base`.
pub async fn publish_pr_update(
    pr_id: EventId,
    repository: &Coordinate,
    content: &str,
    commit: Option<&str>,
    parent_commit: Option<&str>,
) -> Result<EventId, String> {
    let pr_hex = pr_id.to_hex();
    let cached_pr = get_cached_pr(&pr_hex);
    let pr_author = cached_pr
        .as_ref()
        .and_then(|p| PublicKey::from_hex(&p.pubkey).ok())
        .or_else(|| {
            crate::stores::auth_store::get_pubkey().and_then(|pk| PublicKey::from_hex(&pk).ok())
        });

    let mut builder = EventBuilder::new(Kind::GitPullRequestUpdate, content)
        .tag(Tag::coordinate(repository.clone(), None))
        .tag(Tag::public_key(repository.public_key))
        .tag(Tag::custom("E", [pr_hex]));
    if let Some(author) = pr_author {
        builder = builder.tag(Tag::custom("P", [author.to_hex()]));
    }
    if let Some(hash) = commit.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = normalize_sha1(hash).unwrap_or_else(|_| hash.to_string());
        builder = builder.tag(Tag::custom("c", [normalized]));
    }
    if let Some(pr) = cached_pr.as_ref() {
        let clones: Vec<String> = pr
            .clone_urls
            .iter()
            .filter_map(|u| url::Url::parse(u.trim()).ok().map(|p| p.to_string()))
            .collect();
        if !clones.is_empty() {
            builder = builder.tag(Tag::custom("clone", clones));
        }
    }
    if let Some(hash) = parent_commit.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = normalize_sha1(hash).unwrap_or_else(|_| hash.to_string());
        builder = builder.tag(Tag::custom("merge-base", [normalized]));
    }

    builder = builder.tag(Tag::custom("alt", ["Pull request update"]));
    let relays = repo_relays_for_coordinate(repository);
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    apply_pr_updates(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Publish a PR update by event ID and naddr strings
pub async fn publish_pr_update_by_id(
    event_ref: &str,
    naddr: &str,
    content: &str,
    commit: Option<&str>,
    parent_commit: Option<&str>,
) -> Result<String, String> {
    use crate::utils::nip34::decode_naddr;
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let coord = decode_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let result = publish_pr_update(event_id, &coord, content, commit, parent_commit).await?;
    Ok(result.to_hex())
}

/// Update PR status (Kind 1630-1633) with NIP-34 `"root"` marker, `a`, `p`, `k`, and optional `merge-commit`.
pub async fn update_pr_status(pr_id: EventId, status: IssueStatus) -> Result<EventId, String> {
    update_pr_status_with_commit(pr_id, status, None).await
}

/// Build a NIP-34 PR status event (Kind 1630-1633) with `"root"` marker, `a`, `p`,
/// optional `r` (earliest unique commit), `k`, and optional `merge-commit`.
pub(crate) fn build_pr_status_event_builder(
    pr_id: EventId,
    status: IssueStatus,
    repo_coord: Option<&Coordinate>,
    pr_author: Option<PublicKey>,
    pr_kind: Option<u16>,
    euc: Option<&str>,
    merge_commit: Option<&str>,
) -> EventBuilder {
    use nostr::nips::nip34::Nip34Tag;
    let mut builder = EventBuilder::new(status.to_kind(), "").tag(Tag::custom(
        "e",
        [pr_id.to_hex(), String::new(), "root".to_string()],
    ));
    if let Some(coord) = repo_coord {
        builder = builder
            .tag(Tag::coordinate(coord.clone(), None))
            .tag(Tag::public_key(coord.public_key));
    }
    if let Some(author_pk) = pr_author {
        builder = builder.tag(Tag::public_key(author_pk));
    }
    if let Some(kind_num) = pr_kind {
        builder = builder.tag(Tag::custom("k", [kind_num.to_string()]));
    }
    if let Some(euc_val) = euc.map(str::trim).filter(|s| !s.is_empty()) {
        let euc_tag = std::str::FromStr::from_str(euc_val)
            .map(|sha1| Tag::from(Nip34Tag::Reference(sha1)))
            .unwrap_or_else(|_| Tag::custom("r", [euc_val.to_string()]));
        builder = builder.tag(euc_tag);
    }
    if status == IssueStatus::Applied
        && let Some(mc) = merge_commit.map(str::trim).filter(|s| !s.is_empty())
    {
        builder = builder.tag(Tag::custom("merge-commit", [mc]));
    }
    builder.tag(Tag::custom("alt", [format!("PR status: {}", status.label())]))
}

/// Update PR status with an optional `merge-commit` SHA-1 (for `IssueStatus::Applied`).
pub async fn update_pr_status_with_commit(
    pr_id: EventId,
    status: IssueStatus,
    merge_commit: Option<&str>,
) -> Result<EventId, String> {
    let pr_hex = pr_id.to_hex();
    let cached = get_cached_pr(&pr_hex);
    let (repo_coord, relays) = pr_repo_context(&pr_hex);
    let pr_author = cached
        .as_ref()
        .and_then(|pr| PublicKey::from_hex(&pr.pubkey).ok());
    let pr_kind = cached.as_ref().map(|pr| pr.kind);
    let euc = repo_coord.as_ref().and_then(|coord| {
        let coord_key = format!(
            "{}:{}:{}",
            coord.kind.as_u16(),
            coord.public_key.to_hex(),
            coord.identifier
        );
        get_cached_repo(&coord_key).and_then(|repo| repo.euc)
    });

    let builder = build_pr_status_event_builder(
        pr_id,
        status,
        repo_coord.as_ref(),
        pr_author,
        pr_kind,
        euc.as_deref(),
        merge_commit,
    );

    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    update_pr_statuses(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Build a NIP-22 `Kind::Comment` (1111) event for a PR comment.
///
/// When the repository coordinate is known, it is emitted as the uppercase
/// `A`/`K`/`P` root scope and the PR event is the lowercase `e`/`k`/`p` parent
/// — never attaching an invalid lowercase `a` repository parent tag.
fn build_pr_comment_builder(
    pr_id: EventId,
    pr_kind: Kind,
    pr_author: PublicKey,
    repository: Option<&Coordinate>,
    content: &str,
) -> EventBuilder {
    use nostr::nips::nip22::CommentTarget;
    use std::borrow::Cow;

    let root_target = match repository {
        Some(coord) => CommentTarget::coordinate(Cow::Owned(coord.clone()), None),
        None => CommentTarget::event(pr_id, pr_kind, Some(pr_author), None),
    };
    let comment_to = CommentTarget::event(pr_id, pr_kind, Some(pr_author), None);
    CommentBuilder::new(content, comment_to)
        .root(root_target)
        .into_event_builder()
}

/// Publish a comment on a PR (NIP-22 Comment, Kind 1111)
pub async fn publish_pr_comment(
    pr_id: EventId,
    pr_author: PublicKey,
    repository: Option<&Coordinate>,
    content: &str,
) -> Result<EventId, String> {
    let pr_kind = get_cached_pr(&pr_id.to_hex())
        .map(|p| Kind::from(p.kind))
        .unwrap_or(Kind::GitPatch);
    let (resolved_coord, relays) = if let Some(coord) = repository {
        (Some(coord.clone()), repo_relays_for_coordinate(coord))
    } else {
        pr_repo_context(&pr_id.to_hex())
    };
    let builder = build_pr_comment_builder(
        pr_id,
        pr_kind,
        pr_author,
        resolved_coord.as_ref(),
        content,
    );
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    Ok(event.id)
}

/// Fetch general conversation comments for a PR (excludes inline diff comments
/// and structured NIP-22 PR review events so they don't duplicate across tabs).
pub async fn fetch_pr_comments(pr_id: EventId) -> Result<Vec<GitComment>, String> {
    let (_, relays) = pr_repo_context(&pr_id.to_hex());
    let filter_upper = Filter::new()
        .kinds(vec![Kind::Comment, Kind::GitReply])
        .custom_tag(SingleLetterTag::from_char('E').unwrap(), pr_id.to_hex());
    let filter_lower = Filter::new()
        .kinds(vec![Kind::Comment, Kind::GitReply])
        .event(pr_id);
    let events =
        fetch_code_events_multi(vec![filter_upper, filter_lower], &relays, FetchProfile::Std)
            .await
            .map_err(|e| format!("Failed to fetch comments: {e}"))?;

    let mut comments: Vec<GitComment> = events
        .iter()
        .filter(|ev| {
            // Structured reviews are rendered in the dedicated Review panel.
            !ev.tags.iter().any(|t| {
                let v = t.as_slice();
                v.len() >= 2 && v[0] == "L" && v[1] == REVIEW_LABEL_NAMESPACE
            })
        })
        .filter_map(GitComment::from_event)
        .filter(|c| !c.is_inline_diff)
        .collect();
    comments.sort_compact_by_key(|c| c.created_at);
    Ok(comments)
}

/// Publish patch/PR by naddr string with extra Nostr options tags
#[allow(clippy::too_many_arguments)]
pub async fn publish_patch_by_naddr_with_tags(
    naddr: &str,
    content: &str,
    commit: Option<&str>,
    parent_commit: Option<&str>,
    is_cover_letter: bool,
    labels: &[&str],
    closes_issues: &[&str],
    branch_name: Option<&str>,
    extra_tags: &[Tag],
) -> Result<String, String> {
    use crate::utils::nip34::decode_naddr;
    let coord = decode_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let result = publish_patch_with_tags(
        &coord,
        content,
        commit,
        parent_commit,
        is_cover_letter,
        labels,
        closes_issues,
        branch_name,
        extra_tags,
    )
    .await?;
    Ok(result.to_hex())
}

/// Publish branch-based PR (Kind 1618) by naddr string with extra Nostr options tags
#[allow(clippy::too_many_arguments)]
pub async fn publish_pull_request_by_naddr_with_tags(
    naddr: &str,
    subject: &str,
    content: &str,
    current_commit: &str,
    clone_urls: &[&str],
    branch_name: Option<&str>,
    merge_base: Option<&str>,
    labels: &[&str],
    closes_issues: &[&str],
    extra_tags: &[Tag],
) -> Result<String, String> {
    use crate::utils::nip34::decode_naddr;
    let coord = decode_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let result = publish_pull_request_with_tags(
        &coord,
        subject,
        content,
        current_commit,
        clone_urls,
        branch_name,
        merge_base,
        labels,
        closes_issues,
        extra_tags,
    )
    .await?;
    Ok(result.to_hex())
}

/// Update PR status by event ID string
pub async fn update_pr_status_by_id(
    event_ref: &str,
    status: IssueStatus,
) -> Result<String, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let result = update_pr_status(event_id, status).await?;
    Ok(result.to_hex())
}

/// Publish comment on PR by event ID string
pub async fn publish_pr_comment_by_id(
    event_ref: &str,
    author_hex: &str,
    content: &str,
) -> Result<String, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let author =
        PublicKey::from_hex(author_hex).map_err(|e| format!("Invalid author pubkey: {e}"))?;
    let (repo_coord, _) = pr_repo_context(&event_id.to_hex());
    let result = publish_pr_comment(event_id, author, repo_coord.as_ref(), content).await?;
    Ok(result.to_hex())
}

/// Fetch comments for PR by event ID string
pub async fn fetch_pr_comments_by_id(event_ref: &str) -> Result<Vec<GitComment>, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    fetch_pr_comments(event_id).await
}

/// A comment anchored to a specific file and line in a diff
#[derive(Clone, Debug, PartialEq)]
pub struct LineComment {
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Comment content
    pub content: String,
    /// Created timestamp (unix seconds)
    pub created_at: u64,
    /// File path the comment is anchored to
    pub file_path: String,
    /// Line number within the file the comment is anchored to
    pub line_number: usize,
    /// Diff side (`Some("old")` for removed lines, `Some("new")` or `None` for added/context)
    pub side: Option<String>,
}

/// Build a NIP-22 `Kind::Comment` (1111) event for an inline diff comment.
#[allow(clippy::too_many_arguments)]
fn build_line_comment_builder(
    pr_id: EventId,
    pr_kind: Kind,
    pr_author: PublicKey,
    repository: Option<&Coordinate>,
    content: &str,
    file_path: &str,
    line_number: usize,
    side: Option<&str>,
) -> EventBuilder {
    let mut builder = build_pr_comment_builder(pr_id, pr_kind, pr_author, repository, content)
        .tag(Tag::custom("file", [file_path.to_string()]))
        .tag(Tag::custom("line", [line_number.to_string()]));
    if let Some(s) = side.filter(|s| *s == "old" || *s == "new") {
        builder = builder.tag(Tag::custom("side", [s.to_string()]));
    }
    builder
}

/// Publish a line-level comment with explicit diff side (`"old"` / `"new"`).
pub async fn publish_line_comment_with_side(
    pr_id: EventId,
    pr_author: PublicKey,
    content: &str,
    file_path: &str,
    line_number: usize,
    side: Option<&str>,
) -> Result<EventId, String> {
    let pr_kind = get_cached_pr(&pr_id.to_hex())
        .map(|p| Kind::from(p.kind))
        .unwrap_or(Kind::GitPatch);
    let (repo_coord, relays) = pr_repo_context(&pr_id.to_hex());
    let builder = build_line_comment_builder(
        pr_id,
        pr_kind,
        pr_author,
        repo_coord.as_ref(),
        content,
        file_path,
        line_number,
        side,
    );
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    Ok(event.id)
}

/// Fetch line comments for a PR
pub async fn fetch_line_comments(pr_id: EventId) -> Result<Vec<LineComment>, String> {
    let (_, relays) = pr_repo_context(&pr_id.to_hex());
    let filter_upper = Filter::new()
        .kind(Kind::Comment)
        .custom_tag(SingleLetterTag::from_char('E').unwrap(), pr_id.to_hex());
    let filter_lower = Filter::new().kind(Kind::Comment).event(pr_id);
    let events =
        fetch_code_events_multi(vec![filter_upper, filter_lower], &relays, FetchProfile::Std)
            .await
            .map_err(|e| format!("Failed to fetch line comments: {e}"))?;

    let mut comments = Vec::new();
    for event in &events {
        let mut file_path = None;
        let mut line_number = None;
        let mut side = None;
        for tag in event.tags.iter() {
            match tag.kind() {
                "file" => {
                    if let Some(f) = tag.content() {
                        file_path = Some(f.to_string());
                    }
                }
                "line" => {
                    if let Some(l) = tag.content() {
                        line_number = l.parse::<usize>().ok();
                    }
                }
                "side" => {
                    if let Some(s) = tag.content() {
                        side = Some(s.to_string());
                    }
                }
                _ => {}
            }
        }
        if let (Some(fp), Some(ln)) = (file_path, line_number) {
            comments.push(LineComment {
                event_id: event.id.to_hex(),
                pubkey: event.pubkey.to_hex(),
                content: event.content.clone(),
                created_at: event.created_at.as_secs(),
                file_path: fp,
                line_number: ln,
                side,
            });
        }
    }
    comments.sort_compact_by_key(|c| c.created_at);
    Ok(comments)
}

/// Publish a line-level comment with explicit diff side (`"old"` / `"new"`) by event ID string.
pub async fn publish_line_comment_by_id_with_side(
    event_ref: &str,
    author_hex: &str,
    content: &str,
    file_path: &str,
    line_number: usize,
    side: Option<&str>,
) -> Result<String, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let author =
        PublicKey::from_hex(author_hex).map_err(|e| format!("Invalid author pubkey: {e}"))?;
    let result =
        publish_line_comment_with_side(event_id, author, content, file_path, line_number, side)
            .await?;
    Ok(result.to_hex())
}

/// Fetch line comments for a PR by event ID string
pub async fn fetch_line_comments_by_id(event_ref: &str) -> Result<Vec<LineComment>, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    fetch_line_comments(event_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn pr_and_line_comments_use_nip22_uppercase_repo_root_and_no_lowercase_a() {
        let repo_owner = Keys::generate();
        let pr_author = Keys::generate();
        let commenter = Keys::generate();
        let coord =
            Coordinate::new(Kind::GitRepoAnnouncement, repo_owner.public_key()).identifier("app");
        let pr_ev = EventBuilder::new(Kind::GitPatch, "diff --git a/x b/x")
            .tag(Tag::coordinate(coord.clone(), None))
            .finalize(&pr_author)
            .unwrap();

        let comment_ev = build_pr_comment_builder(
            pr_ev.id,
            Kind::GitPatch,
            pr_author.public_key(),
            Some(&coord),
            "Looks great!",
        )
        .finalize(&commenter)
        .unwrap();

        let tag_kinds: Vec<&str> = comment_ev.tags.iter().map(|t| t.kind()).collect();
        assert!(!tag_kinds.contains(&"a"), "must never emit lowercase a tag");
        assert!(tag_kinds.contains(&"A"), "must emit uppercase A root scope");
        assert!(tag_kinds.contains(&"K"), "must emit uppercase K root kind");
        assert!(tag_kinds.contains(&"P"), "must emit uppercase P root pubkey");
        assert!(tag_kinds.contains(&"e"), "must emit lowercase e parent");
        assert!(tag_kinds.contains(&"k"), "must emit lowercase k parent kind");
        assert!(tag_kinds.contains(&"p"), "must emit lowercase p parent pubkey");

        let parsed = GitComment::from_event(&comment_ev).expect("parses PR comment");
        assert_eq!(parsed.target_event_id, pr_ev.id.to_hex());
        assert!(parsed.repository_naddr.is_some());

        let line_ev = build_line_comment_builder(
            pr_ev.id,
            Kind::GitPatch,
            pr_author.public_key(),
            Some(&coord),
            "Nit: rename var",
            "src/lib.rs",
            42,
            Some("new"),
        )
        .finalize(&commenter)
        .unwrap();
        let line_kinds: Vec<&str> = line_ev.tags.iter().map(|t| t.kind()).collect();
        assert!(!line_kinds.contains(&"a"));
        assert!(line_kinds.contains(&"A"));
        assert!(line_kinds.contains(&"e"));
        assert!(line_kinds.contains(&"file"));
        assert!(line_kinds.contains(&"line"));
    }

    #[test]
    fn root_patch_emits_t_root_without_duplication_and_skips_for_revisions() {
        let owner = Keys::generate();
        let author = Keys::generate();
        let coord =
            Coordinate::new(Kind::GitRepoAnnouncement, owner.public_key()).identifier("demo");

        let root_ev = build_patch_event_builder(
            &coord,
            Some("deadbeef"),
            "diff --git a/a b/a",
            None,
            None,
            false,
            &["bugfix"],
            &[],
            None,
            &[],
        )
        .unwrap()
        .finalize(&author)
        .unwrap();
        let t_values: Vec<&str> = root_ev
            .tags
            .iter()
            .filter(|t| t.kind() == "t")
            .filter_map(|t| t.content())
            .collect();
        assert_eq!(t_values.iter().filter(|&&v| v == "root").count(), 1);
        assert!(t_values.contains(&"bugfix"));

        let parsed = PullRequest::from_event(&root_ev).expect("parses root patch");
        assert_eq!(parsed.labels, vec!["bugfix".to_string()]);

        let rev_ev = build_patch_event_builder(
            &coord,
            None,
            "diff --git a/a b/a",
            None,
            None,
            false,
            &[],
            &[],
            None,
            &[Tag::hashtag("root-revision")],
        )
        .unwrap()
        .finalize(&author)
        .unwrap();
        let rev_t_values: Vec<&str> = rev_ev
            .tags
            .iter()
            .filter(|t| t.kind() == "t")
            .filter_map(|t| t.content())
            .collect();
        assert!(!rev_t_values.contains(&"root"));
        assert!(rev_t_values.contains(&"root-revision"));
    }

    #[test]
    fn build_pr_status_event_builder_includes_euc_r_tag_across_1630_to_1633() {
        let owner = Keys::generate();
        let author = Keys::generate();
        let coord =
            Coordinate::new(Kind::GitRepoAnnouncement, owner.public_key()).identifier("demo");
        let pr_ev = EventBuilder::new(Kind::GitPullRequest, "summary")
            .finalize(&author)
            .unwrap();
        let euc = "abcdef0123456789abcdef0123456789abcdef01";
        let merge_sha = "1111111111111111111111111111111111111111";

        for status in [
            IssueStatus::Open,
            IssueStatus::Applied,
            IssueStatus::Closed,
            IssueStatus::Draft,
        ] {
            let signed = build_pr_status_event_builder(
                pr_ev.id,
                status,
                Some(&coord),
                Some(author.public_key()),
                Some(Kind::GitPullRequest.as_u16()),
                Some(euc),
                Some(merge_sha),
            )
            .finalize(&owner)
            .unwrap();
            assert_eq!(signed.kind, status.to_kind());
            let tags: Vec<Vec<String>> = signed
                .tags
                .iter()
                .map(|t| t.as_slice().to_vec())
                .collect();
            assert!(tags.iter().any(|t| t.first().map(String::as_str) == Some("r")
                && t.get(1).map(String::as_str) == Some(euc)));
            let has_merge_commit = tags.iter().any(|t| {
                t.first().map(String::as_str) == Some("merge-commit")
                    && t.get(1).map(String::as_str) == Some(merge_sha)
            });
            assert_eq!(has_merge_commit, status == IssueStatus::Applied);
        }
    }
}
