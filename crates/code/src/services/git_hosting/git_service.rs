//! Git Service - High-level API for git operations
//!
//! Provides a unified interface for git operations using isomorphic-git Web Worker
//! on web and bare `git2` clones in `platform::storage::cache_dir()` on native.
//! Handles clone URL selection, SSRF/DNS hardening, per-repo locking, on-demand
//! ref deepening, commit detail diffs, tags, and native git blame.
use crate::platform::http::http_client;
use crate::services::git_types::{BlameLineEntry, CommitDetailEntry, CommitEntry, FileEntry};
#[cfg(feature = "web")]
use crate::services::git_worker::GitWorkerManager;
use crate::stores::grasp_servers;
use crate::utils::nip34::Repository;
use url;

fn redact_url_for_log(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed) => {
            parsed.set_username("").ok();
            parsed.set_password(Some("")).ok();
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => {
            if url.contains('@')
                && url.contains(':')
                && !url.contains("://")
                && let Some(at_pos) = url.find('@')
            {
                let host_start = at_pos + 1;
                if let Some(colon_pos) = url[host_start..].find(':') {
                    let host = &url[host_start..host_start + colon_pos];
                    return format!(
                        "**REDACTED**@{}:{}",
                        host,
                        &url[host_start + colon_pos + 1..]
                    );
                }
            }
            if let Some(qmark_pos) = url.find('?') {
                format!("{}?**REDACTED**", &url[..qmark_pos])
            } else {
                url.to_string()
            }
        }
    }
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_broadcast()
                && !v4.is_documentation()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && !(a == 100 && (64..=127).contains(&b)) // RFC 6598 CGNAT
                && a != 0
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ip(std::net::IpAddr::V4(mapped));
            }
            let seg0 = v6.segments()[0];
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && (seg0 & 0xfe00) != 0xfc00 // fc00::/7 ULA
                && (seg0 & 0xffc0) != 0xfe80 // fe80::/10 link-local
        }
    }
}

/// Resolve hostname via OS DNS before `git2` connects (when not using a proxy)
/// to defeat DNS-rebinding SSRF targeting loopback or LAN addresses.
#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
fn verify_dns_public_host(raw_url: &str) -> Result<(), String> {
    use std::net::ToSocketAddrs;
    let parsed = url::Url::parse(raw_url).map_err(|e| format!("Invalid clone URL: {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "Clone URL is missing a host".to_string())?;
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {host}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("DNS resolution returned no addresses for {host}"));
    }
    for addr in addrs {
        if !is_public_ip(addr.ip()) {
            return Err(format!(
                "Refusing to connect to non-public address resolved for {host}"
            ));
        }
    }
    Ok(())
}

