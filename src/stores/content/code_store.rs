//! Code Store
//! Handles NIP-34 Git repositories, repo states, issues, PRs, releases,
//! discussions, bounties, reviews, labels, and NIP-C0 code snippets.
use nostrblue_protocol::CompactSortExt;
#[cfg(feature = "web")]
use crate::services::git_worker::GitWorkerManager;
use crate::stores::grasp_servers;
use crate::utils::nip34::{
    Discussion, DisplaySnippet, Issue, IssueStatus, LabelOverlay, PullRequest, PullRequestUpdate,
    Release, RepoState, Repository,
};
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;

const REPO_CACHE_SIZE: usize = 100;
const REPO_STATE_CACHE_SIZE: usize = 100;
const ISSUE_CACHE_SIZE: usize = 200;
const PR_CACHE_SIZE: usize = 200;
const SNIPPET_CACHE_SIZE: usize = 200;
const DISCUSSION_CACHE_SIZE: usize = 200;
const RELEASE_CACHE_SIZE: usize = 100;

/// Repository cache (keyed by coordinate string "30617:pubkey:d-tag")
pub static CODE_REPOS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Repository>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(REPO_CACHE_SIZE).unwrap()))
    });
/// Repository state cache (Kind 30618, keyed by coordinate string "30617:pubkey:d-tag")
pub static CODE_REPO_STATES_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, RepoState>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(REPO_STATE_CACHE_SIZE).unwrap(),
    ))
});
/// Issue cache (keyed by event ID hex)
pub static CODE_ISSUES_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Issue>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(ISSUE_CACHE_SIZE).unwrap()))
    });
/// Pull Request cache (keyed by event ID hex)
pub static CODE_PRS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, PullRequest>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(PR_CACHE_SIZE).unwrap()))
    });
/// Code Snippet cache (keyed by event ID hex)
pub static CODE_SNIPPETS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, DisplaySnippet>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(SNIPPET_CACHE_SIZE).unwrap(),
    ))
});
/// Discussion cache (keyed by event ID hex)
pub static CODE_DISCUSSIONS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, Discussion>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(DISCUSSION_CACHE_SIZE).unwrap(),
    ))
});
/// Release cache (keyed by event ID hex)
pub static CODE_RELEASES_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Release>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(
            NonZeroUsize::new(RELEASE_CACHE_SIZE).unwrap(),
        ))
    });
/// Starred repository coordinates
pub static STARRED_REPOS: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);

/// Persisted code-section preferences (synced via unified NIP-78 `UserPrefsBlob`
/// and cached locally per pubkey).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct CodePrefsData {
    /// Display name used for git commit attribution.
    #[serde(default)]
    pub git_display_name: String,
    /// Default branch name preference (e.g. "main", "master").
    #[serde(default = "default_code_branch")]
    pub default_branch: String,
    /// Tab size in spaces for the code viewer (2, 4, or 8).
    #[serde(default = "default_code_tab_size")]
    pub tab_size: u8,
    /// Whether to wrap long lines in the code viewer.
    #[serde(default)]
    pub line_wrap: bool,
    /// Receive notifications for issues you participate in.
    #[serde(default = "default_code_true")]
    pub notify_issues: bool,
    /// Receive notifications for pull requests you participate in.
    #[serde(default = "default_code_true")]
    pub notify_pull_requests: bool,
    /// Receive notifications when you are requested as a reviewer.
    #[serde(default = "default_code_true")]
    pub notify_review_requests: bool,
}

fn default_code_branch() -> String {
    "main".to_string()
}
fn default_code_tab_size() -> u8 {
    4
}
fn default_code_true() -> bool {
    true
}

impl Default for CodePrefsData {
    fn default() -> Self {
        Self {
            git_display_name: String::new(),
            default_branch: default_code_branch(),
            tab_size: default_code_tab_size(),
            line_wrap: false,
            notify_issues: true,
            notify_pull_requests: true,
            notify_review_requests: true,
        }
    }
}

