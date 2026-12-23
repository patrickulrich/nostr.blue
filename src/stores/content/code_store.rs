//! Code Store
//! Handles NIP-34 Git repositories, repo states, issues, PRs, releases,
//! discussions, bounties, reviews, labels, and NIP-C0 code snippets.
#![allow(dead_code)]
#[cfg(feature = "web")]
use crate::services::git_worker::GitWorkerManager;
use crate::stores::grasp_servers;
use crate::utils::nip34::{
    Bounty, BountyStatus, Discussion, DisplaySnippet, Issue, IssueStatus, LabelOverlay,
    PersistedReview, PullRequest, PullRequestUpdate, Release, RepoState, Repository,
};
use crate::utils::nips::nip5a::SiteManifest;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::time::Duration;

const REPO_CACHE_SIZE: usize = 100;
const REPO_STATE_CACHE_SIZE: usize = 100;
const ISSUE_CACHE_SIZE: usize = 200;
const PR_CACHE_SIZE: usize = 200;
const SNIPPET_CACHE_SIZE: usize = 200;
const DISCUSSION_CACHE_SIZE: usize = 200;
const RELEASE_CACHE_SIZE: usize = 100;
const BOUNTY_CACHE_SIZE: usize = 200;
const REVIEW_CACHE_SIZE: usize = 200;
const PAGES_CACHE_SIZE: usize = 100;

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
/// Bounty cache (keyed by issue_event_id, stores folded Vec<Bounty>)
pub static CODE_BOUNTIES_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, Vec<Bounty>>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(BOUNTY_CACHE_SIZE).unwrap(),
    ))
});
/// Persisted review cache (keyed by pr_event_id, stores Vec<PersistedReview>)
pub static CODE_REVIEWS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, Vec<PersistedReview>>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(REVIEW_CACHE_SIZE).unwrap(),
    ))
});
/// Pages manifest cache (keyed by "pubkey:d_tag")
pub static PAGES_MANIFESTS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, SiteManifest>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(PAGES_CACHE_SIZE).unwrap()))
});

/// User's own repositories (coordinate strings)
pub static USER_REPOS: GlobalSignal<Vec<String>> = GlobalSignal::new(Vec::new);
/// User's own code snippets (event IDs)
pub static USER_SNIPPETS: GlobalSignal<Vec<String>> = GlobalSignal::new(Vec::new);
/// Starred repository coordinates
pub static STARRED_REPOS: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);
/// Whether the code store has been initialized
pub static CODE_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Currently loading repositories
pub static LOADING_REPOS: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Currently loading snippets
pub static LOADING_SNIPPETS: GlobalSignal<bool> = GlobalSignal::new(|| false);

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

/// Cache a repository (only overwriting if equal or newer)
pub fn cache_repo(repo: Repository) {
    let coord_str = format!(
        "{}:{}:{}",
        Kind::GitRepoAnnouncement.as_u16(),
        repo.pubkey,
        repo.id,
    );
    let mut cache = CODE_REPOS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let should_put = match cache.peek(&coord_str) {
        None => true,
        Some(existing) => {
            repo.created_at > existing.created_at
                || (repo.created_at == existing.created_at && repo.event_id <= existing.event_id)
        }
    };
    if should_put {
        cache.put(coord_str, repo);
    }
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

pub fn get_cached_pages_manifest(key: &str) -> Option<SiteManifest> {
    PAGES_MANIFESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(key)
        .cloned()
}

pub fn cache_pages_manifest(manifest: SiteManifest) {
    let key = if let Some(ref d) = manifest.d_tag {
        format!("{}:{}", manifest.pubkey, d)
    } else {
        manifest.pubkey.clone()
    };
    PAGES_MANIFESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, manifest);
}

pub fn cache_pages_manifests(manifests: &[SiteManifest]) {
    let mut cache = PAGES_MANIFESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for m in manifests {
        let key = if let Some(ref d) = m.d_tag {
            format!("{}:{}", m.pubkey, d)
        } else {
            m.pubkey.clone()
        };
        cache.put(key, m.clone());
    }
}

/// Get user's repositories
pub fn get_user_repos() -> Vec<Repository> {
    let coords = USER_REPOS.read();
    let cache = CODE_REPOS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    coords
        .iter()
        .filter_map(|c| cache.peek(c).cloned())
        .filter(|r| !r.deleted)
        .collect()
}