/// Validate a git branch/tag ref name before interpolating it into a refspec.
fn is_safe_git_ref_name(r: &str) -> bool {
    if r.is_empty()
        || r.len() > 256
        || r.starts_with('-')
        || r.starts_with('/')
        || r.ends_with('/')
        || r.ends_with('.')
        || r.ends_with(".lock")
        || r.contains("..")
        || r.contains("@{")
        || r.contains("//")
    {
        return false;
    }
    !r.bytes().any(|b| {
        b <= 0x20
            || b == 0x7f
            || matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
    })
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
const NATIVE_GIT_MAX_BYTES: usize = 100 * 1024 * 1024;
#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
const NATIVE_GIT_MAX_OBJECTS: usize = 50_000;

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
const MAX_CLONE_LOCK_ENTRIES: usize = 128;

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
fn acquire_or_insert_repo_lock(
    map: &mut std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>,
    dir: &str,
    max_entries: usize,
) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::sync::Arc;
    if let Some(existing) = map.get(dir).and_then(std::sync::Weak::upgrade) {
        return existing;
    }
    if map.len() >= max_entries {
        map.retain(|_, weak| weak.strong_count() > 0);
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    map.insert(dir.to_string(), Arc::downgrade(&lock));
    lock
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
fn native_repo_lock(dir: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock, Weak};
    static CLONE_LOCKS: OnceLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let mut map = CLONE_LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    acquire_or_insert_repo_lock(&mut map, dir, MAX_CLONE_LOCK_ENTRIES)
}

/// Build hardened `git2::FetchOptions` shared by both `ensure_cloned` and
/// `fetch_ref`: enforces fail-closed proxy routing (refusing clearnet fallback
/// when SOCKS5/onion proxy is active), disables HTTP redirects, verifies public
/// DNS when direct, and caps downloaded bytes & object counts.
#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
fn build_native_fetch_options(
    clone_url: &str,
    active_proxy: Option<&str>,
    depth: i32,
) -> Result<(git2::FetchOptions<'static>, std::sync::Arc<std::sync::atomic::AtomicBool>), String> {
    let mut fetch_opts = git2::FetchOptions::new();
    fetch_opts.depth(depth);
    // Block HTTP 301/302 redirect SSRF to private/loopback hosts.
    fetch_opts.follow_redirects(git2::RemoteRedirect::None);
    let mut using_proxy = false;
    if let Some(spec) = active_proxy {
        let trimmed = spec.trim();
        let is_onion_target = url::Url::parse(clone_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
            .is_some_and(|h| h.ends_with(".onion"));
        let proxy_url_for_git = if let Some(rest) = trimmed.strip_prefix("onion://") {
            is_onion_target.then(|| format!("socks5h://{rest}"))
        } else if !trimmed.is_empty() {
            Some(trimmed.to_string())
        } else {
            None
        };
        if let Some(p_url) = proxy_url_for_git {
            let lower = p_url.to_ascii_lowercase();
            if !lower.starts_with("http://") && !lower.starts_with("https://") {
                return Err(
                    "Native Git network operations require an HTTP CONNECT proxy (e.g. Tor HTTPTunnelPort http://127.0.0.1:8118); libgit2 does not support SOCKS5 proxies and refuses to connect directly."
                        .to_string(),
                );
            }
            let mut proxy_opts = git2::ProxyOptions::new();
            proxy_opts.url(&p_url);
            fetch_opts.proxy_options(proxy_opts);
            using_proxy = true;
        }
    }
    if !using_proxy {
        verify_dns_public_host(clone_url)?;
    }
    let limit_exceeded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let limit_flag = limit_exceeded.clone();
    let mut callbacks = git2::RemoteCallbacks::new();
    callbacks.transfer_progress(move |stats| {
        if stats.received_bytes() > NATIVE_GIT_MAX_BYTES
            || stats.received_objects() > NATIVE_GIT_MAX_OBJECTS
            || stats.total_objects() > NATIVE_GIT_MAX_OBJECTS
        {
            limit_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            return false;
        }
        true
    });
    fetch_opts.remote_callbacks(callbacks);
    Ok((fetch_opts, limit_exceeded))
}

/// Opportunistic LRU eviction of native bare git caches so cache_dir stays bounded.
#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
fn evict_native_git_cache_if_needed(cache_root: &std::path::Path, keep_dir: &std::path::Path) {
    const MAX_CACHED_REPOS: usize = 24;
    let Ok(entries) = std::fs::read_dir(cache_root) else {
        return;
    };
    let mut dirs: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() || path == keep_dir {
                return None;
            }
            let modified = entry.metadata().and_then(|m| m.modified()).ok();
            Some((path, modified))
        })
        .collect();
    if dirs.len() < MAX_CACHED_REPOS {
        return;
    }
    use nostrblue_protocol::CompactSortExt;
    dirs.sort_compact_by_key(|(_, mtime)| *mtime);
    let to_remove = dirs.len().saturating_sub(MAX_CACHED_REPOS - 1);
    for (old_dir, _) in dirs.into_iter().take(to_remove) {
        let _ = std::fs::remove_dir_all(&old_dir);
    }
}

/// Git Service for repository operations
///
/// Provides high-level methods for browsing files, reading content, commit logs,
/// tags, commit diffs, branch comparison, and native git blame.
pub struct GitService;

impl Default for GitService {
    fn default() -> Self {
        Self::new()
    }
}

impl GitService {
    /// Create a new GitService
    pub fn new() -> Self {
        Self
    }

    /// Initialize the git worker (call once on app startup)
    pub async fn init() -> Result<(), String> {
        #[cfg(feature = "web")]
        {
            GitWorkerManager::init().await
        }
        #[cfg(not(feature = "web"))]
        {
            Ok(())
        }
    }

    /// Check if git worker is initialized
    pub fn is_initialized() -> bool {
        #[cfg(feature = "web")]
        {
            GitWorkerManager::is_initialized()
        }
        #[cfg(not(feature = "web"))]
        {
            true
        }
    }

