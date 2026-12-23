//! File Fetcher Service
//!
//! Multi-source REST file/tree/branch/commit fetching with fast-path fallback:
//! GitHub API → GitLab API (with subgroup support) → Codeberg API → GitService clone.
use crate::platform::http::http_client;
use crate::services::git_types::CommitEntry;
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

fn normalize_forge_url(url: &str, allowed_hosts: &[&str]) -> Option<url::Url> {
    let trimmed = url.trim();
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
    Some(parsed)
}

fn parse_host_owner_repo(url: &str, allowed_hosts: &[&str]) -> Option<(String, String)> {
    let parsed = normalize_forge_url(url, allowed_hosts)?;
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

/// Extract `(owner, repo)` from a GitHub URL.
pub(crate) fn parse_github_url(url: &str) -> Option<(String, String)> {
    parse_host_owner_repo(url, &["github.com", "www.github.com"])
}

/// Extract full project path (supporting arbitrary nested subgroups like
/// `group/subgroup/project`) from a GitLab URL.
pub(crate) fn parse_gitlab_project_path(url: &str) -> Option<String> {
    let parsed = normalize_forge_url(url, &["gitlab.com", "www.gitlab.com"])?;
    let mut segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    // Strip GitLab web route suffixes (`/-/tree/...`, `/-/blob/...`, etc.)
    if let Some(dash_pos) = segments.iter().position(|&s| s == "-") {
        segments.truncate(dash_pos);
    }
    if segments.len() < 2 {
        return None;
    }
    let last_idx = segments.len() - 1;
    let last_clean = segments[last_idx]
        .strip_suffix(".git")
        .unwrap_or(segments[last_idx]);
    segments[last_idx] = last_clean;
    if !segments.iter().all(|s| is_safe_repo_segment(s)) {
        return None;
    }
    Some(segments.join("/"))
}

/// Extract `(owner, repo)` from a Codeberg URL.
pub(crate) fn parse_codeberg_url(url: &str) -> Option<(String, String)> {
    parse_host_owner_repo(url, &["codeberg.org"])
}

fn candidate_refs(git_ref: Option<&str>) -> Vec<&str> {
    match git_ref.map(str::trim).filter(|r| !r.is_empty() && *r != "HEAD") {
        Some(r) => vec![r],
        None => vec!["main", "master"],
    }
}

fn all_repo_urls(repo: &Repository) -> impl Iterator<Item = &String> {
    repo.clone.iter().chain(repo.web.iter())
}

/// Fetch file content from a repository via forge REST APIs.
pub async fn fetch_file(
    repo: &Repository,
    path: &str,
    git_ref: Option<&str>,
) -> Result<String, String> {
    let clean = path.trim_start_matches('/');
    for ref_name in candidate_refs(git_ref) {
        for url in all_repo_urls(repo) {
            if let Some((owner, repo_name)) = parse_github_url(url) {
                if let Ok(content) = fetch_github_file(&owner, &repo_name, clean, ref_name).await {
                    return Ok(content);
                }
            } else if let Some(project_path) = parse_gitlab_project_path(url) {
                if let Ok(content) = fetch_gitlab_file(&project_path, clean, ref_name).await {
                    return Ok(content);
                }
            } else if let Some((owner, repo_name)) = parse_codeberg_url(url)
                && let Ok(content) = fetch_codeberg_file(&owner, &repo_name, clean, ref_name).await
            {
                return Ok(content);
            }
        }
    }
    Err("Failed to fetch file from any source".to_string())
}

/// Fetch file content as raw bytes from a repository (binary-safe).
pub async fn fetch_file_bytes(
    repo: &Repository,
    path: &str,
    git_ref: Option<&str>,
) -> Result<Vec<u8>, String> {
    let clean = path.trim_start_matches('/');
    for ref_name in candidate_refs(git_ref) {
        for url in all_repo_urls(repo) {
            if let Some((owner, repo_name)) = parse_github_url(url) {
                if let Ok(content) =
                    fetch_github_file_bytes(&owner, &repo_name, clean, ref_name).await
                {
                    return Ok(content);
                }
            } else if let Some(project_path) = parse_gitlab_project_path(url) {
                if let Ok(content) = fetch_gitlab_file_bytes(&project_path, clean, ref_name).await {
                    return Ok(content);
                }
            } else if let Some((owner, repo_name)) = parse_codeberg_url(url)
                && let Ok(content) =
                    fetch_codeberg_file_bytes(&owner, &repo_name, clean, ref_name).await
            {
                return Ok(content);
            }
        }
    }
    Err("Failed to fetch file bytes from any source".to_string())
}

/// Fetch directory listing from a repository via forge REST APIs.
pub async fn fetch_directory(
    repo: &Repository,
    path: &str,
    git_ref: Option<&str>,
) -> Result<Vec<TreeEntry>, String> {
    let clean = path.trim_matches('/');
    for ref_name in candidate_refs(git_ref) {
        for url in all_repo_urls(repo) {
            if let Some((owner, repo_name)) = parse_github_url(url) {
                if let Ok(entries) = fetch_github_tree(&owner, &repo_name, clean, ref_name).await {
                    return Ok(entries);
                }
            } else if let Some(project_path) = parse_gitlab_project_path(url) {
                if let Ok(entries) = fetch_gitlab_tree(&project_path, clean, ref_name).await {
                    return Ok(entries);
                }
            } else if let Some((owner, repo_name)) = parse_codeberg_url(url)
                && let Ok(entries) = fetch_codeberg_tree(&owner, &repo_name, clean, ref_name).await
            {
                return Ok(entries);
            }
        }
    }
    Err("Failed to fetch directory from any source".to_string())
}

/// Fetch branches via forge REST APIs (instant, zero-clone fast path).
pub async fn fetch_branches_rest(repo: &Repository) -> Result<Vec<String>, String> {
    for url in all_repo_urls(repo) {
        if let Some((owner, repo_name)) = parse_github_url(url) {
            let api = format!(
                "https://api.github.com/repos/{}/{}/branches?per_page=100",
                urlencoding::encode(&owner),
                urlencoding::encode(&repo_name),
            );
            if let Ok(client) = http_client()
                && let Ok(resp) = client
                    .get(&api)
                    .header("Accept", "application/vnd.github.v3+json")
                    .header("User-Agent", "nostr-blue")
                    .send()
                    .await
                && resp.status().is_success()
            {
                #[derive(Deserialize)]
                struct BranchName {
                    name: String,
                }
                if let Ok(list) = resp.json::<Vec<BranchName>>().await {
                    return Ok(list.into_iter().map(|b| b.name).collect());
                }
            }
        } else if let Some(project_path) = parse_gitlab_project_path(url) {
            let api = format!(
                "https://gitlab.com/api/v4/projects/{}/repository/branches?per_page=100",
                urlencoding::encode(&project_path),
            );
            if let Ok(client) = http_client()
                && let Ok(resp) = client.get(&api).send().await
                && resp.status().is_success()
            {
                #[derive(Deserialize)]
                struct BranchName {
                    name: String,
                }
                if let Ok(list) = resp.json::<Vec<BranchName>>().await {
                    return Ok(list.into_iter().map(|b| b.name).collect());
                }
            }
        } else if let Some((owner, repo_name)) = parse_codeberg_url(url) {
            let api = format!(
                "https://codeberg.org/api/v1/repos/{}/{}/branches?limit=100",
                urlencoding::encode(&owner),
                urlencoding::encode(&repo_name),
            );
            if let Ok(client) = http_client()
                && let Ok(resp) = client.get(&api).send().await
                && resp.status().is_success()
            {
                #[derive(Deserialize)]
                struct BranchName {
                    name: String,
                }
                if let Ok(list) = resp.json::<Vec<BranchName>>().await {
                    return Ok(list.into_iter().map(|b| b.name).collect());
                }
            }
        }
    }
    Err("Branches REST fast-path unavailable for this host".to_string())
}

/// Fetch tags via forge REST APIs (instant, zero-clone fast path).
pub async fn fetch_tags_rest(repo: &Repository) -> Result<Vec<String>, String> {
    for url in all_repo_urls(repo) {
        if let Some((owner, repo_name)) = parse_github_url(url) {
            let api = format!(
                "https://api.github.com/repos/{}/{}/tags?per_page=100",
                urlencoding::encode(&owner),
                urlencoding::encode(&repo_name),
            );
            if let Ok(client) = http_client()
                && let Ok(resp) = client
                    .get(&api)
                    .header("Accept", "application/vnd.github.v3+json")
                    .header("User-Agent", "nostr-blue")
                    .send()
                    .await
                && resp.status().is_success()
            {
                #[derive(Deserialize)]
                struct TagName {
                    name: String,
                }
                if let Ok(list) = resp.json::<Vec<TagName>>().await {
                    return Ok(list.into_iter().map(|t| t.name).collect());
                }
            }
        } else if let Some(project_path) = parse_gitlab_project_path(url) {
            let api = format!(
                "https://gitlab.com/api/v4/projects/{}/repository/tags?per_page=100",
                urlencoding::encode(&project_path),
            );
            if let Ok(client) = http_client()
                && let Ok(resp) = client.get(&api).send().await
                && resp.status().is_success()
            {
                #[derive(Deserialize)]
                struct TagName {
                    name: String,
                }
                if let Ok(list) = resp.json::<Vec<TagName>>().await {
                    return Ok(list.into_iter().map(|t| t.name).collect());
                }
            }
        } else if let Some((owner, repo_name)) = parse_codeberg_url(url) {
            let api = format!(
                "https://codeberg.org/api/v1/repos/{}/{}/tags?limit=100",
                urlencoding::encode(&owner),
                urlencoding::encode(&repo_name),
            );
            if let Ok(client) = http_client()
                && let Ok(resp) = client.get(&api).send().await
                && resp.status().is_success()
            {
                #[derive(Deserialize)]
                struct TagName {
                    name: String,
                }
                if let Ok(list) = resp.json::<Vec<TagName>>().await {
                    return Ok(list.into_iter().map(|t| t.name).collect());
                }
            }
        }
    }
    Err("Tags REST fast-path unavailable for this host".to_string())
}

/// Fetch recent commits via forge REST APIs (instant, zero-clone fast path).
pub async fn fetch_commits_rest(
    repo: &Repository,
    git_ref: Option<&str>,
    limit: u32,
) -> Result<Vec<CommitEntry>, String> {
    let ref_q = git_ref
        .map(str::trim)
        .filter(|r| !r.is_empty() && *r != "HEAD");
    for url in all_repo_urls(repo) {
        if let Some((owner, repo_name)) = parse_github_url(url) {
            let mut api = format!(
                "https://api.github.com/repos/{}/{}/commits?per_page={}",
                urlencoding::encode(&owner),
                urlencoding::encode(&repo_name),
                limit.clamp(1, 100),
            );
            if let Some(r) = ref_q {
                api.push_str(&format!("&sha={}", urlencoding::encode(r)));
            }
            if let Ok(client) = http_client()
                && let Ok(resp) = client
                    .get(&api)
                    .header("Accept", "application/vnd.github.v3+json")
                    .header("User-Agent", "nostr-blue")
                    .send()
                    .await
                && resp.status().is_success()
            {
                #[derive(Deserialize)]
                struct GhAuthor {
                    name: Option<String>,
                    email: Option<String>,
                    date: Option<String>,
                }
                #[derive(Deserialize)]
                struct GhInner {
                    message: String,
                    author: Option<GhAuthor>,
                }
                #[derive(Deserialize)]
                struct GhParent {
                    sha: String,
                }
                #[derive(Deserialize)]
                struct GhCommit {
                    sha: String,
                    commit: GhInner,
                    #[serde(default)]
                    parents: Vec<GhParent>,
                }
                if let Ok(list) = resp.json::<Vec<GhCommit>>().await {
                    return Ok(list
                        .into_iter()
                        .map(|c| {
                            let ts = c
                                .commit
                                .author
                                .as_ref()
                                .and_then(|a| a.date.as_deref())
                                .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                                .map(|dt| dt.timestamp().max(0) as u64)
                                .unwrap_or(0);
                            CommitEntry {
                                oid: c.sha,
                                message: c.commit.message,
                                author: c
                                    .commit
                                    .author
                                    .as_ref()
                                    .and_then(|a| a.name.clone())
                                    .unwrap_or_else(|| "Unknown".to_string()),
                                email: c
                                    .commit
                                    .author
                                    .as_ref()
                                    .and_then(|a| a.email.clone())
                                    .unwrap_or_default(),
                                timestamp: ts,
                                parents: c.parents.into_iter().map(|p| p.sha).collect(),
                            }
                        })
                        .collect());
                }
            }
        } else if let Some(project_path) = parse_gitlab_project_path(url) {
            let mut api = format!(
                "https://gitlab.com/api/v4/projects/{}/repository/commits?per_page={}",
                urlencoding::encode(&project_path),
                limit.clamp(1, 100),
            );
            if let Some(r) = ref_q {
                api.push_str(&format!("&ref_name={}", urlencoding::encode(r)));
            }
            if let Ok(client) = http_client()
                && let Ok(resp) = client.get(&api).send().await
                && resp.status().is_success()
            {
                #[derive(Deserialize)]
                struct GlCommit {
                    id: String,
                    message: String,
                    author_name: String,
                    author_email: String,
                    committed_date: Option<String>,
                    #[serde(default)]
                    parent_ids: Vec<String>,
                }
                if let Ok(list) = resp.json::<Vec<GlCommit>>().await {
                    return Ok(list
                        .into_iter()
                        .map(|c| {
                            let ts = c
                                .committed_date
                                .as_deref()
                                .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                                .map(|dt| dt.timestamp().max(0) as u64)
                                .unwrap_or(0);
                            CommitEntry {
                                oid: c.id,
                                message: c.message,
                                author: c.author_name,
                                email: c.author_email,
                                timestamp: ts,
                                parents: c.parent_ids,
                            }
                        })
                        .collect());
                }
            }
        } else if let Some((owner, repo_name)) = parse_codeberg_url(url) {
            let mut api = format!(
                "https://codeberg.org/api/v1/repos/{}/{}/commits?limit={}",
                urlencoding::encode(&owner),
                urlencoding::encode(&repo_name),
                limit.clamp(1, 100),
            );
            if let Some(r) = ref_q {
                api.push_str(&format!("&sha={}", urlencoding::encode(r)));
            }
            if let Ok(client) = http_client()
                && let Ok(resp) = client.get(&api).send().await
                && resp.status().is_success()
            {
                #[derive(Deserialize)]
                struct CbAuthor {
                    name: Option<String>,
                    email: Option<String>,
                    date: Option<String>,
                }
                #[derive(Deserialize)]
                struct CbInner {
                    message: String,
                    author: Option<CbAuthor>,
                }
                #[derive(Deserialize)]
                struct CbParent {
                    sha: String,
                }
                #[derive(Deserialize)]
                struct CbCommit {
                    sha: String,
                    commit: CbInner,
                    #[serde(default)]
                    parents: Vec<CbParent>,
                }
                if let Ok(list) = resp.json::<Vec<CbCommit>>().await {
                    return Ok(list
                        .into_iter()
                        .map(|c| {
                            let ts = c
                                .commit
                                .author
                                .as_ref()
                                .and_then(|a| a.date.as_deref())
                                .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                                .map(|dt| dt.timestamp().max(0) as u64)
                                .unwrap_or(0);
                            CommitEntry {
                                oid: c.sha,
                                message: c.commit.message,
                                author: c
                                    .commit
                                    .author
                                    .as_ref()
                                    .and_then(|a| a.name.clone())
                                    .unwrap_or_else(|| "Unknown".to_string()),
                                email: c
                                    .commit
                                    .author
                                    .as_ref()
                                    .and_then(|a| a.email.clone())
                                    .unwrap_or_default(),
                                timestamp: ts,
                                parents: c.parents.into_iter().map(|p| p.sha).collect(),
                            }
                        })
                        .collect());
                }
            }
        }
    }
    Err("Commits REST fast-path unavailable for this host".to_string())
}

async fn fetch_github_file(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> Result<String, String> {
    let bytes = fetch_github_file_bytes(owner, repo, path, git_ref).await?;
    String::from_utf8(bytes).map_err(|e| format!("UTF-8 decode error: {}", e))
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
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let response = client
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
        && encoding == "base64"
        && !content.trim().is_empty()
    {
        let cleaned = content.replace('\n', "");
        return base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &cleaned)
            .map_err(|e| format!("Base64 decode error: {}", e));
    }
    // Fallback for files > 1 MB where GitHub omits base64 `content`: fetch raw payload
    let raw_resp = client
        .get(&url)
        .header("Accept", "application/vnd.github.raw+json")
        .header("User-Agent", "nostr-blue")
        .send()
        .await
        .map_err(|e| format!("Raw request failed: {}", e))?;
    if !raw_resp.status().is_success() {
        return Err(format!("GitHub raw API error: {}", raw_resp.status()));
    }
    raw_resp
        .bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| format!("Read error: {}", e))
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
    let mut entries: Vec<TreeEntry> = tree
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
    entries.sort_by(|a, b| {
        let a_dir = a.entry_type == EntryType::Directory;
        let b_dir = b.entry_type == EntryType::Directory;
        b_dir.cmp(&a_dir).then_with(|| a.name.cmp(&b.name))
    });
    Ok(entries)
}