/// Get an issue from cache by event ID
pub fn get_cached_issue(event_id: &str) -> Option<Issue> {
    CODE_ISSUES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

/// Cache an issue
pub fn cache_issue(issue: Issue) {
    CODE_ISSUES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(issue.event_id.clone(), issue);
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

/// Get issues for a repository by naddr
pub fn get_repo_issues(repo_naddr: &str) -> Vec<Issue> {
    let cache = CODE_ISSUES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .filter_map(|(_, issue)| {
            if issue.repository_naddr == repo_naddr {
                Some(issue.clone())
            } else {
                None
            }
        })
        .collect()
}

/// Get a PR from cache by event ID
pub fn get_cached_pr(event_id: &str) -> Option<PullRequest> {
    CODE_PRS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

/// Cache a PR
pub fn cache_pr(pr: PullRequest) {
    CODE_PRS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(pr.event_id.clone(), pr);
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
    updates.sort_by_key(|u| (u.created_at, u.event_id.clone()));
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

/// Get PRs for a repository by naddr
pub fn get_repo_prs(repo_naddr: &str) -> Vec<PullRequest> {
    let cache = CODE_PRS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .filter_map(|(_, pr)| {
            if pr.repository_naddr == repo_naddr {
                Some(pr.clone())
            } else {
                None
            }
        })
        .collect()
}

/// Get a snippet from cache by event ID
pub fn get_cached_snippet(event_id: &str) -> Option<DisplaySnippet> {
    CODE_SNIPPETS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

/// Cache a snippet
pub fn cache_snippet(snippet: DisplaySnippet) {
    CODE_SNIPPETS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(snippet.event_id.clone(), snippet);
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

/// Get user's snippets
pub fn get_user_snippets() -> Vec<DisplaySnippet> {
    let ids = USER_SNIPPETS.read();
    let cache = CODE_SNIPPETS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    ids.iter()
        .filter_map(|id| cache.peek(id).cloned())
        .collect()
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

/// Parse and cache releases from events
pub fn cache_release_events(events: &[NostrEvent]) {
    let mut cache = CODE_RELEASES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Some(release) = Release::from_event(event) {
            cache.put(release.event_id.clone(), release);
        }
    }
}

/// Get cached bounties for an issue by issue event ID
pub fn get_cached_bounties(issue_event_id: &str) -> Option<Vec<Bounty>> {
    CODE_BOUNTIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(issue_event_id)
        .cloned()
}

/// Replace the cached canonical folded bounties for an issue.
pub fn set_cached_bounties(issue_event_id: &str, bounties: Vec<Bounty>) {
    CODE_BOUNTIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(issue_event_id.to_string(), bounties);
}

fn dedup_by_event_id<T>(items: &mut Vec<T>, key: impl Fn(&T) -> &str) {
    let mut seen = HashSet::with_capacity(items.len());
    items.retain(|item| seen.insert(key(item).to_string()));
}

/// Merge a bounty update into an existing list of bounties in place, preserving
/// insertion order of distinct root bounties while applying monotonic status
/// updates (so status-update events fold cleanly instead of creating duplicates).
fn merge_bounty_preserving_order(list: &mut Vec<Bounty>, incoming: Bounty) {
    // Check if incoming already matches an exact event_id or folds onto an existing root bounty
    if let Some(pos) = list.iter().position(|b| {
        b.event_id == incoming.event_id
            || b.root_event_id == incoming.root_event_id
            || b.event_id == incoming.root_event_id
            || b.root_event_id == incoming.event_id
    }) {
        let existing = &mut list[pos];
        if existing.event_id == incoming.event_id {
            return;
        }
        // Preserve root creator & amount when folding status transitions
        if incoming.event_id == existing.root_event_id {
            // Incoming is the root creation event arriving after an update
            let mut root = incoming;
            let upd = existing.clone();
            apply_bounty_transition(&mut root, upd);
            *existing = root;
        } else {
            apply_bounty_transition(existing, incoming);
        }
        return;
    }
    list.push(incoming);
}

fn apply_bounty_transition(state: &mut Bounty, ev: Bounty) {
    let repo_owner_hex = state
        .repository_coord
        .as_deref()
        .and_then(|c| c.split(':').nth(1).map(|pk| pk.to_ascii_lowercase()));
    let is_creator_or_owner = ev.pubkey.eq_ignore_ascii_case(&state.pubkey)
        || repo_owner_hex
            .as_deref()
            .is_some_and(|owner| ev.pubkey.eq_ignore_ascii_case(owner));

    match ev.status {
        BountyStatus::Pending => {}
        BountyStatus::Claimed => {
            if state.status == BountyStatus::Pending {
                state.status = BountyStatus::Claimed;
                state.claimer = ev.claimer.or_else(|| Some(ev.pubkey.clone()));
                state.event_id = ev.event_id;
                state.created_at = ev.created_at;
            }
        }
        BountyStatus::Paying => {
            if is_creator_or_owner && state.status != BountyStatus::Paid {
                state.status = BountyStatus::Paying;
                if ev.claimer.is_some() {
                    state.claimer = ev.claimer;
                }
                state.event_id = ev.event_id;
                state.created_at = ev.created_at;
            }
        }
        BountyStatus::Paid => {
            if is_creator_or_owner {
                state.status = BountyStatus::Paid;
                if ev.claimer.is_some() {
                    state.claimer = ev.claimer;
                }
                state.event_id = ev.event_id;
                state.created_at = ev.created_at;
            }
        }
        BountyStatus::Cancelled => {
            if is_creator_or_owner && state.status != BountyStatus::Paid {
                state.status = BountyStatus::Cancelled;
                state.event_id = ev.event_id;
                state.created_at = ev.created_at;
            }
        }
    }
}

/// Parse and cache bounties from events (grouped by issue_event_id, folding
/// status-update chains onto their root bounty while preserving order).
pub fn cache_bounty_events(events: &[NostrEvent]) {
    let mut grouped: HashMap<String, Vec<Bounty>> = HashMap::new();
    for event in events {
        if let Some(bounty) = Bounty::from_event(event) {
            grouped
                .entry(bounty.issue_event_id.clone())
                .or_default()
                .push(bounty);
        }
    }
    let mut cache = CODE_BOUNTIES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for (issue_id, new_bounties) in grouped {
        let mut merged = cache.peek(&issue_id).cloned().unwrap_or_default();
        for b in new_bounties {
            merge_bounty_preserving_order(&mut merged, b);
        }
        dedup_by_event_id(&mut merged, |b| &b.event_id);
        cache.put(issue_id, merged);
    }
}

/// Parse and cache persisted reviews from events (grouped by pr_event_id)
pub fn cache_persisted_review_events(events: &[NostrEvent]) {
    let mut grouped: HashMap<String, Vec<PersistedReview>> = HashMap::new();
    for event in events {
        if let Some(review) = PersistedReview::from_event(event) {
            grouped
                .entry(review.pr_event_id.clone())
                .or_default()
                .push(review);
        }
    }
    let mut cache = CODE_REVIEWS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for (pr_id, new_reviews) in grouped {
        let mut merged = cache.peek(&pr_id).cloned().unwrap_or_default();
        merged.extend(new_reviews);
        dedup_by_event_id(&mut merged, |r| &r.event_id);
        cache.put(pr_id, merged);
    }
}

/// Get snippets by language
pub fn get_snippets_by_language(language: &str) -> Vec<DisplaySnippet> {
    let cache = CODE_SNIPPETS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .filter_map(|(_, snippet)| {
            if snippet.display_language() == Some(language) {
                Some(snippet.clone())
            } else {
                None
            }
        })
        .collect()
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

/// Get watched repos
pub fn get_watched_repos() -> Vec<Repository> {
    let watched = WATCHED_REPOS.read();
    let cache = CODE_REPOS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    watched
        .iter()
        .filter_map(|c| cache.peek(c).cloned())
        .collect()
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

/// Forked repository coordinates (localStorage-persisted)
pub static FORKED_REPOS: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);

/// Check if user has forked a repo
pub fn is_repo_forked(coordinate: &str) -> bool {
    let key = normalize_repo_coord(coordinate);
    FORKED_REPOS.read().contains(&key)
}

/// Track a fork (when user forks a repo)
pub fn track_fork(coordinate: &str) {
    let key = normalize_repo_coord(coordinate);
    FORKED_REPOS.write().insert(key);
    persist_forked_repos();
}

/// Local storage key of the forked-repository list.
const FORKED_REPOS_STORAGE_KEY: &str = "nostr_blue_forked_repos";

/// Load forked repos from local storage.
pub fn load_forked_repos() {
    if let Ok(forked) = crate::platform::storage::get::<Vec<String>>(FORKED_REPOS_STORAGE_KEY) {
        *FORKED_REPOS.write() = forked
            .into_iter()
            .map(|c| normalize_repo_coord(&c))
            .collect();
    }
}

/// Persist forked repos to local storage.
fn persist_forked_repos() {
    let forked: Vec<String> = FORKED_REPOS.read().iter().cloned().collect();
    let _ = crate::platform::storage::set(FORKED_REPOS_STORAGE_KEY, &forked);
}

const README_CACHE_SIZE: usize = 50;
/// README content cache (keyed by coordinate string)
pub static README_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, String>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(README_CACHE_SIZE).unwrap()))
    });

/// Get cached README content
pub fn get_cached_readme(coordinate: &str) -> Option<String> {
    README_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(coordinate)
        .cloned()
}

/// Cache README content
pub fn cache_readme(coordinate: &str, content: String) {
    README_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(coordinate.to_string(), content);
}

/// Build filter for fetching repositories by author
pub fn repo_filter_by_author(pubkey: PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::GitRepoAnnouncement)
        .author(pubkey)
        .limit(limit)
}

/// Build filter for fetching a specific repository
pub fn repo_filter_by_coordinate(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::GitRepoAnnouncement)
        .author(pubkey)
        .identifier(identifier)
}

/// Build filter for fetching issues for a repository
pub fn issues_filter_by_repo(coordinate: &Coordinate) -> Filter {
    Filter::new().kind(Kind::GitIssue).custom_tag(
        SingleLetterTag::from_char('a').unwrap(),
        coordinate.to_string(),
    )
}

/// Build filter for fetching PRs (both Kind 1617 Patches and Kind 1618 Pull Requests) for a repository
pub fn prs_filter_by_repo(coordinate: &Coordinate) -> Filter {
    Filter::new()
        .kinds(vec![Kind::GitPatch, Kind::GitPullRequest])
        .custom_tag(
            SingleLetterTag::from_char('a').unwrap(),
            coordinate.to_string(),
        )
}

/// Build filter for fetching status events for an issue/PR
pub fn status_filter_for_event(event_id: EventId) -> Filter {
    Filter::new()
        .kinds(vec![
            Kind::GitStatusOpen,
            Kind::GitStatusApplied,
            Kind::GitStatusClosed,
            Kind::GitStatusDraft,
        ])
        .event(event_id)
}

/// Build filter for fetching code snippets by author
pub fn snippets_filter_by_author(pubkey: PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::CodeSnippet)
        .author(pubkey)
        .limit(limit)
}