/// Reactive code-section preferences signal (synced via NIP-78 `UserPrefsBlob`).
pub static CODE_PREFS: GlobalSignal<CodePrefsData> = GlobalSignal::new(CodePrefsData::default);

const LEGACY_CODE_SETTINGS_PREFIX: &str = "nostrblue_code_settings";

fn legacy_code_settings_key() -> String {
    match crate::stores::auth_store::get_pubkey() {
        Some(pk) => format!("{LEGACY_CODE_SETTINGS_PREFIX}_{pk}"),
        None => LEGACY_CODE_SETTINGS_PREFIX.to_string(),
    }
}

/// Read current code preferences (migrating legacy localStorage if `CODE_PREFS` is still default).
pub fn load_code_prefs() -> CodePrefsData {
    let current = CODE_PREFS.peek().clone();
    if current != CodePrefsData::default() {
        return current;
    }
    if let Ok(legacy) = crate::platform::storage::get::<CodePrefsData>(&legacy_code_settings_key())
        && legacy != current
    {
        *CODE_PREFS.write() = legacy.clone();
        return legacy;
    }
    current
}

/// Apply synced code preferences from NIP-78 `UserPrefsBlob`.
pub fn apply_code_prefs(prefs: CodePrefsData) {
    let _ = crate::platform::storage::set(&legacy_code_settings_key(), &prefs);
    if *CODE_PREFS.peek() != prefs {
        *CODE_PREFS.write() = prefs;
    }
}

/// Persist code preferences locally and publish immediately to NIP-78 `UserPrefsBlob` when signed in.
pub async fn save_code_prefs(prefs: CodePrefsData) -> Result<(), String> {
    crate::platform::storage::set(&legacy_code_settings_key(), &prefs)
        .map_err(|e| format!("Failed to save settings locally: {e}"))?;
    if *CODE_PREFS.peek() != prefs {
        *CODE_PREFS.write() = prefs;
    }
    crate::stores::user_prefs::blob::cache_main_prefs_snapshot();
    if *crate::stores::nostr_client::HAS_SIGNER.peek() {
        use crate::stores::user_prefs::PrefsBlob;
        let snapshot = crate::stores::user_prefs::blob::UserPrefsBlob::snapshot();
        crate::stores::user_prefs::save::publish_now(snapshot).await?;
    }
    Ok(())
}

/// Normalize a repository coordinate key to `"30617:<pubkey>:<d>"`.
/// Automatically upgrades legacy `"<pubkey>:<d>"` keys saved in localStorage.
pub fn normalize_repo_coord(coord: &str) -> String {
    let trimmed = coord.trim();
    if trimmed.starts_with("30617:") {
        return trimmed.to_string();
    }
    if let Ok(parsed) = crate::utils::nips::nip19::parse_naddr(trimmed) {
        return format!("{}:{}:{}", parsed.kind, parsed.pubkey, parsed.identifier);
    }
    if let Some((pk, id)) = trimmed.split_once(':')
        && pk.len() == 64
        && pk.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return format!("{}:{}:{}", Kind::GitRepoAnnouncement.as_u16(), pk, id);
    }
    trimmed.to_string()
}

/// Get a repository from cache by coordinate string
pub fn get_cached_repo(coordinate: &str) -> Option<Repository> {
    let key = normalize_repo_coord(coordinate);
    CODE_REPOS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&key)
        .cloned()
}

/// Remove a repository from the cache (e.g. after deletion)
pub fn remove_cached_repo(coordinate: &str) {
    let key = normalize_repo_coord(coordinate);
    CODE_REPOS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(&key);
    CODE_REPO_STATES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(&key);
}

