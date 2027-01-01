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

/// Build the Git Smart HTTP endpoint URL for `service` from a base remote URL.
#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
fn git_smart_endpoint_url(base_url: &str, service: git2::transport::Service) -> Result<String, String> {
    let trimmed = base_url.trim_end_matches('/');
    match service {
        git2::transport::Service::UploadPackLs => {
            Ok(format!("{trimmed}/info/refs?service=git-upload-pack"))
        }
        git2::transport::Service::UploadPack => Ok(format!("{trimmed}/git-upload-pack")),
        git2::transport::Service::ReceivePackLs | git2::transport::Service::ReceivePack => {
            Err("Git push (receive-pack) is not enabled in the read-only native transport".to_string())
        }
    }
}

/// Validate a native Git HTTPS URL and resolve + pin public IPs via
/// `nostrblue_protocol::validation::is_public_ip` (closing DNS-rebinding TOCTOU).
#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
async fn build_pinned_git_http_client(raw_url: &str) -> Result<reqwest::Client, String> {
    if !nostrblue_protocol::validation::is_public_media_url(raw_url) {
        return Err(format!(
            "Refusing to connect to non-public or non-HTTPS Git URL: {}",
            redact_url_for_log(raw_url)
        ));
    }
    let parsed = url::Url::parse(raw_url).map_err(|e| format!("Invalid Git URL: {e}"))?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "Git URL is missing a host".to_string())?;
    let port = parsed.port_or_known_default().unwrap_or(443);

    if crate::platform::http::is_onion_host(host) {
        if !crate::platform::http::is_proxy_active() {
            return Err("Tor/SOCKS5 proxy is required for .onion Git remotes".to_string());
        }
        return crate::platform::http::pinned_streaming_http_client(host, &[]);
    }

    if crate::platform::http::is_full_proxy_active() {
        return crate::platform::http::pinned_streaming_http_client(host, &[]);
    }

    let addrs = crate::platform::http::resolve_and_validate_public_host(
        host,
        port,
        nostrblue_protocol::validation::is_non_public_ip,
    )
    .await?;
    crate::platform::http::pinned_streaming_http_client(host, &addrs)
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
const MAX_UPLOAD_PACK_REQUEST_BYTES: usize = 16 * 1024 * 1024;

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
const NATIVE_GIT_HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
struct PinnedHttpsSubtransport {
    cached_client: std::sync::Mutex<Option<(String, reqwest::Client)>>,
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
impl PinnedHttpsSubtransport {
    fn new() -> Self {
        Self {
            cached_client: std::sync::Mutex::new(None),
        }
    }
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
struct PinnedHttpsStream {
    rt: tokio::runtime::Handle,
    client: reqwest::Client,
    endpoint_url: String,
    service: git2::transport::Service,
    request_body: Vec<u8>,
    response: Option<reqwest::Response>,
    read_buf: Vec<u8>,
    read_pos: usize,
    bytes_received: usize,
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
impl PinnedHttpsStream {
    fn ensure_response(&mut self) -> std::io::Result<()> {
        if self.response.is_some() {
            return Ok(());
        }
        let (expected_content_type, req_builder) = match self.service {
            git2::transport::Service::UploadPackLs => (
                "application/x-git-upload-pack-advertisement",
                self.client
                    .get(&self.endpoint_url)
                    .header("Accept", "application/x-git-upload-pack-advertisement")
                    .header("User-Agent", "git/nostr-blue"),
            ),
            git2::transport::Service::UploadPack => {
                let body = std::mem::take(&mut self.request_body);
                (
                    "application/x-git-upload-pack-result",
                    self.client
                        .post(&self.endpoint_url)
                        .header("Content-Type", "application/x-git-upload-pack-request")
                        .header("Accept", "application/x-git-upload-pack-result")
                        .header("User-Agent", "git/nostr-blue")
                        .body(body),
                )
            }
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "Unsupported Git service",
                ));
            }
        };