    /// Get a collision-resistant directory path for a repository by hashing the
    /// full `repo.naddr` with SHA-256 (32 hex chars = 128 bits).
    fn get_dir(repo: &Repository) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(repo.naddr.as_bytes());
        let id: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
        #[cfg(feature = "web")]
        {
            format!("/repos/{}", id)
        }
        #[cfg(not(feature = "web"))]
        {
            format!("nostr-blue/git-cache/{}", id)
        }
    }

    #[cfg(all(
        not(feature = "web"),
        any(feature = "desktop", feature = "mobile_platform")
    ))]
    fn native_path(dir: &str) -> String {
        crate::platform::storage::cache_dir()
            .join(dir)
            .to_string_lossy()
            .to_string()
    }

    /// Select the best clone URL for a repository
    ///
    /// Prefers GRASP/ngit HTTPS URLs (CORS enabled), then the first public
    /// `https://` URL (avoiding SSH/git:// URLs that browser/native HTTPS
    /// clone cannot use), falling back to the first URL only if none match.
    pub fn select_clone_url(repo: &Repository) -> Option<String> {
        for url in &repo.clone {
            if Self::is_grasp_url(url)
                && nostrblue_protocol::validation::is_public_media_url(url)
            {
                return Some(url.clone());
            }
        }
        if let Some(https_url) = repo
            .clone
            .iter()
            .find(|u| nostrblue_protocol::validation::is_public_media_url(u))
        {
            return Some(https_url.clone());
        }
        repo.clone.first().cloned()
    }

    /// Check if a URL points to a known GRASP server
    fn is_grasp_url(url: &str) -> bool {
        url::Url::parse(url)
            .ok()
            .and_then(|u| u.domain().map(|d| d.to_string()))
            .map(|domain| grasp_servers::is_grasp_server(&domain))
            .unwrap_or(false)
    }

    /// Ensure a repository is cloned and ready
    ///
    /// Returns the directory path where the repo is cloned.
    /// If already cloned, returns immediately. Otherwise clones first.
    pub async fn ensure_cloned(&self, repo: &Repository) -> Result<String, String> {
        let dir = Self::get_dir(repo);
        let clone_url =
            Self::select_clone_url(repo).ok_or_else(|| "No clone URL available".to_string())?;
        if clone_url.trim().starts_with("htree://") {
            return Err(
                "This repository is hosted via peer-to-peer htree://; add an HTTPS mirror or clone locally with hashtree tooling to browse its files in-app."
                    .to_string(),
            );
        }
        // Refuse local filesystem paths, file://, ssh://, loopback, and private
        // network targets from untrusted NIP-34 kind-30617 clone tags.
        if !nostrblue_protocol::validation::is_public_media_url(&clone_url) {
            return Err(format!(
                "Refusing to clone repository from non-public or non-HTTPS URL: {}",
                redact_url_for_log(&clone_url)
            ));
        }
        #[cfg(feature = "web")]
        {
            if GitWorkerManager::repo_exists(&dir).await {
                return Ok(dir);
            }
            log::info!("Cloning {} to {}", redact_url_for_log(&clone_url), dir);
            GitWorkerManager::clone_repo(&clone_url, &dir, 1).await?;
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let repo_lock = native_repo_lock(&dir);
            let _guard = repo_lock.lock().await;
            let native_dir = Self::native_path(&dir);
            let is_cloned_repo = |p: &std::path::Path| -> bool {
                p.join(".git").exists() || (p.join("HEAD").exists() && p.join("objects").exists())
            };
            if is_cloned_repo(std::path::Path::new(&native_dir)) {
                return Ok(dir);
            }
            log::info!("Cloning {} to {}", redact_url_for_log(&clone_url), dir);
            let dir_clone = native_dir.clone();
            let active_proxy = crate::stores::ui::settings_store::get_proxy_url();
            tokio::task::spawn_blocking(move || {
                let path = std::path::Path::new(&dir_clone);
                if is_cloned_repo(path) {
                    return Ok(());
                }
                let (fetch_opts, limit_exceeded) =
                    build_native_fetch_options(&clone_url, active_proxy.as_deref(), 1)?;
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                    evict_native_git_cache_if_needed(parent, path);
                }
                std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
                let mut builder = git2::build::RepoBuilder::new();
                builder.bare(true);
                builder.fetch_options(fetch_opts);
                match builder.clone(&clone_url, path) {
                    Ok(_) => Ok(()),
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(path);
                        if limit_exceeded.load(std::sync::atomic::Ordering::SeqCst) {
                            Err(format!(
                                "Repository clone aborted: exceeds safety limit ({} MiB / {} objects)",
                                NATIVE_GIT_MAX_BYTES / (1024 * 1024),
                                NATIVE_GIT_MAX_OBJECTS
                            ))
                        } else {
                            Err(e.to_string())
                        }
                    }
                }
            })
            .await
            .map_err(|e| e.to_string())??;
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            return Err("Git cloning is not available in this build configuration".to_string());
        }
        log::info!("Clone complete for repo dir: {}", dir);
        Ok(dir)
    }

    /// Deepen history or fetch a specific branch/tag on demand (beyond shallow `depth=1`).
    pub async fn fetch_ref(
        &self,
        repo: &Repository,
        git_ref: Option<&str>,
        depth: u32,
    ) -> Result<(), String> {
        if let Some(r) = git_ref
            && !r.is_empty()
            && r != "HEAD"
            && !is_safe_git_ref_name(r)
        {
            return Err("Invalid git reference name".to_string());
        }
        let dir = self.ensure_cloned(repo).await?;
        let clone_url =
            Self::select_clone_url(repo).ok_or_else(|| "No clone URL available".to_string())?;
        if !nostrblue_protocol::validation::is_public_media_url(&clone_url) {
            return Err(format!(
                "Refusing to fetch repository from non-public or non-HTTPS URL: {}",
                redact_url_for_log(&clone_url)
            ));
        }
        #[cfg(feature = "web")]
        {
            GitWorkerManager::fetch_ref(&clone_url, &dir, git_ref, depth).await
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let repo_lock = native_repo_lock(&dir);
            let _guard = repo_lock.lock().await;
            let dir_clone = Self::native_path(&dir);
            let ref_owned = git_ref.map(ToString::to_string);
            let active_proxy = crate::stores::ui::settings_store::get_proxy_url();
            tokio::task::spawn_blocking(move || {
                let (mut fetch_opts, limit_exceeded) =
                    build_native_fetch_options(&clone_url, active_proxy.as_deref(), depth as i32)?;
                let git_repo = git2::Repository::open(&dir_clone).map_err(|e| e.to_string())?;
                let mut remote = git_repo
                    .find_remote("origin")
                    .or_else(|_| git_repo.remote_anonymous(&clone_url))
                    .map_err(|e| e.to_string())?;
                let fetch_result = match ref_owned {
                    Some(r) if !r.is_empty() && r != "HEAD" => {
                        let branch_spec = format!("+refs/heads/{r}:refs/heads/{r}");
                        let tag_spec = format!("+refs/tags/{r}:refs/tags/{r}");
                        remote
                            .fetch(&[branch_spec.as_str()], Some(&mut fetch_opts), None)
                            .or_else(|_| {
                                remote.fetch(&[tag_spec.as_str()], Some(&mut fetch_opts), None)
                            })
                    }
                    _ => remote.fetch(
                        &["+refs/heads/*:refs/remotes/origin/*"],
                        Some(&mut fetch_opts),
                        None,
                    ),
                };
                match fetch_result {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        if limit_exceeded.load(std::sync::atomic::Ordering::SeqCst) {
                            Err(format!(
                                "Repository fetch aborted: exceeds safety limit ({} MiB / {} objects)",
                                NATIVE_GIT_MAX_BYTES / (1024 * 1024),
                                NATIVE_GIT_MAX_OBJECTS
                            ))
                        } else {
                            Err(e.to_string())
                        }
                    }
                }
            })
            .await
            .map_err(|e| e.to_string())?
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = (dir, clone_url, git_ref, depth);
            Err("Git fetch is not available in this build configuration".to_string())
        }
    }

    /// List files in a directory
    pub async fn list_files(
        &self,
        repo: &Repository,
        path: &str,
        git_ref: Option<&str>,
    ) -> Result<Vec<FileEntry>, String> {
        let dir = self.ensure_cloned(repo).await?;
        let git_ref_str = git_ref.unwrap_or("HEAD").to_string();
        #[cfg(feature = "web")]
        {
            match GitWorkerManager::list_files(&dir, path, &git_ref_str).await {
                Ok(entries) => Ok(entries),
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), 1).await;
                    GitWorkerManager::list_files(&dir, path, &git_ref_str).await
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let path = path.to_string();
            let dir_clone = Self::native_path(&dir);
            let res = tokio::task::spawn_blocking({
                let dir_clone = dir_clone.clone();
                let path = path.clone();
                let git_ref_str = git_ref_str.clone();
                move || crate::services::git_native::list_files(&dir_clone, &path, &git_ref_str)
            })
            .await
            .map_err(|e| e.to_string())?;
            match res {
                Ok(entries) => Ok(entries),
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), 1).await;
                    tokio::task::spawn_blocking(move || {
                        crate::services::git_native::list_files(&dir_clone, &path, &git_ref_str)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = (dir, path, git_ref_str);
            Err("Git backend unavailable".to_string())
        }
    }

    /// Read file content as raw bytes (binary-safe)
    pub async fn read_file_bytes(
        &self,
        repo: &Repository,
        filepath: &str,
        git_ref: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        let dir = self.ensure_cloned(repo).await?;
        let git_ref_str = git_ref.unwrap_or("HEAD").to_string();
        #[cfg(feature = "web")]
        {
            match GitWorkerManager::read_file_bytes(&dir, filepath, &git_ref_str).await {
                Ok(bytes) => Ok(bytes),
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), 1).await;
                    GitWorkerManager::read_file_bytes(&dir, filepath, &git_ref_str).await
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let filepath = filepath.to_string();
            let dir_clone = Self::native_path(&dir);
            let res = tokio::task::spawn_blocking({
                let dir_clone = dir_clone.clone();
                let filepath = filepath.clone();
                let git_ref_str = git_ref_str.clone();
                move || {
                    crate::services::git_native::read_file_bytes(&dir_clone, &filepath, &git_ref_str)
                }
            })
            .await
            .map_err(|e| e.to_string())?;
            match res {
                Ok(bytes) => Ok(bytes),
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), 1).await;
                    tokio::task::spawn_blocking(move || {
                        crate::services::git_native::read_file_bytes(
                            &dir_clone,
                            &filepath,
                            &git_ref_str,
                        )
                    })
                    .await
                    .map_err(|e| e.to_string())?
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = (dir, filepath, git_ref_str);
            Err("Git backend unavailable".to_string())
        }
    }

    /// Read file content
    pub async fn read_file(
        &self,
        repo: &Repository,
        filepath: &str,
        git_ref: Option<&str>,
    ) -> Result<String, String> {
        let dir = self.ensure_cloned(repo).await?;
        let git_ref_str = git_ref.unwrap_or("HEAD").to_string();
        #[cfg(feature = "web")]
        {
            match GitWorkerManager::read_file(&dir, filepath, &git_ref_str).await {
                Ok(content) => Ok(content),
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), 1).await;
                    GitWorkerManager::read_file(&dir, filepath, &git_ref_str).await
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let filepath = filepath.to_string();
            let dir_clone = Self::native_path(&dir);
            let res = tokio::task::spawn_blocking({
                let dir_clone = dir_clone.clone();
                let filepath = filepath.clone();
                let git_ref_str = git_ref_str.clone();
                move || crate::services::git_native::read_file(&dir_clone, &filepath, &git_ref_str)
            })
            .await
            .map_err(|e| e.to_string())?;
            match res {
                Ok(content) => Ok(content),
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), 1).await;
                    tokio::task::spawn_blocking(move || {
                        crate::services::git_native::read_file(&dir_clone, &filepath, &git_ref_str)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = (dir, filepath, git_ref_str);
            Err("Git backend unavailable".to_string())
        }
    }

    /// Get branch list
    pub async fn get_branches(&self, repo: &Repository) -> Result<Vec<String>, String> {
        let dir = self.ensure_cloned(repo).await?;
        #[cfg(feature = "web")]
        {
            GitWorkerManager::get_branches(&dir).await
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let dir_clone = Self::native_path(&dir);
            tokio::task::spawn_blocking(move || {
                crate::services::git_native::get_branches(&dir_clone)
            })
            .await
            .map_err(|e| e.to_string())?
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = dir;
            Err("Git backend unavailable".to_string())
        }
    }

    /// Get tag list
    pub async fn get_tags(&self, repo: &Repository) -> Result<Vec<String>, String> {
        let dir = self.ensure_cloned(repo).await?;
        #[cfg(feature = "web")]
        {
            GitWorkerManager::get_tags(&dir).await
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let dir_clone = Self::native_path(&dir);
            tokio::task::spawn_blocking(move || crate::services::git_native::list_tags(&dir_clone))
                .await
                .map_err(|e| e.to_string())?
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = dir;
            Err("Git backend unavailable".to_string())
        }
    }

    /// Get commit log (auto-deepening shallow clones when more than 1 commit is requested).
    pub async fn get_log(
        &self,
        repo: &Repository,
        git_ref: Option<&str>,
        count: u32,
    ) -> Result<Vec<CommitEntry>, String> {
        let dir = self.ensure_cloned(repo).await?;
        let git_ref_str = git_ref.unwrap_or("HEAD").to_string();
        #[cfg(feature = "web")]
        {
            let mut log = match GitWorkerManager::get_log(&dir, &git_ref_str, count).await {
                Ok(entries) => entries,
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), count).await;
                    GitWorkerManager::get_log(&dir, &git_ref_str, count).await?
                }
                Err(e) => return Err(e),
            };
            if log.len() <= 1
                && count > 1
                && self.fetch_ref(repo, git_ref, count).await.is_ok()
                && let Ok(deeper) = GitWorkerManager::get_log(&dir, &git_ref_str, count).await
            {
                log = deeper;
            }
            Ok(log)
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let dir_clone = Self::native_path(&dir);
            let first = tokio::task::spawn_blocking({
                let dir_clone = dir_clone.clone();
                let git_ref_str = git_ref_str.clone();
                move || crate::services::git_native::get_log(&dir_clone, &git_ref_str, count)
            })
            .await
            .map_err(|e| e.to_string())?;
            let mut log = match first {
                Ok(entries) => entries,
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), count).await;
                    tokio::task::spawn_blocking({
                        let dir_clone = dir_clone.clone();
                        let git_ref_str = git_ref_str.clone();
                        move || {
                            crate::services::git_native::get_log(&dir_clone, &git_ref_str, count)
                        }
                    })
                    .await
                    .map_err(|e| e.to_string())??
                }
                Err(e) => return Err(e),
            };
            if log.len() <= 1
                && count > 1
                && self.fetch_ref(repo, git_ref, count).await.is_ok()
                && let Ok(Ok(deeper)) = tokio::task::spawn_blocking(move || {
                    crate::services::git_native::get_log(&dir_clone, &git_ref_str, count)
                })
                .await
            {
                log = deeper;
            }
            Ok(log)
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = (dir, git_ref_str, count);
            Err("Git backend unavailable".to_string())
        }
    }

    /// Get detailed commit info + unified patch diff (works for GRASP & self-hosted repos).
    pub async fn get_commit_detail(
        &self,
        repo: &Repository,
        sha: &str,
    ) -> Result<CommitDetailEntry, String> {
        let dir = self.ensure_cloned(repo).await?;
        #[cfg(feature = "web")]
        {
            match GitWorkerManager::commit_detail(&dir, sha).await {
                Ok(detail) => Ok(detail),
                Err(_) => {
                    let _ = self.fetch_ref(repo, None, 50).await;
                    GitWorkerManager::commit_detail(&dir, sha).await
                }
            }
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let dir_clone = Self::native_path(&dir);
            let sha_owned = sha.to_string();
            let first = tokio::task::spawn_blocking({
                let dir_clone = dir_clone.clone();
                let sha_owned = sha_owned.clone();
                move || crate::services::git_native::get_commit_detail(&dir_clone, &sha_owned)
            })
            .await
            .map_err(|e| e.to_string())?;
            match first {
                Ok(detail) => Ok(detail),
                Err(_) => {
                    let _ = self.fetch_ref(repo, None, 50).await;
                    tokio::task::spawn_blocking(move || {
                        crate::services::git_native::get_commit_detail(&dir_clone, &sha_owned)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                }
            }
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = (dir, sha);
            Err("Git backend unavailable".to_string())
        }
    }

    /// Compute line-by-line git blame for a file (native `git2`; on web falls back to file-level commit info).
    pub async fn blame_file(
        &self,
        repo: &Repository,
        filepath: &str,
        git_ref: Option<&str>,
    ) -> Result<Vec<BlameLineEntry>, String> {
        let dir = self.ensure_cloned(repo).await?;
        let git_ref_str = git_ref.unwrap_or("HEAD").to_string();
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let _ = self.fetch_ref(repo, git_ref, 50).await;
            let dir_clone = Self::native_path(&dir);
            let fp = filepath.to_string();
            tokio::task::spawn_blocking(move || {
                crate::services::git_native::blame_file(&dir_clone, &fp, &git_ref_str)
            })
            .await
            .map_err(|e| e.to_string())?
        }
        #[cfg(feature = "web")]
        {
            let content = match GitWorkerManager::read_file(&dir, filepath, &git_ref_str).await {
                Ok(c) => c,
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), 1).await;
                    GitWorkerManager::read_file(&dir, filepath, &git_ref_str).await?
                }
                Err(e) => return Err(e),
            };
            let latest = GitWorkerManager::get_log(&dir, &git_ref_str, 1)
                .await
                .ok()
                .and_then(|mut v| (!v.is_empty()).then(|| v.remove(0)));
            let (oid, author, email, timestamp, summary) = match latest {
                Some(c) => (
                    c.oid,
                    c.author,
                    c.email,
                    c.timestamp,
                    c.message.lines().next().unwrap_or("").to_string(),
                ),
                None => (
                    git_ref_str,
                    "Unknown".to_string(),
                    String::new(),
                    0,
                    String::new(),
                ),
            };
            Ok(content
                .lines()
                .enumerate()
                .map(|(idx, line)| BlameLineEntry {
                    line_number: idx + 1,
                    commit_oid: oid.clone(),
                    author: author.clone(),
                    email: email.clone(),
                    timestamp,
                    summary: summary.clone(),
                    content: line.to_string(),
                })
                .collect())
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = (dir, filepath, git_ref_str);
            Err("Git blame unavailable".to_string())
        }
    }

    /// List all file paths recursively (flat list for fuzzy finder)
    pub async fn list_all_files(
        &self,
        repo: &Repository,
        git_ref: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let dir = self.ensure_cloned(repo).await?;
        let git_ref_str = git_ref.unwrap_or("HEAD").to_string();
        #[cfg(feature = "web")]
        {
            match GitWorkerManager::list_all_paths(&dir, &git_ref_str).await {
                Ok(paths) => Ok(paths),
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), 1).await;
                    GitWorkerManager::list_all_paths(&dir, &git_ref_str).await
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let dir_clone = Self::native_path(&dir);
            let res = tokio::task::spawn_blocking({
                let dir_clone = dir_clone.clone();
                let git_ref_str = git_ref_str.clone();
                move || crate::services::git_native::list_all_paths(&dir_clone, &git_ref_str)
            })
            .await
            .map_err(|e| e.to_string())?;
            match res {
                Ok(paths) => Ok(paths),
                Err(_) if git_ref_str != "HEAD" => {
                    let _ = self.fetch_ref(repo, Some(&git_ref_str), 1).await;
                    tokio::task::spawn_blocking(move || {
                        crate::services::git_native::list_all_paths(&dir_clone, &git_ref_str)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                }
                Err(e) => Err(e),
            }
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = (dir, git_ref_str);
            Err("Git backend unavailable".to_string())
        }
    }

    /// Compare two refs and generate a unified diff.
    ///
    /// Tries GitHub REST compare API BEFORE cloning so GitHub repos compare instantaneously.
    pub async fn compare_refs(
        &self,
        repo: &Repository,
        base: &str,
        head: &str,
    ) -> Result<String, String> {
        if extract_github_info(repo).is_some()
            && let Ok(diff) = compare_refs_github(repo, base, head).await
        {
            return Ok(diff);
        }
        let dir = self.ensure_cloned(repo).await?;
        #[cfg(feature = "web")]
        {
            match GitWorkerManager::diff_refs(&dir, base, head).await {
                Ok(diff) => Ok(diff),
                Err(_) => {
                    let _ = self.fetch_ref(repo, Some(base), 50).await;
                    let _ = self.fetch_ref(repo, Some(head), 50).await;
                    match GitWorkerManager::diff_refs(&dir, base, head).await {
                        Ok(diff) => Ok(diff),
                        Err(e) => {
                            log::warn!("Local diff failed, falling back to GitHub API: {e}");
                            compare_refs_github(repo, base, head).await.map_err(|_| e)
                        }
                    }
                }
            }
        }
        #[cfg(all(
            not(feature = "web"),
            any(feature = "desktop", feature = "mobile_platform")
        ))]
        {
            let dir_clone = Self::native_path(&dir);
            let base_owned = base.to_string();
            let head_owned = head.to_string();
            let first = tokio::task::spawn_blocking({
                let dir_clone = dir_clone.clone();
                let base_owned = base_owned.clone();
                let head_owned = head_owned.clone();
                move || crate::services::git_native::diff_refs(&dir_clone, &base_owned, &head_owned)
            })
            .await
            .map_err(|e| e.to_string())?;
            match first {
                Ok(diff) => Ok(diff),
                Err(_) => {
                    let _ = self.fetch_ref(repo, Some(base), 50).await;
                    let _ = self.fetch_ref(repo, Some(head), 50).await;
                    match tokio::task::spawn_blocking(move || {
                        crate::services::git_native::diff_refs(
                            &dir_clone,
                            &base_owned,
                            &head_owned,
                        )
                    })
                    .await
                    .map_err(|e| e.to_string())?
                    {
                        Ok(diff) => Ok(diff),
                        Err(e) => {
                            log::warn!("Native diff failed, falling back to GitHub API: {e}");
                            compare_refs_github(repo, base, head).await.map_err(|_| e)
                        }
                    }
                }
            }
        }
        #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
        {
            let _ = dir;
            compare_refs_github(repo, base, head).await
        }
    }
}