/// Parse and cache repositories from events (keeping newest per coordinate)
pub fn cache_repo_events(events: &[NostrEvent]) {
    let mut cache = CODE_REPOS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Some(repo) = Repository::from_event(event) {
            for domain in repo.extract_grasp_domains() {
                grasp_servers::add_grasp_server(&domain);
            }
            let coord_str = format!(
                "{}:{}:{}",
                Kind::GitRepoAnnouncement.as_u16(),
                repo.pubkey,
                repo.id,
            );
            let should_put = match cache.peek(&coord_str) {
                None => true,
                Some(existing) => {
                    repo.created_at > existing.created_at
                        || (repo.created_at == existing.created_at
                            && repo.event_id <= existing.event_id)
                }
            };
            if should_put {
                cache.put(coord_str, repo);
            }
        }
    }
    #[cfg(feature = "web")]
    if GitWorkerManager::is_initialized() {
        GitWorkerManager::update_grasp_servers();
    }
}

/// Get cached NIP-34 Repository State (Kind 30618) by repository coordinate
pub fn get_cached_repo_state(coordinate: &str) -> Option<RepoState> {
    let key = normalize_repo_coord(coordinate);
    CODE_REPO_STATES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&key)
        .cloned()
}

/// Cache a parsed NIP-34 Repository State (Kind 30618)
pub fn cache_repo_state(state: RepoState) {
    let coord_str = format!(
        "{}:{}:{}",
        Kind::GitRepoAnnouncement.as_u16(),
        state.pubkey,
        state.id,
    );
    let mut cache = CODE_REPO_STATES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let should_put = match cache.peek(&coord_str) {
        None => true,
        Some(existing) => state.created_at >= existing.created_at,
    };
    if should_put {
        cache.put(coord_str, state);
    }
}

/// Parse and cache NIP-34 Repository State events (Kind 30618)
pub fn cache_repo_state_events(events: &[NostrEvent]) {
    for event in events {
        if let Some(state) = RepoState::from_event(event) {
            cache_repo_state(state);
        }
    }
}

/// Get an issue from cache by event ID
pub fn get_cached_issue(event_id: &str) -> Option<Issue> {
    CODE_ISSUES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

/// Tracks `(created_at, event_id)` of the newest authorized NIP-34 status
/// event applied to each issue/PR event ID so out-of-order status events never
/// overwrite newer statuses (and re-caching the root event never discards them).
static CODE_STATUS_TIMESTAMPS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, (u64, String)>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Verify NIP-34 status / label authorization: only the issue/PR author,
/// repository owner, or a listed repository maintainer may mutate state.
fn is_authorized_status_author(
    status_pubkey_hex: &str,
    item_author_hex: &str,
    repo_naddr: &str,
) -> bool {
    if status_pubkey_hex.eq_ignore_ascii_case(item_author_hex) {
        return true;
    }
    if let Ok(parsed) = crate::utils::nips::nip19::parse_naddr(repo_naddr) {
        if status_pubkey_hex.eq_ignore_ascii_case(&parsed.pubkey) {
            return true;
        }
        let coord_str = format!("{}:{}:{}", parsed.kind, parsed.pubkey, parsed.identifier);
        if let Some(repo) = get_cached_repo(&coord_str)
            && (status_pubkey_hex.eq_ignore_ascii_case(&repo.pubkey)
                || repo
                    .maintainers
                    .iter()
                    .any(|m| status_pubkey_hex.eq_ignore_ascii_case(m)))
        {
            return true;
        }
    }
    false
}

/// Extract target event IDs from a NIP-34 status event.
/// Prioritizes `"root"`-marked `e` tags per NIP-34 when present so ancillary
/// `e` tags (e.g. referenced patches/commits) are not mutated; falls back to
/// unmarked `e` tags for legacy status events.
fn extract_status_target_ids(event: &NostrEvent) -> Vec<String> {
    let mut root_ids = Vec::new();
    let mut fallback_ids = Vec::new();
    for tag in event.tags.iter() {
        if let Ok(Nip10Tag::Event { id, marker, .. }) = Nip10Tag::try_from(tag) {
            let hex = id.to_hex();
            match marker {
                Some(Marker::Root) => root_ids.push(hex),
                None => fallback_ids.push(hex),
                Some(Marker::Reply) => {}
            }
        } else {
            let v = tag.as_slice();
            if v.len() >= 2
                && v[0] == "e"
                && let Ok(id) = EventId::from_hex(&v[1])
            {
                match v.get(3).map(String::as_str) {
                    Some("root") => root_ids.push(id.to_hex()),
                    None | Some("") => fallback_ids.push(id.to_hex()),
                    _ => {}
                }
            }
        }
    }
    if !root_ids.is_empty() {
        root_ids
    } else {
        fallback_ids
    }
}

/// Parse and cache issues from events (preserving any newer cached status and label overlays).
pub fn cache_issue_events(events: &[NostrEvent]) {
    let mut cache = CODE_ISSUES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Some(mut issue) = Issue::from_event(event) {
            if let Some(existing) = cache.peek(&issue.event_id) {
                issue.status = existing.status;
                for lbl in &existing.labels {
                    if !issue.labels.iter().any(|l| l == lbl) {
                        issue.labels.push(lbl.clone());
                    }
                }
            }
            cache.put(issue.event_id.clone(), issue);
        }
    }
}

