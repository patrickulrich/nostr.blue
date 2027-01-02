//! Repository Service
//!
//! Handles fetching and publishing NIP-34 Git repository announcements (Kind 30617)
//! and repository state events (Kind 30618).
use crate::services::git_hosting::relay_routing::{
    dedup_addressable_events, fetch_code_events, fetch_code_events_with_db_merge,
    publish_code_event, repo_relays_for_coordinate, search_code_events,
};
use crate::stores::code_store::{
    cache_repo_events, cache_repo_state_events, get_cached_repo, get_cached_repo_state,
    remove_cached_repo,
};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{RepoState, Repository};
use nostr_sdk::prelude::*;
use std::collections::HashSet;

/// Fetch a repository by its naddr coordinate (checking cache, then targeted
/// relay hints + NIP-34 discovery relays).
pub async fn fetch_repository(naddr: &str) -> Result<Repository, String> {
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)
        .map_err(|e| format!("Invalid naddr: {e}"))?;
    let coord_key = format!("{}:{}:{}", parsed.kind, parsed.pubkey, parsed.identifier);
    if let Some(repo) = get_cached_repo(&coord_key) {
        return Ok(repo);
    }
    let pk = PublicKey::from_hex(&parsed.pubkey)
        .map_err(|e| format!("Invalid repository pubkey: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::GitRepoAnnouncement)
        .author(pk)
        .identifier(parsed.identifier.clone())
        .limit(5);
    let events = fetch_code_events_with_db_merge(filter, &parsed.relay_hints, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch repository: {e}"))?;
    let deduped = dedup_addressable_events(events);
    let newest = deduped
        .into_iter()
        .next()
        .ok_or_else(|| "Repository not found".to_string())?;
    cache_repo_events(std::slice::from_ref(&newest));
    Repository::from_event(&newest).ok_or_else(|| "Repository not found".to_string())
}

/// Fetch NIP-34 Repository State (Kind 30618) for a repository coordinate,
/// returning branch/tag tips and `HEAD` without needing a full git clone.
pub async fn fetch_repo_state(
    coordinate: &Coordinate,
    repo_relays: &[String],
) -> Result<Option<RepoState>, String> {
    let coord_key = format!(
        "{}:{}:{}",
        Kind::GitRepoAnnouncement.as_u16(),
        coordinate.public_key.to_hex(),
        coordinate.identifier
    );
    if let Some(cached) = get_cached_repo_state(&coord_key) {
        return Ok(Some(cached));
    }
    let filter = Filter::new()
        .kind(Kind::RepoState)
        .author(coordinate.public_key)
        .identifier(coordinate.identifier.clone())
        .limit(5);
    let mut relays = repo_relays.to_vec();
    if relays.is_empty() {
        relays = repo_relays_for_coordinate(coordinate);
    }
    let events = fetch_code_events_with_db_merge(filter, &relays, FetchProfile::Ui)
        .await
        .map_err(|e| format!("Failed to fetch repository state: {e}"))?;
    let deduped = dedup_addressable_events(events);
    if let Some(newest) = deduped.into_iter().next() {
        cache_repo_state_events(std::slice::from_ref(&newest));
        return Ok(RepoState::from_event(&newest));
    }
    Ok(None)
}

/// Fetch repositories by author pubkey (deduplicated per `(pubkey, d)` and excluding tombstones).
pub async fn fetch_user_repositories(
    pubkey: &PublicKey,
    limit: usize,
) -> Result<Vec<Repository>, String> {
    let filter = Filter::new()
        .kind(Kind::GitRepoAnnouncement)
        .author(*pubkey)
        .limit(limit);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch repositories: {e}"))?;
    let deduped = dedup_addressable_events(events);
    cache_repo_events(&deduped);
    Ok(deduped
        .iter()
        .filter_map(Repository::from_event)
        .filter(|r| !r.deleted)
        .collect())
}

/// Fetch recent repositories for discovery feeds (deduplicated, filtering out
/// soft-deleted/archived repos and announcements with only unusable clone URLs).
pub async fn fetch_recent_repositories(
    limit: usize,
    until: Option<u64>,
) -> Result<Vec<Repository>, String> {
    let fetch_limit = (limit * 2).max(limit + 20);
    let mut filter = Filter::new()
        .kind(Kind::GitRepoAnnouncement)
        .limit(fetch_limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed to fetch repositories: {e}"))?;
    let deduped = dedup_addressable_events(events);
    cache_repo_events(&deduped);
    let mut repos: Vec<Repository> = deduped
        .iter()
        .filter_map(Repository::from_event)
        .filter(|r| !r.is_deleted_or_archived() && !r.has_unusable_clones_only())
        .collect();
    repos.truncate(limit);
    Ok(repos)
}

/// Search repositories by text (routes via NIP-50 search relays when `query` is set).
pub async fn search_repositories(
    query: Option<&str>,
    limit: usize,
) -> Result<Vec<Repository>, String> {
    let mut filter = Filter::new().kind(Kind::GitRepoAnnouncement).limit(limit);
    if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
        filter = filter.search(q);
    }
    let events = search_code_events(filter)
        .await
        .map_err(|e| format!("Failed to search repositories: {e}"))?;
    let deduped = dedup_addressable_events(events);
    cache_repo_events(&deduped);
    Ok(deduped
        .iter()
        .filter_map(Repository::from_event)
        .filter(|r| !r.deleted)
        .collect())
}

/// Helper to build standard NIP-34 repo announcement tags while tolerating SCP SSH
/// (`git@host:org/repo.git`) and `htree://` clone URLs that `url::Url::parse` rejects.
#[allow(clippy::too_many_arguments)]
fn build_repo_event_builder(
    id: &str,
    name: Option<&str>,
    description: Option<&str>,
    clone_urls: &[&str],
    web_urls: &[&str],
    relays: &[&str],
    maintainers: &[PublicKey],
    extra_tags: &[Tag],
) -> EventBuilder {
    let mut builder = EventBuilder::new(Kind::GitRepoAnnouncement, "").tag(Tag::identifier(id));
    if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("name", [n]));
    }
    if let Some(d) = description.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("description", [d]));
    }

    let clean_web: Vec<String> = web_urls
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if !clean_web.is_empty() {
        builder = builder.tag(Tag::custom("web", clean_web));
    }

    let clean_clone: Vec<String> = clone_urls
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if !clean_clone.is_empty() {
        builder = builder.tag(Tag::custom("clone", clean_clone));
    }

    let clean_relays: Vec<String> = relays
        .iter()
        .filter_map(|r| crate::services::git_hosting::relay_routing::normalize_relay_url(r))
        .collect();
    if !clean_relays.is_empty() {
        builder = builder.tag(Tag::custom("relays", clean_relays));
    }

    if !maintainers.is_empty() {
        let m_hex: Vec<String> = maintainers.iter().map(|pk| pk.to_hex()).collect();
        builder = builder.tag(Tag::custom("maintainers", m_hex));
    }

    for tag in extra_tags {
        builder = builder.tag(tag.clone());
    }
    builder = builder.tag(Tag::custom(
        "alt",
        [format!("Git repository announcement: {}", name.unwrap_or(id))],
    ));
    builder
}