        let resp = self
            .rt
            .block_on(tokio::time::timeout(
                NATIVE_GIT_HTTP_TIMEOUT,
                req_builder.send(),
            ))
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Git HTTPS request timed out",
                )
            })?
            .map_err(|e| std::io::Error::other(format!("Git HTTPS request failed: {}", e.without_url())))?;

        let status = resp.status();
        if status.is_redirection() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("Git HTTPS redirect blocked ({status})"),
            ));
        }
        if status != reqwest::StatusCode::OK {
            return Err(std::io::Error::other(format!(
                "Git HTTPS server returned unexpected HTTP status {status}"
            )));
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|ct| ct.split(';').next().unwrap_or("").trim())
            .unwrap_or("");
        if !content_type.eq_ignore_ascii_case(expected_content_type) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "Unexpected Git HTTP Content-Type '{content_type}' (expected '{expected_content_type}')"
                ),
            ));
        }

        self.response = Some(resp);
        Ok(())
    }
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
impl std::io::Write for PinnedHttpsStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.service != git2::transport::Service::UploadPack {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Cannot write request body to read-only Git info/refs service",
            ));
        }
        if self.response.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "Cannot write after Git HTTP response has started",
            ));
        }
        if self
            .request_body
            .len()
            .saturating_add(buf.len())
            > MAX_UPLOAD_PACK_REQUEST_BYTES
        {
            return Err(std::io::Error::other(
                "Git upload-pack request exceeds maximum size limit",
            ));
        }
        self.request_body.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
impl std::io::Read for PinnedHttpsStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.ensure_response()?;
        if self.read_pos < self.read_buf.len() {
            let remaining = &self.read_buf[self.read_pos..];
            let to_copy = remaining.len().min(buf.len());
            buf[..to_copy].copy_from_slice(&remaining[..to_copy]);
            self.read_pos += to_copy;
            if self.read_pos >= self.read_buf.len() {
                self.read_buf.clear();
                self.read_pos = 0;
            }
            return Ok(to_copy);
        }

        loop {
            let Some(resp) = self.response.as_mut() else {
                return Ok(0);
            };
            let chunk_opt = self
                .rt
                .block_on(tokio::time::timeout(NATIVE_GIT_HTTP_TIMEOUT, resp.chunk()))
                .map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "Git HTTPS response stream timed out",
                    )
                })?
                .map_err(|e| {
                    std::io::Error::other(format!("Git HTTPS stream read failed: {}", e.without_url()))
                })?;

            let Some(chunk) = chunk_opt else {
                return Ok(0);
            };
            if chunk.is_empty() {
                continue;
            }
            self.bytes_received = self.bytes_received.saturating_add(chunk.len());
            if self.bytes_received > NATIVE_GIT_MAX_BYTES {
                return Err(std::io::Error::other(format!(
                    "Repository transfer exceeded safety limit ({} MiB)",
                    NATIVE_GIT_MAX_BYTES / (1024 * 1024)
                )));
            }
            let to_copy = chunk.len().min(buf.len());
            buf[..to_copy].copy_from_slice(&chunk[..to_copy]);
            if to_copy < chunk.len() {
                self.read_buf.clear();
                self.read_buf.extend_from_slice(&chunk[to_copy..]);
                self.read_pos = 0;
            }
            return Ok(to_copy);
        }
    }
}

#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
impl git2::transport::SmartSubtransport for PinnedHttpsSubtransport {
    fn action(
        &self,
        url: &str,
        action: git2::transport::Service,
    ) -> Result<Box<dyn git2::transport::SmartSubtransportStream>, git2::Error> {
        let to_git_err = |msg: String| {
            git2::Error::new(git2::ErrorCode::GenericError, git2::ErrorClass::Net, msg)
        };
        let endpoint_url = git_smart_endpoint_url(url, action).map_err(to_git_err)?;
        let rt = tokio::runtime::Handle::try_current().map_err(|e| {
            to_git_err(format!(
                "Native Git pinned HTTPS transport requires an active Tokio runtime: {e}"
            ))
        })?;

        let origin_key = url::Url::parse(url)
            .ok()
            .map(|u| {
                format!(
                    "{}://{}:{}",
                    u.scheme(),
                    u.host_str().unwrap_or(""),
                    u.port_or_known_default().unwrap_or(443)
                )
            })
            .unwrap_or_default();

        let existing_client = self
            .cached_client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|(k, c)| (*k == origin_key && !origin_key.is_empty()).then(|| c.clone()));

        let client = match existing_client {
            Some(c) => c,
            None => {
                let c = rt
                    .block_on(build_pinned_git_http_client(url))
                    .map_err(to_git_err)?;
                if !origin_key.is_empty() {
                    *self.cached_client.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((origin_key, c.clone()));
                }
                c
            }
        };

        Ok(Box::new(PinnedHttpsStream {
            rt,
            client,
            endpoint_url,
            service: action,
            request_body: Vec::new(),
            response: None,
            read_buf: Vec::new(),
            read_pos: 0,
            bytes_received: 0,
        }))
    }

    fn close(&self) -> Result<(), git2::Error> {
        *self.cached_client.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }
}