/// Global git service instance
static GIT_SERVICE: std::sync::OnceLock<GitService> = std::sync::OnceLock::new();

/// Get the global git service instance
pub fn git_service() -> &'static GitService {
    GIT_SERVICE.get_or_init(GitService::new)
}

/// Hard byte cap on GitHub compare diff responses (8 MiB).
const MAX_GITHUB_DIFF_BYTES: usize = 8 * 1024 * 1024;

/// Compare two refs using GitHub API
///
/// Returns the diff content as a string. Only works for GitHub-hosted repositories.
pub async fn compare_refs_github(
    repo: &Repository,
    base: &str,
    head: &str,
) -> Result<String, String> {
    let (owner, repo_name) = extract_github_info(repo).ok_or("Not a GitHub repository")?;
    let encoded_base = urlencoding::encode(base);
    let encoded_head = urlencoding::encode(head);
    let url = format!(
        "https://api.github.com/repos/{}/{}/compare/{}...{}",
        owner, repo_name, encoded_base, encoded_head
    );
    let req = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .header("Accept", "application/vnd.github.v3.diff")
        .header("User-Agent", "nostr-blue");
    let resp = crate::platform::http::send_with_timeout(req, "GitHub compare diff")
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API returned status {}", resp.status()));
    }
    crate::platform::http::read_response_text_bounded(resp, MAX_GITHUB_DIFF_BYTES)
        .await
        .map_err(|e| format!("Failed to read response: {}", e))
}