/// Update issue status from authorized status events (Kind 1630-1633) using
/// newest-wins `(created_at, Reverse(id))` tracking instead of root `created_at`.
pub fn update_issue_statuses(status_events: &[NostrEvent]) {
    let mut cache = CODE_ISSUES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut status_ts = CODE_STATUS_TIMESTAMPS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for event in status_events {
        if let Some(status) = IssueStatus::from_kind(event.kind) {
            let author_hex = event.pubkey.to_hex();
            let ev_ts = event.created_at.as_secs();
            let ev_id = event.id.to_hex();
            for target_id in extract_status_target_ids(event) {
                if let Some(issue) = cache.get_mut(&target_id) {
                    if ev_ts < issue.created_at
                        || !is_authorized_status_author(
                            &author_hex,
                            &issue.pubkey,
                            &issue.repository_naddr,
                        )
                    {
                        continue;
                    }
                    let is_newer = match status_ts.get(&target_id) {
                        None => true,
                        Some((prev_ts, prev_id)) => {
                            ev_ts > *prev_ts || (ev_ts == *prev_ts && ev_id < *prev_id)
                        }
                    };
                    if is_newer {
                        issue.status = status;
                        status_ts.insert(target_id, (ev_ts, ev_id.clone()));
                    }
                }
            }
        }
    }
}

/// Apply NIP-32 label overlay events (Kind 1985) onto cached issues and PRs.
/// Honors labels authored by the item author, repository owner, or a listed maintainer.
pub fn apply_label_overlays(label_events: &[NostrEvent]) {
    let overlays: Vec<LabelOverlay> = label_events
        .iter()
        .filter_map(LabelOverlay::from_event)
        .collect();
    if overlays.is_empty() {
        return;
    }
    {
        let mut issues = CODE_ISSUES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for ov in &overlays {
            if let Some(issue) = issues.get_mut(&ov.target_event_id)
                && is_authorized_status_author(&ov.pubkey, &issue.pubkey, &issue.repository_naddr)
            {
                for lbl in &ov.labels {
                    if !issue.labels.iter().any(|l| l == lbl) {
                        issue.labels.push(lbl.clone());
                    }
                }
            }
        }
    }
    {
        let mut prs = CODE_PRS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for ov in &overlays {
            if let Some(pr) = prs.get_mut(&ov.target_event_id)
                && is_authorized_status_author(&ov.pubkey, &pr.pubkey, &pr.repository_naddr)
            {
                for lbl in &ov.labels {
                    if !pr.labels.iter().any(|l| l == lbl) {
                        pr.labels.push(lbl.clone());
                    }
                }
            }
        }
    }
}