async fn fetch_gitlab_file(
    project_path: &str,
    path: &str,
    git_ref: &str,
) -> Result<String, String> {
    let clean = path.trim_start_matches('/');
    let url = format!(
        "https://gitlab.com/api/v4/projects/{}/repository/files/{}/raw?ref={}",
        urlencoding::encode(project_path),
        urlencoding::encode(clean),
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

async fn fetch_gitlab_file_bytes(
    project_path: &str,
    path: &str,
    git_ref: &str,
) -> Result<Vec<u8>, String> {
    let clean = path.trim_start_matches('/');
    let url = format!(
        "https://gitlab.com/api/v4/projects/{}/repository/files/{}/raw?ref={}",
        urlencoding::encode(project_path),
        urlencoding::encode(clean),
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

async fn fetch_gitlab_tree(
    project_path: &str,
    path: &str,
    git_ref: &str,
) -> Result<Vec<TreeEntry>, String> {
    let clean = path.trim_matches('/');
    let url = format!(
        "https://gitlab.com/api/v4/projects/{}/repository/tree?ref={}&path={}&per_page=100",
        urlencoding::encode(project_path),
        urlencoding::encode(git_ref),
        urlencoding::encode(clean),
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
    let mut mapped: Vec<TreeEntry> = entries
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
        .collect();
    mapped.sort_by(|a, b| {
        let a_dir = a.entry_type == EntryType::Directory;
        let b_dir = b.entry_type == EntryType::Directory;
        b_dir.cmp(&a_dir).then_with(|| a.name.cmp(&b.name))
    });
    Ok(mapped)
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
    let mut mapped: Vec<TreeEntry> = entries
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
        .collect();
    mapped.sort_by(|a, b| {
        let a_dir = a.entry_type == EntryType::Directory;
        let b_dir = b.entry_type == EntryType::Directory;
        b_dir.cmp(&a_dir).then_with(|| a.name.cmp(&b.name))
    });
    Ok(mapped)
}

/// Fetch all file paths in the repository (recursive).
/// Supports GitHub and GitLab REST APIs; falls back to `GitService` elsewhere.
pub async fn fetch_all_file_paths(
    repo: &Repository,
    git_ref: Option<&str>,
) -> Result<Vec<String>, String> {
    for ref_name in candidate_refs(git_ref) {
        for url in all_repo_urls(repo) {
            if let Some((owner, repo_name)) = parse_github_url(url) {
                if let Ok(paths) = fetch_github_all_paths(&owner, &repo_name, ref_name).await {
                    return Ok(paths);
                }
            } else if let Some(project_path) = parse_gitlab_project_path(url)
                && let Ok(paths) = fetch_gitlab_all_paths(&project_path, ref_name).await
            {
                return Ok(paths);
            }
        }
    }
    Err("Recursive REST file listing unavailable for this host".to_string())
}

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

async fn fetch_gitlab_all_paths(project_path: &str, git_ref: &str) -> Result<Vec<String>, String> {
    let url = format!(
        "https://gitlab.com/api/v4/projects/{}/repository/tree?ref={}&recursive=true&per_page=100",
        urlencoding::encode(project_path),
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
    #[derive(Deserialize)]
    struct GlEntry {
        path: String,
        #[serde(rename = "type")]
        entry_type: String,
    }
    let entries: Vec<GlEntry> = response
        .json()
        .await
        .map_err(|e| format!("Parse error: {}", e))?;
    Ok(entries
        .into_iter()
        .filter(|e| e.entry_type == "blob")
        .map(|e| e.path)
        .collect())
}

/// Fetch README content for a repository (tries common names).
/// Tries REST APIs (GitHub/GitLab/Codeberg) first, then falls back to `GitService`.
pub async fn fetch_readme(repo: &Repository, git_ref: Option<&str>) -> Result<String, String> {
    let readme_names = ["README.md", "README", "readme.md", "Readme.md", "README.txt"];
    for name in readme_names {
        if let Ok(content) = fetch_file(repo, name, git_ref).await {
            return Ok(content);
        }
    }
    use super::git_service;
    if git_service::GitService::is_initialized() || git_service::GitService::init().await.is_ok() {
        let effective_ref = git_ref.or(Some("HEAD"));
        for name in readme_names {
            if let Ok(content) = git_service::git_service()
                .read_file(repo, name, effective_ref)
                .await
            {
                return Ok(content);
            }
        }
    }
    Err("No README found".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gitlab_parser_supports_nested_subgroups() {
        assert_eq!(
            parse_gitlab_project_path("https://gitlab.com/org/sub/team/project.git").as_deref(),
            Some("org/sub/team/project")
        );
        assert_eq!(
            parse_gitlab_project_path("git@gitlab.com:org/sub/repo.git").as_deref(),
            Some("org/sub/repo")
        );
        assert_eq!(
            parse_gitlab_project_path("https://gitlab.com/org/sub/repo/-/tree/main").as_deref(),
            Some("org/sub/repo")
        );
        assert!(parse_gitlab_project_path("https://gitlab.com/only-one").is_none());
    }
}