/// Publish a repository announcement with additional custom tags (zap splits, milestones, etc.)
#[allow(clippy::too_many_arguments)]
pub async fn publish_repository_with_extras(
    id: &str,
    name: Option<&str>,
    description: Option<&str>,
    clone_urls: &[&str],
    web_urls: &[&str],
    relays: &[&str],
    maintainers: &[PublicKey],
    extra_tags: &[Tag],
) -> Result<EventId, String> {
    let builder = build_repo_event_builder(
        id,
        name,
        description,
        clone_urls,
        web_urls,
        relays,
        maintainers,
        extra_tags,
    );
    let target_relays: Vec<String> = relays.iter().map(|r| (*r).to_string()).collect();
    let event = publish_code_event(builder, &target_relays, QueueEventType::GitHosting).await?;
    cache_repo_events(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Tags explicitly managed by the Repository Settings form. All OTHER raw tags
/// present on the existing `30617` event (such as `r` EUC, `e` fork, `source`,
/// `image`, `link`, `public-read`, `public-write`, custom client tags) are
/// preserved verbatim on save so editing settings never silently strips metadata.
const SETTINGS_MANAGED_TAG_KINDS: &[&str] = &[
    "d",
    "name",
    "description",
    "web",
    "clone",
    "relays",
    "relay",
    "maintainers",
    "t",
    "zap",
    "milestone",
    "required-approvals",
    "alt",
];

/// Delta-preserving repository update for Settings Save: starts from `existing.raw_tags`,
/// strips only the managed tag kinds, and re-emits the updated fields alongside
/// every preserved unknown/extension tag.
#[allow(clippy::too_many_arguments)]
pub async fn publish_repository_preserving_tags(
    existing: &Repository,
    name: Option<&str>,
    description: Option<&str>,
    clone_urls: &[&str],
    web_urls: &[&str],
    relays: &[&str],
    maintainers: &[PublicKey],
    managed_extra_tags: &[Tag],
    public_read: Option<bool>,
    public_write: Option<bool>,
) -> Result<EventId, String> {
    let mut skip_kinds: HashSet<&str> = SETTINGS_MANAGED_TAG_KINDS.iter().copied().collect();
    if public_read.is_some() {
        skip_kinds.insert("public-read");
    }
    if public_write.is_some() {
        skip_kinds.insert("public-write");
    }

    let mut extra: Vec<Tag> = Vec::new();
    for raw in &existing.raw_tags {
        if let Some(kind) = raw.first()
            && !skip_kinds.contains(kind.as_str())
            && let Ok(parsed_tag) = Tag::parse(raw.clone())
        {
            extra.push(parsed_tag);
        }
    }
    if let Some(pr) = public_read {
        extra.push(Tag::custom(
            "public-read",
            [if pr { "true" } else { "false" }],
        ));
    }
    if let Some(pw) = public_write {
        extra.push(Tag::custom(
            "public-write",
            [if pw { "true" } else { "false" }],
        ));
    }
    extra.extend(managed_extra_tags.iter().cloned());

    publish_repository_with_extras(
        &existing.id,
        name,
        description,
        clone_urls,
        web_urls,
        relays,
        maintainers,
        &extra,
    )
    .await
}

/// Build extra NIP-34 fork tags (`u` subordinate fork, `r` `euc`, and `e` `fork`).
fn build_fork_extra_tags(
    original_event_id: &str,
    upstream_coordinate: Option<&Coordinate>,
    upstream_relay_hint: Option<&str>,
    upstream_euc: Option<&str>,
    upstream_clone_url: Option<&str>,
) -> Result<Vec<Tag>, String> {
    let orig_id = EventId::from_hex(original_event_id)
        .map_err(|e| format!("Invalid original event ID: {e}"))?;
    let mut extra = Vec::new();
    // NIP-34 spec-defined subordinate-fork `u` tag:
    // ["u", "30617:<pubkey>:<identifier>|<git-url>", "<relay-hint>", "<author-pubkey>"]
    if let Some(coord) = upstream_coordinate {
        let coord_str = format!(
            "{}:{}:{}",
            coord.kind.as_u16(),
            coord.public_key.to_hex(),
            coord.identifier
        );
        let relay_hint = upstream_relay_hint.map(str::trim).unwrap_or("");
        extra.push(Tag::custom(
            "u",
            [coord_str, relay_hint.to_string(), coord.public_key.to_hex()],
        ));
    } else if let Some(url) = upstream_clone_url.map(str::trim).filter(|s| !s.is_empty()) {
        extra.push(Tag::custom("u", [url.to_string()]));
    }
    // NIP-34 spec-defined earliest-unique-commit `r` tag with `"euc"` marker.
    if let Some(euc) = upstream_euc.map(str::trim).filter(|s| !s.is_empty()) {
        extra.push(Tag::custom("r", [euc.to_string(), "euc".to_string()]));
    }
    // Retain `["e", orig_id, "", "fork"]` for legacy fork parsers.
    extra.push(Tag::custom(
        "e",
        [orig_id.to_hex(), String::new(), "fork".to_string()],
    ));
    Ok(extra)
}

/// Publish a forked repository announcement
///
/// Emits NIP-34 spec-defined `u` (subordinate fork) and `r` (`euc`) tags along
/// with `["e", orig_id, "", "fork"]` for legacy clients.
#[allow(clippy::too_many_arguments)]
pub async fn publish_fork(
    original_event_id: &str,
    upstream_coordinate: Option<&Coordinate>,
    upstream_relay_hint: Option<&str>,
    upstream_euc: Option<&str>,
    upstream_clone_url: Option<&str>,
    id: &str,
    name: Option<&str>,
    description: Option<&str>,
    clone_urls: &[&str],
) -> Result<EventId, String> {
    let cached_upstream = upstream_coordinate.and_then(|coord| {
        let key = format!(
            "{}:{}:{}",
            coord.kind.as_u16(),
            coord.public_key.to_hex(),
            coord.identifier
        );
        get_cached_repo(&key)
    });
    let resolved_euc = upstream_euc
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| cached_upstream.as_ref().and_then(|r| r.euc.clone()));
    let resolved_relay = upstream_relay_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            cached_upstream
                .as_ref()
                .and_then(|r| r.relays.first().cloned())
        });
    let extra_tags = build_fork_extra_tags(
        original_event_id,
        upstream_coordinate,
        resolved_relay.as_deref(),
        resolved_euc.as_deref(),
        upstream_clone_url,
    )?;
    publish_repository_with_extras(id, name, description, clone_urls, &[], &[], &[], &extra_tags)
        .await
}