/// Get a PR from cache by event ID
pub fn get_cached_pr(event_id: &str) -> Option<PullRequest> {
    CODE_PRS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

/// Parse and cache PRs from events (preserving any newer cached status, 1619 updates, and labels).
pub fn cache_pr_events(events: &[NostrEvent]) {
    let mut cache = CODE_PRS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Some(mut pr) = PullRequest::from_event(event) {
            if let Some(existing) = cache.peek(&pr.event_id) {
                pr.status = existing.status;
                if existing.updated_at.is_some() {
                    pr.commit = existing.commit.clone();
                    pr.parent_commit = existing.parent_commit.clone();
                    if !existing.clone_urls.is_empty() {
                        pr.clone_urls = existing.clone_urls.clone();
                    }
                    pr.updated_at = existing.updated_at;
                }
                for lbl in &existing.labels {
                    if !pr.labels.iter().any(|l| l == lbl) {
                        pr.labels.push(lbl.clone());
                    }
                }
            }
            cache.put(pr.event_id.clone(), pr);
        }
    }
}

/// Apply Kind 1619 `PullRequestUpdate` events onto cached PRs in ascending timestamp order.
pub fn apply_pr_updates(update_events: &[NostrEvent]) {
    let mut updates: Vec<PullRequestUpdate> = update_events
        .iter()
        .filter_map(PullRequestUpdate::from_event)
        .collect();
    if updates.is_empty() {
        return;
    }
    updates.sort_compact_by_key(|u| (u.created_at, u.event_id.clone()));
    let mut cache = CODE_PRS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for upd in &updates {
        if let Some(pr) = cache.get_mut(&upd.pr_event_id) {
            pr.apply_update(upd);
        }
    }
}

/// Update PR status from authorized status events (Kind 1630-1633) using
/// newest-wins `(created_at, Reverse(id))` tracking.
pub fn update_pr_statuses(status_events: &[NostrEvent]) {
    let mut cache = CODE_PRS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut status_ts = CODE_STATUS_TIMESTAMPS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for event in status_events {
        if let Some(status) = IssueStatus::from_kind(event.kind) {
            let author_hex = event.pubkey.to_hex();
            let ev_ts = event.created_at.as_secs();
            let ev_id = event.id.to_hex();
            for target_id in extract_status_target_ids(event) {
                if let Some(pr) = cache.get_mut(&target_id) {
                    if ev_ts < pr.created_at
                        || !is_authorized_status_author(
                            &author_hex,
                            &pr.pubkey,
                            &pr.repository_naddr,
                        )
                    {
                        continue;
                    }
                    let is_newer = match status_ts.get(&target_id) {
                        None => true,
                        Some((prev_ts, prev_id)) => {
                            ev_ts > *prev_ts || (ev_ts == *prev_ts && ev_id < *prev_id)
                        }
                    };
                    if is_newer {
                        pr.status = status;
                        status_ts.insert(target_id, (ev_ts, ev_id.clone()));
                    }
                }
            }
        }
    }
}

/// Get a snippet from cache by event ID
pub fn get_cached_snippet(event_id: &str) -> Option<DisplaySnippet> {
    CODE_SNIPPETS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

/// Parse and cache snippets from events
pub fn cache_snippet_events(events: &[NostrEvent]) {
    let mut cache = CODE_SNIPPETS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Some(snippet) = DisplaySnippet::from_event(event) {
            cache.put(snippet.event_id.clone(), snippet);
        }
    }
}

/// Get a discussion from cache by event ID
pub fn get_cached_discussion(event_id: &str) -> Option<Discussion> {
    CODE_DISCUSSIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

/// Cache a parsed discussion directly
pub fn cache_discussion(discussion: Discussion) {
    CODE_DISCUSSIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(discussion.event_id.clone(), discussion);
}

/// Parse and cache discussions from events
pub fn cache_discussion_events(events: &[NostrEvent]) {
    let mut cache = CODE_DISCUSSIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Some(discussion) = Discussion::from_event(event) {
            cache.put(discussion.event_id.clone(), discussion);
        }
    }
}

