//! File Fetcher Service
//!
//! Multi-source file fetching with fallback chain:
//! GitHub API → GitLab API → Codeberg API → Generic HTTP
use crate::platform::http::http_client;
use crate::utils::nip34::Repository;
use serde::Deserialize;
/// A file or directory entry in the repository tree
#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub name: String,
    pub path: String,
    pub entry_type: EntryType,
    pub size: Option<u64>,
}
/// Type of tree entry
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryType {
    File,
    Directory,
    Symlink,
    Submodule,
}
/// GitHub API tree response
#[derive(Debug, Deserialize)]
struct GitHubTreeResponse {
    tree: Vec<GitHubTreeEntry>,
}
#[derive(Debug, Deserialize)]
struct GitHubTreeEntry {
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
    size: Option<u64>,
}
/// GitHub API content response
#[derive(Debug, Deserialize)]
struct GitHubContentResponse {
    content: Option<String>,
    encoding: Option<String>,
}
fn is_safe_repo_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains('/')
        && !seg.contains('\\')
        && !seg.contains('?')
        && !seg.contains('#')
        && !seg.contains('@')
}

fn parse_host_owner_repo(url: &str, allowed_hosts: &[&str]) -> Option<(String, String)> {
    let trimmed = url.trim();
    // Normalize SSH `git@host:owner/repo.git` form ONLY for exact allowed hosts.
    let normalized = if !trimmed.contains("://") {
        let mut matched = None;
        for host in allowed_hosts {
            let prefix = format!("git@{host}:");
            if let Some(rest) = trimmed.strip_prefix(&prefix) {
                matched = Some(format!("https://{host}/{}", rest.trim_start_matches('/')));
                break;
            }
        }
        matched?
    } else {
        trimmed.to_string()
    };
    let parsed = url::Url::parse(&normalized).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !allowed_hosts.iter().any(|&h| host == h) {
        return None;
    }
    let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segments.len() < 2 {
        return None;
    }
    let owner = segments[0];
    let repo = segments[1].strip_suffix(".git").unwrap_or(segments[1]);
    if !is_safe_repo_segment(owner) || !is_safe_repo_segment(repo) {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

fn encode_repo_path(path: &str) -> String {
    path.trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|seg| urlencoding::encode(seg).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Extract owner and repo from GitHub URL (strict host & segment validation)
fn parse_github_url(url: &str) -> Option<(String, String)> {
    parse_host_owner_repo(url, &["github.com", "www.github.com"])
}
/// Extract owner and repo from GitLab URL (strict host & segment validation)
fn parse_gitlab_url(url: &str) -> Option<(String, String)> {
    parse_host_owner_repo(url, &["gitlab.com", "www.gitlab.com"])
}
/// Extract owner and repo from Codeberg URL (strict host & segment validation)
fn parse_codeberg_url(url: &str) -> Option<(String, String)> {
    parse_host_owner_repo(url, &["codeberg.org"])
}
/// Fetch file content from a repository
pub async fn fetch_file(
    repo: &Repository,
    path: &str,
    git_ref: Option<&str>,
) -> Result<String, String> {
    let refs_to_try: Vec<&str> = match git_ref {
        Some(r) => vec![r],
        None => vec!["main", "master"],
    };
    for ref_name in refs_to_try {
        for url in &repo.clone {
            if let Some((owner, repo_name)) = parse_github_url(url) {
                match fetch_github_file(&owner, &repo_name, path, ref_name).await {
                    Ok(content) => return Ok(content),
                    Err(_) => continue,
                }
            } else if let Some((owner, repo_name)) = parse_gitlab_url(url) {
                match fetch_gitlab_file(&owner, &repo_name, path, ref_name).await {
                    Ok(content) => return Ok(content),
                    Err(_) => continue,
                }
            } else if let Some((owner, repo_name)) = parse_codeberg_url(url) {
                match fetch_codeberg_file(&owner, &repo_name, path, ref_name).await {
                    Ok(content) => return Ok(content),
                    Err(_) => continue,
                }
            }
        }
    }
    Err("Failed to fetch file from any source".to_string())
}

/// Fetch file content as raw bytes from a repository (binary-safe)
pub async fn fetch_file_bytes(
    repo: &Repository,
    path: &str,
    git_ref: Option<&str>,
) -> Result<Vec<u8>, String> {
    let refs_to_try: Vec<&str> = match git_ref {
        Some(r) => vec![r],
        None => vec!["main", "master"],
    };
    for ref_name in refs_to_try {
        for url in &repo.clone {
            if let Some((owner, repo_name)) = parse_github_url(url) {
                match fetch_github_file_bytes(&owner, &repo_name, path, ref_name).await {
                    Ok(content) => return Ok(content),
                    Err(_) => continue,
                }
            } else if let Some((owner, repo_name)) = parse_gitlab_url(url) {
                match fetch_gitlab_file_bytes(&owner, &repo_name, path, ref_name).await {
                    Ok(content) => return Ok(content),
                    Err(_) => continue,
                }
            } else if let Some((owner, repo_name)) = parse_codeberg_url(url) {
                match fetch_codeberg_file_bytes(&owner, &repo_name, path, ref_name).await {
                    Ok(content) => return Ok(content),
                    Err(_) => continue,
                }
            }
        }
    }
    Err("Failed to fetch file bytes from any source".to_string())
}

/// Fetch directory listing from a repository
pub async fn fetch_directory(
    repo: &Repository,
    path: &str,
    git_ref: Option<&str>,
) -> Result<Vec<TreeEntry>, String> {
    let refs_to_try: Vec<&str> = match git_ref {
        Some(r) => vec![r],
        None => vec!["main", "master"],
    };
    for ref_name in refs_to_try {
        for url in &repo.clone {
            if let Some((owner, repo_name)) = parse_github_url(url) {
                match fetch_github_tree(&owner, &repo_name, path, ref_name).await {
                    Ok(entries) => return Ok(entries),
                    Err(_) => continue,
                }
            } else if let Some((owner, repo_name)) = parse_gitlab_url(url) {
                match fetch_gitlab_tree(&owner, &repo_name, path, ref_name).await {
                    Ok(entries) => return Ok(entries),
                    Err(_) => continue,
                }
            } else if let Some((owner, repo_name)) = parse_codeberg_url(url) {
                match fetch_codeberg_tree(&owner, &repo_name, path, ref_name).await {
                    Ok(entries) => return Ok(entries),
                    Err(_) => continue,
                }
            }
        }
    }
    Err("Failed to fetch directory from any source".to_string())
}
async fn fetch_github_file(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<String, String> {
    let encoded_path = path
        .split('/')
        .map(|seg| urlencoding::encode(seg).into_owned())
        .collect::<Vec<_>>()
        .join("/");
    let url = format!(
        "https://api.github.com/repos/{}/{}/contents/{}?ref={}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        encoded_path,
        urlencoding::encode(git_ref),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "nostr-blue")
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("GitHub API error: {}", response.status()));
    }
    let content: GitHubContentResponse = response
        .json()
        .await
        .map_err(|e| format!("Parse error: {}", e))?;
    if let (Some(content), Some(encoding)) = (content.content, content.encoding)
        && encoding == "base64" {
            let cleaned = content.replace('\n', "");
            let decoded =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &cleaned)
                    .map_err(|e| format!("Base64 decode error: {}", e))?;
            return String::from_utf8(decoded).map_err(|e| format!("UTF-8 decode error: {}", e));
        }
    Err("No content in response".to_string())
}
async fn fetch_github_tree(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<Vec<TreeEntry>, String> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/git/trees/{}?recursive=1",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        urlencoding::encode(git_ref),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "nostr-blue")
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("GitHub API error: {}", response.status()));
    }
    let tree: GitHubTreeResponse = response
        .json()
        .await
        .map_err(|e| format!("Parse error: {}", e))?;
    let prefix = path.trim_matches('/');
    let entries = tree
        .tree
        .into_iter()
        .filter_map(|e| {
            let name = if prefix.is_empty() {
                if e.path.contains('/') {
                    return None;
                }
                e.path.clone()
            } else {
                let rest = e.path.strip_prefix(prefix)?.strip_prefix('/')?;
                if rest.is_empty() || rest.contains('/') {
                    return None;
                }
                rest.to_string()
            };
            Some(TreeEntry {
                name,
                path: e.path,
                entry_type: match e.entry_type.as_str() {
                    "tree" => EntryType::Directory,
                    "commit" => EntryType::Submodule,
                    _ => EntryType::File,
                },
                size: e.size,
            })
        })
        .collect();
    Ok(entries)
}
async fn fetch_gitlab_file(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<String, String> {
    let project_id = format!("{}/{}", owner, repo);
    let encoded_path = urlencoding::encode(path);
    let url = format!(
        "https://gitlab.com/api/v4/projects/{}/repository/files/{}/raw?ref={}",
        urlencoding::encode(&project_id),
        encoded_path,
        urlencoding::encode(git_ref),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("GitLab API error: {}", response.status()));
    }
    response
        .text()
        .await
        .map_err(|e| format!("Read error: {}", e))
}
async fn fetch_gitlab_tree(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<Vec<TreeEntry>, String> {
    let project_id = format!("{}/{}", owner, repo);
    let url = format!(
        "https://gitlab.com/api/v4/projects/{}/repository/tree?ref={}&path={}",
        urlencoding::encode(&project_id),
        urlencoding::encode(git_ref),
        urlencoding::encode(path),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("GitLab API error: {}", response.status()));
    }
    #[derive(Deserialize)]
    struct GitLabEntry {
        name: String,
        path: String,
        #[serde(rename = "type")]
        entry_type: String,
    }
    let entries: Vec<GitLabEntry> = response
        .json()
        .await
        .map_err(|e| format!("Parse error: {}", e))?;
    Ok(entries
        .into_iter()
        .map(|e| TreeEntry {
            name: e.name,
            path: e.path,
            entry_type: match e.entry_type.as_str() {
                "tree" => EntryType::Directory,
                _ => EntryType::File,
            },
            size: None,
        })
        .collect())
}
async fn fetch_codeberg_file(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<String, String> {
    let url = format!(
        "https://codeberg.org/api/v1/repos/{}/{}/raw/{}?ref={}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        encode_repo_path(path),
        urlencoding::encode(git_ref),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("Codeberg API error: {}", response.status()));
    }
    response
        .text()
        .await
        .map_err(|e| format!("Read error: {}", e))
}
async fn fetch_github_file_bytes(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<Vec<u8>, String> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/contents/{}?ref={}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        encode_repo_path(path),
        urlencoding::encode(git_ref),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "nostr-blue")
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("GitHub API error: {}", response.status()));
    }
    let content: GitHubContentResponse = response
        .json()
        .await
        .map_err(|e| format!("Parse error: {}", e))?;
    if let (Some(content), Some(encoding)) = (content.content, content.encoding)
        && encoding == "base64" {
            let cleaned = content.replace('\n', "");
            return base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &cleaned)
                .map_err(|e| format!("Base64 decode error: {}", e));
        }
    Err("No content in response".to_string())
}
async fn fetch_gitlab_file_bytes(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<Vec<u8>, String> {
    let project_id = format!("{}/{}", owner, repo);
    let encoded_path = urlencoding::encode(path);
    let url = format!(
        "https://gitlab.com/api/v4/projects/{}/repository/files/{}/raw?ref={}",
        urlencoding::encode(&project_id),
        encoded_path,
        urlencoding::encode(git_ref),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("GitLab API error: {}", response.status()));
    }
    response
        .bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| format!("Read error: {}", e))
}
async fn fetch_codeberg_file_bytes(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<Vec<u8>, String> {
    let url = format!(
        "https://codeberg.org/api/v1/repos/{}/{}/raw/{}?ref={}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        encode_repo_path(path),
        urlencoding::encode(git_ref),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("Codeberg API error: {}", response.status()));
    }
    response
        .bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| format!("Read error: {}", e))
}
async fn fetch_codeberg_tree(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<Vec<TreeEntry>, String> {
    let url = format!(
        "https://codeberg.org/api/v1/repos/{}/{}/contents/{}?ref={}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        encode_repo_path(path),
        urlencoding::encode(git_ref),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("Codeberg API error: {}", response.status()));
    }
    #[derive(Deserialize)]
    struct CodebergEntry {
        name: String,
        path: String,
        #[serde(rename = "type")]
        entry_type: String,
        size: Option<u64>,
    }
    let entries: Vec<CodebergEntry> = response
        .json()
        .await
        .map_err(|e| format!("Parse error: {}", e))?;
    Ok(entries
        .into_iter()
        .map(|e| TreeEntry {
            name: e.name,
            path: e.path,
            entry_type: match e.entry_type.as_str() {
                "dir" => EntryType::Directory,
                "submodule" => EntryType::Submodule,
                _ => EntryType::File,
            },
            size: e.size,
        })
        .collect())
}
/// Fetch all file paths in the repository (recursive).
///
/// Returns a flat list of all file paths (blobs only, no directories).
/// Currently supports GitHub repositories; returns an error for other sources.
pub async fn fetch_all_file_paths(
    repo: &Repository,
    git_ref: Option<&str>,
) -> Result<Vec<String>, String> {
    let refs_to_try: Vec<&str> = match git_ref {
        Some(r) => vec![r],
        None => vec!["main", "master"],
    };
    for ref_name in refs_to_try {
        for url in &repo.clone {
            if let Some((owner, repo_name)) = parse_github_url(url) {
                match fetch_github_all_paths(&owner, &repo_name, ref_name).await {
                    Ok(paths) => return Ok(paths),
                    Err(_) => continue,
                }
            }
        }
    }
    Err("Recursive file listing is only supported for GitHub repositories".to_string())
}