/// Register our DNS-pinned `https://` smart transport and fail-closed `http://`
/// blocker with `libgit2` once per process so `git2` never performs an
/// unvalidated second DNS lookup (closing the DNS-rebinding TOCTOU).
#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
fn ensure_pinned_git_transports_registered() -> Result<(), String> {
    static REGISTER_RESULT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    REGISTER_RESULT
        .get_or_init(|| {
            // SAFETY: Executed at most once inside `OnceLock::get_or_init` before
            // any native `git2` clone/fetch creates a network transport.
            unsafe {
                git2::transport::register("https", |remote| {
                    git2::transport::Transport::smart(remote, true, PinnedHttpsSubtransport::new())
                })
                .map_err(|e| format!("Failed to register pinned HTTPS Git transport: {e}"))?;
                git2::transport::register("http", |_remote| {
                    Err(git2::Error::new(
                        git2::ErrorCode::GenericError,
                        git2::ErrorClass::Net,
                        "Plaintext HTTP Git transport is disabled; HTTPS is required",
                    ))
                })
                .map_err(|e| format!("Failed to register HTTP Git transport guard: {e}"))?;
            }
            Ok(())
        })
        .clone()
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
/// `fetch_ref`: registers our DNS-pinned `https://` smart transport (which
/// validates every resolved IP via `nostrblue_protocol::validation::is_public_ip`
/// and pins it into `reqwest` with `Policy::none()`, closing DNS-rebinding
/// TOCTOU while also honoring SOCKS5h/Tor and HTTP proxies), disables HTTP
/// redirects, and caps downloaded bytes & object counts.
#[cfg(all(
    not(feature = "web"),
    any(feature = "desktop", feature = "mobile_platform")
))]
fn build_native_fetch_options(
    clone_url: &str,
    active_proxy: Option<&str>,
    depth: i32,
) -> Result<(git2::FetchOptions<'static>, std::sync::Arc<std::sync::atomic::AtomicBool>), String> {
    ensure_pinned_git_transports_registered()?;
    if !nostrblue_protocol::validation::is_public_media_url(clone_url) {
        return Err(format!(
            "Refusing to connect to non-public or non-HTTPS Git URL: {}",
            redact_url_for_log(clone_url)
        ));
    }
    if let Some(spec) = active_proxy.map(str::trim).filter(|s| !s.is_empty()) {
        let is_onion_only = spec.starts_with("onion://");
        let is_onion_target = url::Url::parse(clone_url)
            .ok()
            .and_then(|u| u.host_str().map(crate::platform::http::is_onion_host))
            .unwrap_or(false);
        if (!is_onion_only && !crate::platform::http::is_full_proxy_active())
            || (is_onion_target && !crate::platform::http::is_proxy_active())
        {
            return Err(
                "Proxy is configured but not active in HTTP transport — failing closed to prevent clearnet Git leaks."
                    .to_string(),
            );
        }
    }
    let mut fetch_opts = git2::FetchOptions::new();
    fetch_opts.depth(depth);
    // Block HTTP 301/302 redirect SSRF to private/loopback hosts.
    fetch_opts.follow_redirects(git2::RemoteRedirect::None);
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

    #[test]
    fn canonical_is_public_ip_blocks_transition_benchmark_and_reserved_ranges() {
        use nostrblue_protocol::validation::is_public_ip;
        use std::net::IpAddr;

        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "192.0.0.1",
            "198.18.0.1",
            "198.19.255.255",
            "240.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:0:127.0.0.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b:1::10.0.0.1",
            "2001::1",
            "2002:7f00:1::1",
            "100::1",
            "2001:db8::1",
            "fe80::1",
            "fec0::1",
            "fc00::1",
        ] {
            let ip: IpAddr = blocked.parse().expect("valid test IP");
            assert!(
                !is_public_ip(ip),
                "non-public / transition IP {blocked} must be rejected"
            );
        }

        for allowed in ["93.184.216.34", "1.1.1.1", "2606:4700::6810:84e5"] {
            let ip: IpAddr = allowed.parse().expect("valid public IP");
            assert!(is_public_ip(ip), "public IP {allowed} must be allowed");
        }
    }

    #[test]
    fn git_smart_endpoint_url_handles_trailing_slash_and_blocks_receive_pack() {
        assert_eq!(
            git_smart_endpoint_url(
                "https://github.com/org/repo.git/",
                git2::transport::Service::UploadPackLs
            )
            .unwrap(),
            "https://github.com/org/repo.git/info/refs?service=git-upload-pack"
        );
        assert_eq!(
            git_smart_endpoint_url(
                "https://github.com/org/repo",
                git2::transport::Service::UploadPack
            )
            .unwrap(),
            "https://github.com/org/repo/git-upload-pack"
        );
        assert!(git_smart_endpoint_url(
            "https://github.com/org/repo",
            git2::transport::Service::ReceivePack
        )
        .is_err());
    }
}