/// Get a release from cache by event ID
pub fn get_cached_release(event_id: &str) -> Option<Release> {
    CODE_RELEASES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

/// Cache a release directly (e.g. after hydrating structured Kind 3063 assets)
pub fn cache_release(release: Release) {
    CODE_RELEASES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(release.event_id.clone(), release);
}

/// Remove a deleted release from cache
pub fn remove_cached_release(event_id: &str) {
    CODE_RELEASES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(event_id);
}

/// Check if a repo is starred
pub fn is_repo_starred(coordinate: &str) -> bool {
    let key = normalize_repo_coord(coordinate);
    STARRED_REPOS.read().contains(&key)
}

/// Add a repo to starred
pub fn star_repo(coordinate: &str) {
    let key = normalize_repo_coord(coordinate);
    STARRED_REPOS.write().insert(key);
}

/// Remove a repo from starred
pub fn unstar_repo(coordinate: &str) {
    let key = normalize_repo_coord(coordinate);
    STARRED_REPOS.write().remove(&key);
}

/// Get starred repos
pub fn get_starred_repos() -> Vec<Repository> {
    let starred = STARRED_REPOS.read();
    let cache = CODE_REPOS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    starred
        .iter()
        .filter_map(|c| cache.peek(c).cloned())
        .collect()
}

/// Watched repository coordinates (NIP-51 Kind 10018 + localStorage-persisted)
pub static WATCHED_REPOS: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);

/// Check if a repo is watched
pub fn is_repo_watched(coordinate: &str) -> bool {
    let key = normalize_repo_coord(coordinate);
    WATCHED_REPOS.read().contains(&key)
}

/// Watch a repository (adds to local set and persists to localStorage)
pub fn watch_repo(coordinate: &str) {
    let key = normalize_repo_coord(coordinate);
    WATCHED_REPOS.write().insert(key);
    persist_watched_repos();
}

/// Unwatch a repository
pub fn unwatch_repo(coordinate: &str) {
    let key = normalize_repo_coord(coordinate);
    WATCHED_REPOS.write().remove(&key);
    persist_watched_repos();
}

/// Replace watched repos set (e.g. after syncing NIP-51 Kind 10018 from relays)
pub fn set_watched_repos(coords: HashSet<String>) {
    let normalized: HashSet<String> = coords.into_iter().map(|c| normalize_repo_coord(&c)).collect();
    *WATCHED_REPOS.write() = normalized;
    persist_watched_repos();
}

/// Local storage key of the watched-repository list.
const WATCHED_REPOS_STORAGE_KEY: &str = "nostr_blue_watched_repos";

/// Load watched repos from local storage (normalizing legacy `"pubkey:id"` keys).
pub fn load_watched_repos() {
    if let Ok(watched) = crate::platform::storage::get::<Vec<String>>(WATCHED_REPOS_STORAGE_KEY) {
        let normalized: HashSet<String> = watched
            .into_iter()
            .map(|c| normalize_repo_coord(&c))
            .collect();
        *WATCHED_REPOS.write() = normalized;
    }
}

/// Persist watched repos to local storage.
fn persist_watched_repos() {
    let watched: Vec<String> = WATCHED_REPOS.read().iter().cloned().collect();
    let _ = crate::platform::storage::set(WATCHED_REPOS_STORAGE_KEY, &watched);
}

/// Clear all caches (e.g., on logout)
pub fn clear_caches() {
    CODE_REPOS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CODE_REPO_STATES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CODE_ISSUES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CODE_PRS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CODE_STATUS_TIMESTAMPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CODE_SNIPPETS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CODE_DISCUSSIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CODE_RELEASES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    STARRED_REPOS.write().clear();
    WATCHED_REPOS.write().clear();
    *CODE_PREFS.write() = CodePrefsData::default();
}