/// Fetch all blob paths from GitHub's recursive tree API
async fn fetch_github_all_paths(
    owner: &str,
    repo: &str,
    git_ref: &str,
) -> Result<Vec<String>, String> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/git/trees/{}?recursive=1",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        urlencoding::encode(git_ref),
    );
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "nostr-blue")
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("GitHub API error: {}", response.status()));
    }
    let tree: GitHubTreeResponse = response
        .json()
        .await
        .map_err(|e| format!("Parse error: {}", e))?;
    Ok(tree
        .tree
        .into_iter()
        .filter(|e| e.entry_type == "blob")
        .map(|e| e.path)
        .collect())
}

/// Fetch README content for a repository (tries common names)
///
/// Tries REST APIs (GitHub/GitLab/Codeberg) first, then falls back to
/// isomorphic-git for GRASP/ngit and other sources.
pub async fn fetch_readme(repo: &Repository, git_ref: Option<&str>) -> Result<String, String> {
    let readme_names = ["README.md", "README", "readme.md", "Readme.md"];
    // Try REST APIs first
    for name in readme_names {
        if let Ok(content) = fetch_file(repo, name, git_ref).await {
            return Ok(content);
        }
    }
    // Fall back to isomorphic-git (works for all sources including GRASP)
    use super::git_service;
    if git_service::GitService::is_initialized() || git_service::GitService::init().await.is_ok() {
        for name in readme_names {
            if let Ok(content) = git_service::git_service()
                .read_file(
                    repo,
                    name,
                    git_ref.map(|r| if r == "main" { "HEAD" } else { r }),
                )
                .await
            {
                return Ok(content);
            }
        }
    }
    Err("No README found".to_string())
}