/// Build filter for recent code snippets
pub fn recent_snippets_filter(limit: usize) -> Filter {
    Filter::new().kind(Kind::CodeSnippet).limit(limit)
}

/// Build filter for stars (reactions) on a repository
pub fn stars_filter_for_repo(coordinate: &Coordinate) -> Filter {
    Filter::new().kind(Kind::Reaction).custom_tag(
        SingleLetterTag::from_char('a').unwrap(),
        coordinate.to_string(),
    )
}

/// Initialize the code store for a user
pub async fn initialize_for_user(pubkey: &PublicKey) {
    if *CODE_INITIALIZED.read() {
        return;
    }
    *LOADING_REPOS.write() = true;
    *LOADING_SNIPPETS.write() = true;

    let repo_filter = repo_filter_by_author(*pubkey, 50);
    if let Ok(events) =
        crate::stores::nostr_client::fetch_events_db_merge(repo_filter, Duration::from_secs(10))
            .await
    {
        let deduped = crate::services::git_hosting::relay_routing::dedup_addressable_events(
            crate::services::git_hosting::relay_routing::filter_live_events(events),
        );
        cache_repo_events(&deduped);
        let mut user_repos = USER_REPOS.write();
        user_repos.clear();
        for event in &deduped {
            if let Some(repo) = Repository::from_event(event)
                && !repo.deleted
            {
                let coord = format!(
                    "{}:{}:{}",
                    Kind::GitRepoAnnouncement.as_u16(),
                    repo.pubkey,
                    repo.id,
                );
                user_repos.push(coord);
            }
        }
    }
    *LOADING_REPOS.write() = false;

    let snippet_filter = snippets_filter_by_author(*pubkey, 50);
    if let Ok(events) = crate::stores::nostr_client::fetch_events_db_merge(
        snippet_filter,
        Duration::from_secs(10),
    )
    .await
    {
        let live = crate::services::git_hosting::relay_routing::filter_live_events(events);
        cache_snippet_events(&live);
        let mut user_snippets = USER_SNIPPETS.write();
        user_snippets.clear();
        for event in &live {
            if event.kind == Kind::CodeSnippet {
                user_snippets.push(event.id.to_hex());
            }
        }
    }
    *LOADING_SNIPPETS.write() = false;

    // Best-effort sync of user's GRASP server list (Kind 10317) and watched repos (Kind 10018).
    let _ = crate::stores::grasp_servers::load_user_grasp_list(pubkey).await;
    let _ = crate::services::git_hosting::stars::load_watched_repos_from_relays().await;

    *CODE_INITIALIZED.write() = true;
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
    CODE_BOUNTIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CODE_REVIEWS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    USER_REPOS.write().clear();
    USER_SNIPPETS.write().clear();
    STARRED_REPOS.write().clear();
    WATCHED_REPOS.write().clear();
    FORKED_REPOS.write().clear();
    PAGES_MANIFESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    README_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *CODE_PREFS.write() = CodePrefsData::default();
    *CODE_INITIALIZED.write() = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_runtime(f: impl FnOnce()) {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, f);
    }

    fn make_bounty(keys: &Keys, issue_id: EventId, amount: u64, created_at: u64) -> NostrEvent {
        EventBuilder::new(Kind::Custom(Bounty::KIND), format!("bounty-{amount}"))
            .tags([
                Tag::event(issue_id),
                Tag::custom("amount", [amount.to_string()]),
            ])
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .unwrap()
    }

    fn make_review(keys: &Keys, pr_id: EventId, body: &str, created_at: u64) -> NostrEvent {
        EventBuilder::new(Kind::Custom(PersistedReview::KIND), body)
            .tags([Tag::event(pr_id), Tag::custom("state", ["commented"])])
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .unwrap()
    }

    /// C1: caching `[A, B]` then `[C, A]` deduplicates non-adjacent `A` while
    /// preserving order `[A, B, C]` for both bounties and persisted reviews.
    #[test]
    fn c1_non_adjacent_duplicates_are_removed_preserving_order() {
        with_runtime(|| {
            let keys = Keys::generate();
            let unique_issue = EventBuilder::new(Kind::TextNote, "unique-issue-c1")
                .finalize(&keys)
                .unwrap()
                .id;
            let b_a = make_bounty(&keys, unique_issue, 100, 10);
            let b_b = make_bounty(&keys, unique_issue, 200, 20);
            let b_c = make_bounty(&keys, unique_issue, 300, 30);

            cache_bounty_events(&[b_a.clone(), b_b.clone()]);
            cache_bounty_events(&[b_c.clone(), b_a.clone()]);

            let cached = get_cached_bounties(&unique_issue.to_hex()).unwrap();
            let ids: Vec<String> = cached.into_iter().map(|b| b.event_id).collect();
            assert_eq!(ids, vec![b_a.id.to_hex(), b_b.id.to_hex(), b_c.id.to_hex()]);

            let unique_pr = EventBuilder::new(Kind::TextNote, "unique-pr-c1")
                .finalize(&keys)
                .unwrap()
                .id;
            let r_a = make_review(&keys, unique_pr, "rev-a", 10);
            let r_b = make_review(&keys, unique_pr, "rev-b", 20);
            let r_c = make_review(&keys, unique_pr, "rev-c", 30);

            cache_persisted_review_events(&[r_a.clone(), r_b.clone()]);
            cache_persisted_review_events(&[r_c.clone(), r_a.clone()]);

            let cached_reviews = CODE_REVIEWS_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .peek(&unique_pr.to_hex())
                .cloned()
                .unwrap();
            let review_ids: Vec<String> = cached_reviews.into_iter().map(|r| r.event_id).collect();
            assert_eq!(
                review_ids,
                vec![r_a.id.to_hex(), r_b.id.to_hex(), r_c.id.to_hex()]
            );
        });
    }
}