/// Extract owner and repo name from a Repository's GitHub URLs
pub(crate) fn extract_github_info(repo: &Repository) -> Option<(String, String)> {
    use super::github_import::parse_github_url;
    for url in repo.web.iter().chain(repo.clone.iter()) {
        if let Some(parts) = parse_github_url(url) {
            return Some(parts);
        }
    }
    None
}

#[cfg(all(
    test,
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Weak};

    #[test]
    fn clone_locks_reuse_live_mutex_and_prune_idle_entries() {
        let mut map: HashMap<String, Weak<tokio::sync::Mutex<()>>> = HashMap::new();
        let active = acquire_or_insert_repo_lock(&mut map, "repo-active", 2);
        let active_again = acquire_or_insert_repo_lock(&mut map, "repo-active", 2);
        assert!(Arc::ptr_eq(&active, &active_again));
        drop(active_again);

        // Acquire and immediately drop an idle repo lock.
        let _ = acquire_or_insert_repo_lock(&mut map, "repo-idle", 2);
        assert_eq!(map.len(), 2);

        // Inserting a third entry at cap prunes the idle lock while preserving the live one.
        let third = acquire_or_insert_repo_lock(&mut map, "repo-third", 2);
        assert_eq!(map.len(), 2);
        assert!(map.contains_key("repo-active"));
        assert!(!map.contains_key("repo-idle"));
        assert!(map.contains_key("repo-third"));
        drop(active);
        drop(third);
    }
}
