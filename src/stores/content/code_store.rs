//! Code Store
//! Handles NIP-34 Git repositories, issues, PRs and NIP-C0 code snippets
#![allow(dead_code)]
#[cfg(feature = "web")]
use crate::services::git_worker::GitWorkerManager;
use crate::stores::grasp_servers;
use crate::utils::nip34::{
    Bounty, Discussion, DisplaySnippet, Issue, IssueStatus, PersistedReview, PullRequest, Release,
    Repository,
};
use crate::utils::nips::nip5a::SiteManifest;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::time::Duration;
const REPO_CACHE_SIZE: usize = 100;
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
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(REPO_CACHE_SIZE).unwrap())));
/// Issue cache (keyed by event ID hex)
pub static CODE_ISSUES_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Issue>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(ISSUE_CACHE_SIZE).unwrap())));
/// Pull Request cache (keyed by event ID hex)
pub static CODE_PRS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, PullRequest>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(PR_CACHE_SIZE).unwrap())));
/// Code Snippet cache (keyed by event ID hex)
pub static CODE_SNIPPETS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, DisplaySnippet>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(SNIPPET_CACHE_SIZE).unwrap())));
/// Discussion cache (keyed by event ID hex)
pub static CODE_DISCUSSIONS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Discussion>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(DISCUSSION_CACHE_SIZE).unwrap())));
/// Release cache (keyed by event ID hex)
pub static CODE_RELEASES_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Release>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(RELEASE_CACHE_SIZE).unwrap())));
/// Bounty cache (keyed by issue_event_id, stores Vec<Bounty>)
pub static CODE_BOUNTIES_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Vec<Bounty>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(BOUNTY_CACHE_SIZE).unwrap())));
/// Persisted review cache (keyed by pr_event_id, stores Vec<PersistedReview>)
pub static CODE_REVIEWS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Vec<PersistedReview>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(REVIEW_CACHE_SIZE).unwrap())));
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
/// Get a repository from cache by coordinate string
pub fn get_cached_repo(coordinate: &str) -> Option<Repository> {
    CODE_REPOS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(coordinate).cloned()
}
/// Cache a repository
pub fn cache_repo(repo: Repository) {
    let coord_str = format!(
        "{}:{}:{}",
        Kind::GitRepoAnnouncement.as_u16(),
        repo.pubkey,
        repo.id,
    );
    CODE_REPOS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(coord_str, repo);
}
/// Parse and cache repositories from events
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
            cache.put(coord_str, repo);
        }
    }
    #[cfg(feature = "web")]
    if GitWorkerManager::is_initialized() {
        GitWorkerManager::update_grasp_servers();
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
        .collect()
}
/// Get an issue from cache by event ID
pub fn get_cached_issue(event_id: &str) -> Option<Issue> {
    CODE_ISSUES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(event_id).cloned()
}
/// Cache an issue
pub fn cache_issue(issue: Issue) {
    CODE_ISSUES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(issue.event_id.clone(), issue);
}
/// Tracks `(created_at, event_id)` of the newest authorized NIP-34 status
/// event applied to each issue/PR event ID so out-of-order status events never
/// overwrite newer statuses (and re-caching the root event never discards them).
static CODE_STATUS_TIMESTAMPS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, (u64, String)>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Verify NIP-34 status authorization: only the issue/PR author, repository
/// owner, or a listed repository maintainer may mutate status.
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