/// Delete a repository: publishes BOTH a NIP-34 soft-delete tombstone replacement
/// (`deleted=true` on the same `(30617, pubkey, d)` address so relays that ignore
/// Kind 5 still hide it) AND a NIP-09 Kind 5 deletion request carrying `a` + `e` + `k`.
pub async fn delete_repository(coordinate: &Coordinate) -> Result<(), String> {
    let coord_str = format!(
        "{}:{}:{}",
        coordinate.kind.as_u16(),
        coordinate.public_key.to_hex(),
        coordinate.identifier,
    );
    let cached = get_cached_repo(&coord_str);
    let target_relays = cached
        .as_ref()
        .map(|r| r.relays.clone())
        .unwrap_or_default();

    // 1. Publish soft-delete tombstone replacement on the same `d` identifier.
    let tombstone_builder = EventBuilder::new(
        Kind::GitRepoAnnouncement,
        r#"{"deleted":true}"#,
    )
    .tag(Tag::identifier(&coordinate.identifier))
    .tag(Tag::custom("deleted", ["true"]))
    .tag(Tag::custom("status", ["deleted"]));
    let tombstone_event =
        publish_code_event(tombstone_builder, &target_relays, QueueEventType::GitHosting).await?;

    // 2. Publish NIP-09 Kind 5 deletion request with `a` coordinate, `e` ids, and `k = 30617`.
    use nostr::nips::nip09::EventDeletionRequest;
    let mut request = EventDeletionRequest::new()
        .coordinate(coordinate.clone())
        .id(tombstone_event.id)
        .reason("Repository deleted");
    if let Some(ref repo) = cached
        && let Ok(eid) = EventId::from_hex(&repo.event_id)
    {
        request = request.id(eid);
    }
    let del_builder = request
        .into_event_builder()
        .tag(Tag::custom("k", [Kind::GitRepoAnnouncement.as_u16().to_string()]));
    let _ = publish_code_event(del_builder, &target_relays, QueueEventType::GitHosting).await?;

    remove_cached_repo(&coord_str);
    Ok(())
}

