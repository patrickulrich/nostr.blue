//! Git Service - High-level API for git operations
//!
//! Provides a unified interface for git operations using isomorphic-git Web Worker.
//! Handles repository cloning and file browsing.
//!
//! This service wraps GitWorkerManager and provides Repository-aware methods
//! that handle clone URL selection.
use crate::platform::http::http_client;
use crate::services::git_types::{CommitEntry, FileEntry};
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
            if url.contains('@') && url.contains(':') && !url.contains("://")
                && let Some(at_pos) = url.find('@') {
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
/// Git Service for repository operations
///
/// Provides high-level methods for browsing files and reading content.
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
            format!("nostr-blue/repos/{}", id)
        }
    }

    #[cfg(not(feature = "web"))]
    fn native_path(dir: &str) -> String {
        crate::platform::storage::data_dir()
            .join(dir)
            .to_string_lossy()
            .to_string()
    }
    /// Select the best clone URL for a repository
    ///
    /// Prefers GRASP/ngit HTTPS URLs (CORS enabled), then the first public
    /// `https://` URL (avoiding SSH/git:// URLs that browser/native HTTPS
    /// clone cannot use), falling back to the first URL only if none match.
    fn select_clone_url(repo: &Repository) -> Option<String> {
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
        #[cfg(not(feature = "web"))]
        {
            use std::collections::HashMap;
            use std::sync::{Arc, Mutex, OnceLock};
            static CLONE_LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
                OnceLock::new();
            let repo_lock = {
                let mut map = CLONE_LOCKS
                    .get_or_init(|| Mutex::new(HashMap::new()))
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                map.entry(dir.clone())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                    .clone()
            };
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
                let mut fetch_opts = git2::FetchOptions::new();
                fetch_opts.depth(1);
                // Block HTTP 301/302 redirect SSRF to private/loopback hosts.
                fetch_opts.follow_redirects(git2::RemoteRedirect::None);
                if let Some(ref spec) = active_proxy {
                    let trimmed = spec.trim();
                    let is_onion_target = url::Url::parse(&clone_url)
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
                        // Vendored libgit2 only supports HTTP/HTTPS CONNECT proxies,
                        // NOT socks5:// / socks5h://. Fail closed rather than
                        // letting libgit2 fail cryptically or bypass the proxy.
                        let lower = p_url.to_ascii_lowercase();
                        if !lower.starts_with("http://") && !lower.starts_with("https://") {
                            return Err(
                                "Native Git cloning requires an HTTP CONNECT proxy (e.g. Tor HTTPTunnelPort http://127.0.0.1:8118); libgit2 does not support SOCKS5 proxies and refuses to connect directly."
                                    .to_string(),
                            );
                        }
                        let mut proxy_opts = git2::ProxyOptions::new();
                        proxy_opts.url(&p_url);
                        fetch_opts.proxy_options(proxy_opts);
                    }
                }
                const MAX_CLONE_BYTES: usize = 100 * 1024 * 1024;
                const MAX_CLONE_OBJECTS: usize = 50_000;
                let limit_exceeded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let limit_flag = limit_exceeded.clone();
                let mut callbacks = git2::RemoteCallbacks::new();
                callbacks.transfer_progress(move |stats| {
                    if stats.received_bytes() > MAX_CLONE_BYTES
                        || stats.received_objects() > MAX_CLONE_OBJECTS
                        || stats.total_objects() > MAX_CLONE_OBJECTS
                    {
                        limit_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        return false;
                    }
                    true
                });
                fetch_opts.remote_callbacks(callbacks);
                std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
                let mut builder = git2::build::RepoBuilder::new();
                // Bare clone: never checks out untrusted working-tree files/symlinks;
                // `git_native` reads exclusively from git commit/tree/blob objects.
                builder.bare(true);
                builder.fetch_options(fetch_opts);
                match builder.clone(&clone_url, path) {
                    Ok(_) => Ok(()),
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(path);
                        if limit_exceeded.load(std::sync::atomic::Ordering::SeqCst) {
                            Err(format!(
                                "Repository clone aborted: exceeds safety limit ({} MiB / {} objects)",
                                MAX_CLONE_BYTES / (1024 * 1024),
                                MAX_CLONE_OBJECTS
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
        log::info!("Clone complete for repo dir: {}", dir);
        Ok(dir)
    }
    /// List files in a directory
    ///
    /// Returns file/directory entries at the specified path.
    /// Entries are sorted: directories first, then alphabetically.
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
            GitWorkerManager::list_files(&dir, path, &git_ref_str).await
        }
        #[cfg(not(feature = "web"))]
        {
            let path = path.to_string();
            let dir_clone = Self::native_path(&dir);
            tokio::task::spawn_blocking(move || {
                crate::services::git_native::list_files(&dir_clone, &path, &git_ref_str)
            })
            .await
            .map_err(|e| e.to_string())?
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
            GitWorkerManager::read_file_bytes(&dir, filepath, &git_ref_str).await
        }
        #[cfg(not(feature = "web"))]
        {
            let filepath = filepath.to_string();
            let dir_clone = Self::native_path(&dir);
            tokio::task::spawn_blocking(move || {
                crate::services::git_native::read_file_bytes(&dir_clone, &filepath, &git_ref_str)
            })
            .await
            .map_err(|e| e.to_string())?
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
            GitWorkerManager::read_file(&dir, filepath, &git_ref_str).await
        }
        #[cfg(not(feature = "web"))]
        {
            let filepath = filepath.to_string();
            let dir_clone = Self::native_path(&dir);
            tokio::task::spawn_blocking(move || {
                crate::services::git_native::read_file(&dir_clone, &filepath, &git_ref_str)
            })
            .await
            .map_err(|e| e.to_string())?
        }
    }
    /// Get branch list
    pub async fn get_branches(&self, repo: &Repository) -> Result<Vec<String>, String> {
        let dir = self.ensure_cloned(repo).await?;
        #[cfg(feature = "web")]
        {
            GitWorkerManager::get_branches(&dir).await
        }
        #[cfg(not(feature = "web"))]
        {
            let dir_clone = Self::native_path(&dir);
            tokio::task::spawn_blocking(move || {
                crate::services::git_native::get_branches(&dir_clone)
            })
            .await
            .map_err(|e| e.to_string())?
        }
    }
    /// Get commit log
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
            GitWorkerManager::get_log(&dir, &git_ref_str, count).await
        }
        #[cfg(not(feature = "web"))]
        {
            let dir_clone = Self::native_path(&dir);
            tokio::task::spawn_blocking(move || {
                crate::services::git_native::get_log(&dir_clone, &git_ref_str, count)
            })
            .await
            .map_err(|e| e.to_string())?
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
            GitWorkerManager::list_all_paths(&dir, &git_ref_str).await
        }
        #[cfg(not(feature = "web"))]
        {
            let dir_clone = Self::native_path(&dir);
            tokio::task::spawn_blocking(move || {
                crate::services::git_native::list_all_paths(&dir_clone, &git_ref_str)
            })
            .await
            .map_err(|e| e.to_string())?
        }
    }
    /// Compare two refs and generate a unified diff
    pub async fn compare_refs(
        &self,
        repo: &Repository,
        base: &str,
        head: &str,
    ) -> Result<String, String> {
        let dir = self.ensure_cloned(repo).await?;
        #[cfg(feature = "web")]
        {
            match GitWorkerManager::diff_refs(&dir, base, head).await {
                Ok(diff) => Ok(diff),
                Err(e) => {
                    log::warn!("Local diff failed, falling back to GitHub API: {e}");
                    compare_refs_github(repo, base, head).await
                }
            }
        }
        #[cfg(not(feature = "web"))]
        {
            let dir_clone = Self::native_path(&dir);
            let base_owned = base.to_string();
            let head_owned = head.to_string();
            match tokio::task::spawn_blocking(move || {
                crate::services::git_native::diff_refs(&dir_clone, &base_owned, &head_owned)
            })
            .await
            .map_err(|e| e.to_string())?
            {
                Ok(diff) => Ok(diff),
                Err(e) => {
                    log::warn!("Native diff failed, falling back to GitHub API: {e}");
                    compare_refs_github(repo, base, head).await
                }
            }
        }
    }
}
/// Global git service instance
static GIT_SERVICE: std::sync::OnceLock<GitService> = std::sync::OnceLock::new();
/// Get the global git service instance
pub fn git_service() -> &'static GitService {
    GIT_SERVICE.get_or_init(GitService::new)
}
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
    let resp = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .header("Accept", "application/vnd.github.v3.diff")
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API returned status {}", resp.status()));
    }
    resp.text()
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