/// Parse and cache issues from events (preserving any newer cached status).
pub fn cache_issue_events(events: &[NostrEvent]) {
    let mut cache = CODE_ISSUES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Some(mut issue) = Issue::from_event(event) {
            if let Some(existing) = cache.peek(&issue.event_id) {
                issue.status = existing.status;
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
            for tag in event.tags.iter() {
                if let Ok(Nip10Tag::Event { id, .. }) = Nip10Tag::try_from(tag) {
                    let target_id = id.to_hex();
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
    CODE_PRS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(event_id).cloned()
}
/// Cache a PR
pub fn cache_pr(pr: PullRequest) {
    CODE_PRS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(pr.event_id.clone(), pr);
}
/// Parse and cache PRs from events (preserving any newer cached status).
pub fn cache_pr_events(events: &[NostrEvent]) {
    let mut cache = CODE_PRS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Some(mut pr) = PullRequest::from_event(event) {
            if let Some(existing) = cache.peek(&pr.event_id) {
                pr.status = existing.status;
            }
            cache.put(pr.event_id.clone(), pr);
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
            for tag in event.tags.iter() {
                if let Ok(Nip10Tag::Event { id, .. }) = Nip10Tag::try_from(tag) {
                    let target_id = id.to_hex();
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
    CODE_SNIPPETS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(event_id).cloned()
}
/// Cache a snippet
pub fn cache_snippet(snippet: DisplaySnippet) {
    CODE_SNIPPETS_CACHE
        .lock().unwrap_or_else(|e| e.into_inner())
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
    CODE_DISCUSSIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(event_id).cloned()
}
/// Parse and cache discussions from events
pub fn cache_discussion_events(events: &[NostrEvent]) {
    let mut cache = CODE_DISCUSSIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Some(discussion) = Discussion::from_event(event) {
            cache.put(discussion.event_id.clone(), discussion);
        }
    }
}
/// Get a release from cache by event ID
pub fn get_cached_release(event_id: &str) -> Option<Release> {
    CODE_RELEASES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(event_id).cloned()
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
    CODE_BOUNTIES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(issue_event_id).cloned()
}
fn dedup_by_event_id<T>(items: &mut Vec<T>, key: impl Fn(&T) -> &str) {
    let mut seen = HashSet::with_capacity(items.len());
    items.retain(|item| seen.insert(key(item).to_string()));
}

/// Parse and cache bounties from events (grouped by issue_event_id)
pub fn cache_bounty_events(events: &[NostrEvent]) {
    use std::collections::HashMap;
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
        merged.extend(new_bounties);
        dedup_by_event_id(&mut merged, |b| &b.event_id);
        cache.put(issue_id, merged);
    }
}
/// Parse and cache persisted reviews from events (grouped by pr_event_id)
pub fn cache_persisted_review_events(events: &[NostrEvent]) {
    use std::collections::HashMap;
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
    STARRED_REPOS.read().contains(coordinate)
}
/// Add a repo to starred
pub fn star_repo(coordinate: &str) {
    STARRED_REPOS.write().insert(coordinate.to_string());
}
/// Remove a repo from starred
pub fn unstar_repo(coordinate: &str) {
    STARRED_REPOS.write().remove(coordinate);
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
/// Watched repository coordinates (localStorage-persisted)
pub static WATCHED_REPOS: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);
/// Check if a repo is watched
pub fn is_repo_watched(coordinate: &str) -> bool {
    WATCHED_REPOS.read().contains(coordinate)
}
/// Watch a repository (adds to local set and persists to localStorage)
pub fn watch_repo(coordinate: &str) {
    WATCHED_REPOS.write().insert(coordinate.to_string());
    persist_watched_repos();
}
/// Unwatch a repository
pub fn unwatch_repo(coordinate: &str) {
    WATCHED_REPOS.write().remove(coordinate);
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
/// Load watched repos from local storage. Called at boot, like the other
/// caches.
pub fn load_watched_repos() {
    if let Ok(watched) = crate::platform::storage::get::<Vec<String>>(WATCHED_REPOS_STORAGE_KEY) {
        *WATCHED_REPOS.write() = watched.into_iter().collect();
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
    FORKED_REPOS.read().contains(coordinate)
}
/// Track a fork (when user forks a repo)
pub fn track_fork(coordinate: &str) {
    FORKED_REPOS.write().insert(coordinate.to_string());
    persist_forked_repos();
}
/// Local storage key of the forked-repository list.
const FORKED_REPOS_STORAGE_KEY: &str = "nostr_blue_forked_repos";
/// Load forked repos from local storage. Called at boot, like the other
/// caches.
pub fn load_forked_repos() {
    if let Ok(forked) = crate::platform::storage::get::<Vec<String>>(FORKED_REPOS_STORAGE_KEY) {
        *FORKED_REPOS.write() = forked.into_iter().collect();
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
/// Build filter for fetching PRs for a repository
pub fn prs_filter_by_repo(coordinate: &Coordinate) -> Filter {
    Filter::new().kind(Kind::GitPatch).custom_tag(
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
        crate::stores::nostr_client::fetch_events_aggregated(repo_filter, Duration::from_secs(10))
            .await
    {
        cache_repo_events(&events);
        let mut user_repos = USER_REPOS.write();
        user_repos.clear();
        for event in &events {
            if let Some(repo) = Repository::from_event(event) {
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
    if let Ok(events) = crate::stores::nostr_client::fetch_events_aggregated(
        snippet_filter,
        Duration::from_secs(10),
    )
    .await
    {
        cache_snippet_events(&events);
        let mut user_snippets = USER_SNIPPETS.write();
        user_snippets.clear();
        for event in &events {
            if event.kind == Kind::CodeSnippet {
                user_snippets.push(event.id.to_hex());
            }
        }
    }
    *LOADING_SNIPPETS.write() = false;
    *CODE_INITIALIZED.write() = true;
}
/// Clear all caches (e.g., on logout)
pub fn clear_caches() {
    CODE_REPOS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CODE_ISSUES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CODE_PRS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CODE_STATUS_TIMESTAMPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CODE_SNIPPETS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CODE_DISCUSSIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CODE_RELEASES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CODE_BOUNTIES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CODE_REVIEWS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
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
            .tags([
                Tag::event(pr_id),
                Tag::custom("state", ["commented"]),
            ])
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
                .lock().unwrap_or_else(|e| e.into_inner())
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