/// Fetch a fresh repository announcement bypassing in-memory cache (for Settings reload).
pub async fn fetch_repository_fresh(naddr: &str) -> Result<Repository, String> {
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)
        .map_err(|e| format!("Invalid naddr: {e}"))?;
    let pk = PublicKey::from_hex(&parsed.pubkey)
        .map_err(|e| format!("Invalid repository pubkey: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::GitRepoAnnouncement)
        .author(pk)
        .identifier(parsed.identifier.clone())
        .limit(5);
    let events = fetch_code_events(filter, &parsed.relay_hints, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch repository: {e}"))?;
    let deduped = dedup_addressable_events(events);
    let newest = deduped
        .into_iter()
        .next()
        .ok_or_else(|| "Repository not found".to_string())?;
    cache_repo_events(std::slice::from_ref(&newest));
    Repository::from_event(&newest).ok_or_else(|| "Repository not found".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn fork_tags_emit_nip34_u_subordinate_fork_and_r_euc() {
        let upstream_owner = Keys::generate();
        let forker = Keys::generate();
        let upstream_coord = Coordinate::new(
            Kind::GitRepoAnnouncement,
            upstream_owner.public_key(),
        )
        .identifier("upstream-repo");
        let orig_ev = EventBuilder::new(Kind::GitRepoAnnouncement, "")
            .tag(Tag::identifier("upstream-repo"))
            .finalize(&upstream_owner)
            .unwrap();

        let euc_hash = "0123456789abcdef0123456789abcdef01234567";
        let extra = build_fork_extra_tags(
            &orig_ev.id.to_hex(),
            Some(&upstream_coord),
            Some("wss://relay.example.com"),
            Some(euc_hash),
            Some("https://git.example.com/upstream.git"),
        )
        .unwrap();

        let fork_ev = build_repo_event_builder(
            "upstream-repo-fork",
            Some("Upstream (fork)"),
            None,
            &["https://git.example.com/fork.git"],
            &[],
            &[],
            &[],
            &extra,
        )
        .finalize(&forker)
        .unwrap();

        let expected_coord = format!(
            "30617:{}:upstream-repo",
            upstream_owner.public_key().to_hex()
        );
        let u_tag = fork_ev
            .tags
            .iter()
            .find(|t| t.kind() == "u")
            .expect("must emit NIP-34 u tag");
        assert_eq!(
            u_tag.as_slice(),
            &[
                "u".to_string(),
                expected_coord,
                "wss://relay.example.com".to_string(),
                upstream_owner.public_key().to_hex(),
            ]
        );

        let r_tag = fork_ev
            .tags
            .iter()
            .find(|t| t.kind() == "r" && t.as_slice().get(2).map(String::as_str) == Some("euc"))
            .expect("must emit NIP-34 r euc tag");
        assert_eq!(
            r_tag.as_slice(),
            &["r".to_string(), euc_hash.to_string(), "euc".to_string()]
        );

        let parsed = Repository::from_event(&fork_ev).expect("parses fork repo");
        assert_eq!(parsed.euc.as_deref(), Some(euc_hash));
        assert!(parsed.fork_of.is_some());
    }
}
