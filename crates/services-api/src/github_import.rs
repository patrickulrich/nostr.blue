//! GitHub Import Service
//!
//! Fetches repository metadata from GitHub for import wizard.
use serde::Deserialize;

/// GitHub repository metadata
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GitHubRepo {
    pub name: String,
    pub full_name: String,
    pub description: Option<String>,
    pub html_url: String,
    pub clone_url: String,
    pub ssh_url: String,
    pub default_branch: String,
    pub stargazers_count: u32,
    pub forks_count: u32,
    pub open_issues_count: u32,
    pub language: Option<String>,
    pub topics: Vec<String>,
    pub license: Option<GitHubLicense>,
    pub owner: GitHubOwner,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GitHubLicense {
    pub key: String,
    pub name: String,
    pub spdx_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GitHubOwner {
    pub login: String,
    pub avatar_url: String,
    #[serde(rename = "type")]
    pub owner_type: String,
}
fn is_safe_github_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains('/')
        && !seg.contains('\\')
        && !seg.contains('?')
        && !seg.contains('#')
        && !seg.contains('@')
}

/// Parse a GitHub URL to extract owner and repo
pub fn parse_github_url(url: &str) -> Option<(String, String)> {
    let url = url.trim().trim_end_matches(".git").trim_end_matches('/');

    // Try standard URL parsing first for strict host validation
    if let Ok(parsed) = url::Url::parse(url) {
        if parsed.domain() == Some("github.com") || parsed.domain() == Some("www.github.com") {
            let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
            if segments.len() >= 2
                && is_safe_github_segment(segments[0])
                && is_safe_github_segment(segments[1])
            {
                return Some((segments[0].to_string(), segments[1].to_string()));
            }
        }
        return None;
    }

    // Fallback for git@github.com:owner/repo SSH format (not RFC-compliant, won't parse above)
    if let Some(rest) = url.strip_prefix("git@github.com:") {
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2
            && is_safe_github_segment(parts[0])
            && is_safe_github_segment(parts[1])
        {
            return Some((parts[0].to_string(), parts[1].to_string()));
        }
    }

    // Fallback for bare github.com/owner/repo (no scheme, won't parse above)
    if let Some(rest) = url.strip_prefix("github.com/") {
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2
            && is_safe_github_segment(parts[0])
            && is_safe_github_segment(parts[1])
        {
            return Some((parts[0].to_string(), parts[1].to_string()));
        }
    }

    None
}
/// Fetch repository metadata from GitHub
pub async fn fetch_github_repo(owner: &str, repo: &str) -> Result<GitHubRepo, String> {
    if !is_safe_github_segment(owner) || !is_safe_github_segment(repo) {
        return Err("Invalid GitHub repository owner or name".to_string());
    }
    let url = format!(
        "https://api.github.com/repos/{}/{}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
    );
    let response = nostrblue_platform::http::http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&url)
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "nostr-blue")
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("Repository not found".to_string());
    }
    if !response.status().is_success() {
        return Err(format!("GitHub API error: {}", response.status()));
    }
    response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))
}
/// Parse a GitLab URL (`gitlab.com`) to extract the full project path (supports nested groups).
pub fn parse_gitlab_url(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches(".git").trim_end_matches('/');
    if let Ok(parsed) = url::Url::parse(url) {
        if parsed.domain() == Some("gitlab.com") || parsed.domain() == Some("www.gitlab.com") {
            let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
            // Stop at `/ - /` (GitLab UI subpaths like `/-/tree/main`)
            let end = segments.iter().position(|&s| s == "-").unwrap_or(segments.len());
            let path_segs = &segments[..end];
            if path_segs.len() >= 2 && path_segs.iter().all(|s| is_safe_github_segment(s)) {
                return Some(path_segs.join("/"));
            }
        }
        return None;
    }
    if let Some(rest) = url
        .strip_prefix("git@gitlab.com:")
        .or_else(|| url.strip_prefix("gitlab.com/"))
    {
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 && parts.iter().all(|s| is_safe_github_segment(s)) {
            return Some(parts.join("/"));
        }
    }
    None
}

/// Parse a Codeberg URL (`codeberg.org`) to extract `(owner, repo)`.
pub fn parse_codeberg_url(url: &str) -> Option<(String, String)> {
    let url = url.trim().trim_end_matches(".git").trim_end_matches('/');
    if let Ok(parsed) = url::Url::parse(url) {
        if parsed.domain() == Some("codeberg.org") || parsed.domain() == Some("www.codeberg.org") {
            let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
            if segments.len() >= 2
                && is_safe_github_segment(segments[0])
                && is_safe_github_segment(segments[1])
            {
                return Some((segments[0].to_string(), segments[1].to_string()));
            }
        }
        return None;
    }
    if let Some(rest) = url
        .strip_prefix("git@codeberg.org:")
        .or_else(|| url.strip_prefix("codeberg.org/"))
    {
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2
            && is_safe_github_segment(parts[0])
            && is_safe_github_segment(parts[1])
        {
            return Some((parts[0].to_string(), parts[1].to_string()));
        }
    }
    None
}

/// Fetch repository metadata from GitLab (`gitlab.com`) and map into [`GitHubRepo`].
pub async fn fetch_gitlab_repo(project_path: &str) -> Result<GitHubRepo, String> {
    let encoded = urlencoding::encode(project_path);
    let url = format!("https://gitlab.com/api/v4/projects/{encoded}");
    let response = nostrblue_platform::http::http_client()
        .map_err(|e| format!("HTTP client init failed: {e}"))?
        .get(&url)
        .header("User-Agent", "nostr-blue")
        .send()
        .await
        .map_err(|e| format!("Request failed: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("Repository not found on GitLab".to_string());
    }
    if !response.status().is_success() {
        return Err(format!("GitLab API error: {}", response.status()));
    }
    #[derive(Deserialize)]
    struct GitLabNamespace {
        path: String,
        #[serde(default)]
        avatar_url: Option<String>,
        #[serde(default)]
        kind: String,
    }
    #[derive(Deserialize)]
    struct GitLabProject {
        path: String,
        path_with_namespace: String,
        #[serde(default)]
        description: Option<String>,
        web_url: String,
        http_url_to_repo: String,
        #[serde(default)]
        ssh_url_to_repo: String,
        #[serde(default)]
        default_branch: Option<String>,
        #[serde(default)]
        star_count: u32,
        #[serde(default)]
        forks_count: u32,
        #[serde(default)]
        open_issues_count: u32,
        #[serde(default)]
        topics: Vec<String>,
        #[serde(default)]
        avatar_url: Option<String>,
        #[serde(default)]
        created_at: String,
        #[serde(default)]
        last_activity_at: String,
        namespace: GitLabNamespace,
    }
    let proj: GitLabProject = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse GitLab response: {e}"))?;
    let raw_avatar = proj
        .avatar_url
        .or(proj.namespace.avatar_url)
        .unwrap_or_default();
    let avatar_url = if raw_avatar.starts_with('/') {
        format!("https://gitlab.com{raw_avatar}")
    } else {
        raw_avatar
    };
    Ok(GitHubRepo {
        name: proj.path,
        full_name: proj.path_with_namespace,
        description: proj.description.filter(|d| !d.trim().is_empty()),
        html_url: proj.web_url,
        clone_url: proj.http_url_to_repo,
        ssh_url: proj.ssh_url_to_repo,
        default_branch: proj.default_branch.unwrap_or_else(|| "main".to_string()),
        stargazers_count: proj.star_count,
        forks_count: proj.forks_count,
        open_issues_count: proj.open_issues_count,
        language: None,
        topics: proj.topics,
        license: None,
        owner: GitHubOwner {
            login: proj.namespace.path,
            avatar_url,
            owner_type: proj.namespace.kind,
        },
        created_at: proj.created_at,
        updated_at: proj.last_activity_at,
    })
}

/// Fetch repository metadata from Codeberg (`codeberg.org` / Forgejo API) and map into [`GitHubRepo`].
pub async fn fetch_codeberg_repo(owner: &str, repo: &str) -> Result<GitHubRepo, String> {
    if !is_safe_github_segment(owner) || !is_safe_github_segment(repo) {
        return Err("Invalid Codeberg repository owner or name".to_string());
    }
    let url = format!(
        "https://codeberg.org/api/v1/repos/{}/{}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
    );
    let response = nostrblue_platform::http::http_client()
        .map_err(|e| format!("HTTP client init failed: {e}"))?
        .get(&url)
        .header("User-Agent", "nostr-blue")
        .send()
        .await
        .map_err(|e| format!("Request failed: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("Repository not found on Codeberg".to_string());
    }
    if !response.status().is_success() {
        return Err(format!("Codeberg API error: {}", response.status()));
    }
    #[derive(Deserialize)]
    struct CodebergOwner {
        login: String,
        #[serde(default)]
        avatar_url: String,
    }
    #[derive(Deserialize)]
    struct CodebergRepo {
        name: String,
        full_name: String,
        #[serde(default)]
        description: String,
        html_url: String,
        clone_url: String,
        #[serde(default)]
        ssh_url: String,
        #[serde(default)]
        default_branch: String,
        #[serde(default)]
        stars_count: u32,
        #[serde(default)]
        forks_count: u32,
        #[serde(default)]
        open_issues_count: u32,
        #[serde(default)]
        language: String,
        #[serde(default)]
        created_at: String,
        #[serde(default)]
        updated_at: String,
        owner: CodebergOwner,
    }
    let cb: CodebergRepo = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse Codeberg response: {e}"))?;
    Ok(GitHubRepo {
        name: cb.name,
        full_name: cb.full_name,
        description: (!cb.description.trim().is_empty()).then_some(cb.description),
        html_url: cb.html_url,
        clone_url: cb.clone_url,
        ssh_url: cb.ssh_url,
        default_branch: if cb.default_branch.is_empty() {
            "main".to_string()
        } else {
            cb.default_branch
        },
        stargazers_count: cb.stars_count,
        forks_count: cb.forks_count,
        open_issues_count: cb.open_issues_count,
        language: (!cb.language.trim().is_empty()).then_some(cb.language),
        topics: Vec::new(),
        license: None,
        owner: GitHubOwner {
            login: cb.owner.login,
            avatar_url: cb.owner.avatar_url,
            owner_type: "User".to_string(),
        },
        created_at: cb.created_at,
        updated_at: cb.updated_at,
    })
}

/// Fetch repository metadata from a supported Git forge URL (GitHub, GitLab, or Codeberg).
pub async fn fetch_repo_from_url(repo_url: &str) -> Result<GitHubRepo, String> {
    if let Some((owner, repo)) = parse_github_url(repo_url) {
        return fetch_github_repo(&owner, &repo).await;
    }
    if let Some(project_path) = parse_gitlab_url(repo_url) {
        return fetch_gitlab_repo(&project_path).await;
    }
    if let Some((owner, repo)) = parse_codeberg_url(repo_url) {
        return fetch_codeberg_repo(&owner, &repo).await;
    }
    Err("Unsupported or invalid repository URL. Enter a GitHub, GitLab, or Codeberg URL.".to_string())
}
/// Fetch user's repositories
pub async fn fetch_user_repos(username: &str, limit: usize) -> Result<Vec<GitHubRepo>, String> {
    if !is_safe_github_segment(username) {
        return Err("Invalid GitHub username".to_string());
    }
    let url = format!(
        "https://api.github.com/users/{}/repos?sort=updated&per_page={}",
        urlencoding::encode(username),
        limit,
    );
    let response = nostrblue_platform::http::http_client()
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
    response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))
}
/// Search GitHub repositories
pub async fn search_repos(query: &str, limit: usize) -> Result<Vec<GitHubRepo>, String> {
    let url = format!(
        "https://api.github.com/search/repositories?q={}&per_page={}",
        urlencoding::encode(query),
        limit,
    );
    let response = nostrblue_platform::http::http_client()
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
    #[derive(Deserialize)]
    struct SearchResponse {
        items: Vec<GitHubRepo>,
    }
    let search: SearchResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))?;
    Ok(search.items)
}
/// GitHub commit info
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GitHubCommit {
    pub sha: String,
    pub commit: GitHubCommitDetail,
    pub author: Option<GitHubOwner>,
    pub html_url: String,
}
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GitHubCommitDetail {
    pub message: String,
    pub author: GitHubCommitAuthor,
}
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GitHubCommitAuthor {
    pub name: String,
    pub email: String,
    pub date: String,
}
/// Fetch recent commits
pub async fn fetch_commits(
    owner: &str,
    repo: &str,
    limit: usize,
) -> Result<Vec<GitHubCommit>, String> {
    if !is_safe_github_segment(owner) || !is_safe_github_segment(repo) {
        return Err("Invalid GitHub repository owner or name".to_string());
    }
    let url = format!(
        "https://api.github.com/repos/{}/{}/commits?per_page={}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        limit,
    );
    let response = nostrblue_platform::http::http_client()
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
    response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))
}
/// Fetch recent commits for a specific file path
pub async fn fetch_file_commits(
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
    limit: usize,
) -> Result<Vec<GitHubCommit>, String> {
    if !is_safe_github_segment(owner) || !is_safe_github_segment(repo) {
        return Err("Invalid GitHub repository owner or name".to_string());
    }
    let url = format!(
        "https://api.github.com/repos/{}/{}/commits?path={}&sha={}&per_page={}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        urlencoding::encode(path),
        urlencoding::encode(git_ref),
        limit,
    );
    let response = nostrblue_platform::http::http_client()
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
    response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))
}
/// Fetch branches
pub async fn fetch_branches(owner: &str, repo: &str) -> Result<Vec<String>, String> {
    if !is_safe_github_segment(owner) || !is_safe_github_segment(repo) {
        return Err("Invalid GitHub repository owner or name".to_string());
    }
    let url = format!(
        "https://api.github.com/repos/{}/{}/branches",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
    );
    let response = nostrblue_platform::http::http_client()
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
    #[derive(Deserialize)]
    struct Branch {
        name: String,
    }
    let branches: Vec<Branch> = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))?;
    Ok(branches.into_iter().map(|b| b.name).collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_parse_github_url() {
        assert_eq!(
            parse_github_url("https://github.com/owner/repo"),
            Some(("owner".to_string(), "repo".to_string())),
        );
        assert_eq!(
            parse_github_url("https://github.com/owner/repo.git"),
            Some(("owner".to_string(), "repo".to_string())),
        );
        assert_eq!(
            parse_github_url("git@github.com:owner/repo.git"),
            Some(("owner".to_string(), "repo".to_string())),
        );
        assert_eq!(
            parse_github_url("github.com/owner/repo"),
            Some(("owner".to_string(), "repo".to_string())),
        );
        assert_eq!(parse_github_url("not-a-github-url"), None);
        // Spoofed domain variants must be rejected
        assert_eq!(
            parse_github_url("https://github.com.evil.com/owner/repo"),
            None
        );
        assert_eq!(parse_github_url("https://fakegithub.com/owner/repo"), None);
    }

    #[test]
    fn test_parse_gitlab_and_codeberg_urls() {
        assert_eq!(
            parse_gitlab_url("https://gitlab.com/group/sub/project.git"),
            Some("group/sub/project".to_string()),
        );
        assert_eq!(
            parse_gitlab_url("https://gitlab.com/group/project/-/tree/main"),
            Some("group/project".to_string()),
        );
        assert_eq!(
            parse_gitlab_url("git@gitlab.com:org/repo.git"),
            Some("org/repo".to_string()),
        );
        assert_eq!(
            parse_gitlab_url("https://gitlab.com.evil.com/org/repo"),
            None,
        );
        assert_eq!(
            parse_codeberg_url("https://codeberg.org/owner/repo"),
            Some(("owner".to_string(), "repo".to_string())),
        );
        assert_eq!(
            parse_codeberg_url("git@codeberg.org:owner/repo.git"),
            Some(("owner".to_string(), "repo".to_string())),
        );
        assert_eq!(
            parse_codeberg_url("https://codeberg.org.evil.com/owner/repo"),
            None,
        );
    }
}
