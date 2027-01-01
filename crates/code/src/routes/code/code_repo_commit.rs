//! Commit Detail Page
//!
//! Displays a single commit with its diff and stats.
//! Tries GitHub REST API fast-path when available, then falls back to universal
//! `GitService::get_commit_detail` (supporting GRASP, GitLab, Codeberg, and self-hosted repos).
use super::code_repo_commits::{short_hash, split_commit_message};
use crate::components::code::{CodeRepoShell, DiffViewer};
use crate::components::{icons, CopyButton};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::platform::http::http_client;
use crate::services::git_hosting::{
    fetch_repository, git_service,
    github_import::{parse_github_url, GitHubCommitAuthor, GitHubOwner},
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::{format_commit_date, format_time_ago};
use dioxus::prelude::*;
use nostrblue_protocol::code_diff::parse_unified_diff;
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, PartialEq)]
struct CommitDetail {
    message: String,
    author_name: String,
    author_avatar: Option<String>,
    date_display: String,
    diff: String,
    diff_error: Option<String>,
    additions: u32,
    deletions: u32,
    files_changed: u32,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitResponse {
    commit: GitHubCommitMeta,
    author: Option<GitHubOwner>,
    stats: Option<GitHubCommitStats>,
    files: Option<Vec<GitHubCommitFile>>,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitMeta {
    message: String,
    author: GitHubCommitAuthor,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitStats {
    additions: u32,
    deletions: u32,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitFile {
    filename: String,
    status: String,
    patch: Option<String>,
    previous_filename: Option<String>,
}

/// Commit detail page component
#[component]
pub fn CodeRepoCommit(naddr: String, sha: String) -> Element {
    let mut commit_result = use_signal(|| None::<Result<CommitDetail, String>>);
    let mut is_owner_sig = use_signal(|| false);
    let mut reload_tick = use_signal(|| 0u32);
    let request_id = use_stale_guard();

    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    let tick = *reload_tick.read();
    use_effect(use_reactive(
        (&naddr, &sha, &client_ready, &tick),
        move |(n, s, initialized, _tick)| {
            if !initialized {
                return;
            }
            let current_id = request_id.bump();
            commit_result.set(None);
            spawn(async move {
                let repo = match fetch_repository(&n).await {
                    Ok(r) => r,
                    Err(e) => {
                        if request_id.current() == current_id {
                            commit_result
                                .set(Some(Err(format!("Failed to fetch repository: {e}"))));
                        }
                        return;
                    }
                };
                if request_id.current() != current_id {
                    return;
                }
                let owner = auth_store::AUTH_STATE
                    .peek()
                    .pubkey
                    .as_deref()
                    .is_some_and(|pk| pk.eq_ignore_ascii_case(&repo.pubkey));
                is_owner_sig.set(owner);

                // Fast-path: GitHub REST API commit detail
                for url in repo.clone.iter().chain(repo.web.iter()) {
                    if let Some((owner_name, repo_name)) = parse_github_url(url)
                        && let Ok(detail) = fetch_commit_detail(&owner_name, &repo_name, &s).await
                    {
                        if request_id.current() == current_id {
                            commit_result.set(Some(Ok(detail)));
                        }
                        return;
                    }
                }

                // Universal fallback: GitService::get_commit_detail (GRASP, GitLab, Codeberg, self-hosted)
                if git_service::GitService::is_initialized()
                    || git_service::GitService::init().await.is_ok()
                {
                    match git_service().get_commit_detail(&repo, &s).await {
                        Ok(entry) => {
                            if request_id.current() != current_id {
                                return;
                            }
                            let parsed = parse_unified_diff(&entry.diff);
                            let detail = CommitDetail {
                                message: entry.message,
                                author_name: entry.author,
                                author_avatar: None,
                                date_display: if entry.timestamp > 0 {
                                    format_time_ago(entry.timestamp)
                                } else {
                                    "Unknown".to_string()
                                },
                                diff_error: if entry.diff.trim().is_empty() {
                                    Some("No textual patch diff available for this commit.".to_string())
                                } else {
                                    None
                                },
                                diff: entry.diff,
                                additions: parsed.total_additions as u32,
                                deletions: parsed.total_deletions as u32,
                                files_changed: parsed.files.len() as u32,
                            };
                            commit_result.set(Some(Ok(detail)));
                            return;
                        }
                        Err(e) => {
                            if request_id.current() == current_id {
                                commit_result.set(Some(Err(format!(
                                    "Failed to load commit {s}: {e}"
                                ))));
                            }
                            return;
                        }
                    }
                }

                if request_id.current() == current_id {
                    commit_result.set(Some(Err(
                        "Unable to load commit details from remote or git backend.".to_string(),
                    )));
                }
            });
        },
    ));

    let ai_btn = {
        #[cfg(feature = "ai_chat")]
        {
            commit_result.read().as_ref().and_then(|r| r.as_ref().ok()).map(|detail| {
                let d_title = split_commit_message(&detail.message).0.to_string();
                let d_diff: String = detail.diff.chars().take(4000).collect();
                let d_sha = sha.clone();
                let d_naddr = naddr.clone();
                rsx! {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                        onclick: move |_| {
                            nostrblue_core::lifecycle::open_quick_ai_payload(
                                nostrblue_core::lifecycle::QuickAiPayload {
                                    kind: nostrblue_core::lifecycle::AiContextKind::CodePullRequest,
                                    title: format!("Commit {}: {d_title}", short_hash(&d_sha)),
                                    subtitle: Some(format!("SHA {d_sha}")),
                                    excerpt: d_title.clone(),
                                    system_context: format!(
                                        "Git Commit `{d_sha}`:\n{d_title}\n\n```diff\n{d_diff}\n```"
                                    ),
                                    source_path: Some(crate::route_paths::code_repo_commit(&(d_naddr.clone()), &(d_sha.clone()))),
                                    suggested_prompts: vec![
                                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                                            "Explain commit",
                                            "Explain what this commit changed and any subtle side effects.",
                                        ),
                                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                                            "Audit diff",
                                            "Check this commit diff for regressions or security issues.",
                                        ),
                                    ],
                                    auto_prompt: None,
                                },
                            );
                        },
                        icons::SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Ask AI" }
                    }
                }
            })
        }
        #[cfg(not(feature = "ai_chat"))]
        {
            None::<Element>
        }
    };

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: format!("Commit {}", short_hash(&sha)),
            subtitle: None,
            title_icon: Some(rsx! { icons::GitCommitHorizontalIcon { class: "w-5 h-5".to_string() } }),
            back_to: Some(crate::route_paths::code_repo_sub(&naddr, "commits")),
            back_label: "Back to commits".to_string(),
            active_tab: Some("commits".to_string()),
            is_owner: *is_owner_sig.read(),
            trailing: ai_btn,
            match &*commit_result.read() {
                Some(Ok(detail)) => rsx! {
                    div { class: "space-y-4",
                        CommitHeader { detail: detail.clone(), sha: sha.clone() }
                        if let Some(ref err) = detail.diff_error {
                            div { class: "p-3 bg-muted/60 border border-border rounded-xl text-sm text-muted-foreground",
                                "{err}"
                            }
                        }
                        if !detail.diff.is_empty() {
                            DiffViewer { content: detail.diff.clone(), is_cover_letter: false }
                        }
                    }
                },
                Some(Err(e)) => rsx! {
                    div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full bg-destructive/10 flex items-center justify-center",
                            icons::InfoCircleIcon { class: "w-7 h-7 text-destructive".to_string() }
                        }
                        h3 { class: "font-semibold text-base", "Failed to load commit" }
                        p { class: "text-muted-foreground text-sm", "{e}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                            "Retry"
                        }
                    }
                },
                None => rsx! { LoadingSkeleton {} },
            }
        }
    }
}

#[component]
fn CommitHeader(detail: CommitDetail, sha: String) -> Element {
    let (title_ref, body_ref) = split_commit_message(&detail.message);
    let title = title_ref.to_string();
    let body = body_ref.map(str::to_string);
    let short_sha = short_hash(&sha);

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 sm:p-5 space-y-3",
            h2 { class: "text-lg font-bold text-foreground", "{title}" }
            if let Some(ref b) = body {
                if !b.is_empty() {
                    pre { class: "text-sm text-muted-foreground whitespace-pre-wrap font-sans",
                        "{b}"
                    }
                }
            }
            div { class: "flex items-center gap-3 text-xs sm:text-sm text-muted-foreground flex-wrap",
                div { class: "flex items-center gap-2",
                    if let Some(ref avatar) = detail.author_avatar {
                        img {
                            class: "w-5 h-5 rounded-full",
                            src: "{avatar}",
                            alt: "{detail.author_name}",
                        }
                    } else {
                        div { class: "w-5 h-5 rounded-full bg-muted flex items-center justify-center text-xs font-semibold text-foreground/80",
                            "{detail.author_name.chars().next().unwrap_or('?').to_ascii_uppercase()}"
                        }
                    }
                    span { class: "font-medium text-foreground", "{detail.author_name}" }
                }
                span { "committed {detail.date_display}" }
                div { class: "inline-flex items-center gap-1 ml-auto",
                    code { class: "px-2 py-0.5 bg-muted rounded text-xs font-mono text-foreground",
                        "{short_sha}"
                    }
                    CopyButton {
                        value: sha.clone(),
                        label: String::new(),
                        copied_label: String::new(),
                        title: "Copy commit SHA".to_string(),
                        icon: true,
                        class: "p-1 rounded hover:bg-accent transition".to_string(),
                    }
                }
            }
            div { class: "flex gap-4 text-xs font-mono pt-1 border-t border-border/50",
                span { class: "text-emerald-600 dark:text-emerald-400 font-semibold", "+{detail.additions}" }
                span { class: "text-red-600 dark:text-red-400 font-semibold", "-{detail.deletions}" }
                span { class: "text-muted-foreground font-sans",
                    "{detail.files_changed} file(s) changed"
                }
            }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-4 animate-pulse",
            div { class: "rounded-2xl bg-card border border-border/60 p-4 space-y-4",
                div { class: "h-6 bg-muted rounded w-3/4" }
                div { class: "flex items-center gap-4",
                    div { class: "h-5 w-5 bg-muted rounded-full" }
                    div { class: "h-4 bg-muted rounded w-32" }
                    div { class: "h-4 bg-muted rounded w-24" }
                }
                div { class: "flex gap-4",
                    div { class: "h-4 bg-muted rounded w-16" }
                    div { class: "h-4 bg-muted rounded w-16" }
                    div { class: "h-4 bg-muted rounded w-24" }
                }
            }
            div { class: "h-64 bg-muted rounded-2xl" }
        }
    }
}

const COMMIT_CACHE_MAX: usize = 50;
/// Hard ceiling for GitHub commit JSON responses (commits with large diffs
/// fall back cleanly rather than exhausting browser/native memory).
const MAX_GITHUB_COMMIT_JSON_BYTES: usize = 8 * 1024 * 1024;

fn is_valid_commit_sha(sha: &str) -> bool {
    (7..=64).contains(&sha.len()) && sha.chars().all(|c| c.is_ascii_hexdigit())
}

thread_local! {
    static COMMIT_CACHE: RefCell<HashMap<String, CommitDetail>> = RefCell::new(HashMap::new());
    static COMMIT_CACHE_ORDER: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
}

async fn fetch_commit_detail(owner: &str, repo: &str, sha: &str) -> Result<CommitDetail, String> {
    if !is_valid_commit_sha(sha) {
        return Err(format!("Invalid commit SHA: {sha}"));
    }
    let cache_key = format!("{owner}/{repo}/{sha}");
    if let Some(detail) = COMMIT_CACHE.with(|c| c.borrow().get(&cache_key).cloned()) {
        COMMIT_CACHE_ORDER.with(|order| {
            let mut order = order.borrow_mut();
            if let Some(pos) = order.iter().position(|k| k == &cache_key) {
                order.remove(pos);
                order.push_back(cache_key.clone());
            }
        });
        return Ok(detail);
    }

    let api_url = format!(
        "https://api.github.com/repos/{}/{}/commits/{}",
        urlencoding::encode(owner),
        urlencoding::encode(repo),
        urlencoding::encode(sha),
    );
    let req = http_client()
        .map_err(|e| format!("HTTP client init failed: {e}"))?
        .get(&api_url)
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "nostr-blue");
    let meta_resp =
        crate::platform::http::send_with_timeout(req, "fetch GitHub commit detail").await?;
    if !meta_resp.status().is_success() {
        return Err(format!("GitHub API error: {}", meta_resp.status()));
    }
    let json: GitHubCommitResponse = crate::platform::http::read_response_json_bounded(
        meta_resp,
        MAX_GITHUB_COMMIT_JSON_BYTES,
    )
    .await
    .map_err(|e| format!("Parse error: {e}"))?;

    let (diff, diff_error) = if let Some(ref files) = json.files {
        let mut parts = Vec::new();
        for file in files {
            let old_name = file.previous_filename.as_deref().unwrap_or(&file.filename);
            parts.push(format!("diff --git a/{} b/{}", old_name, file.filename));
            match file.status.as_str() {
                "added" => {
                    parts.push("--- /dev/null".to_string());
                    parts.push(format!("+++ b/{}", file.filename));
                }
                "removed" => {
                    parts.push(format!("--- a/{}", file.filename));
                    parts.push("+++ /dev/null".to_string());
                }
                _ => {
                    parts.push(format!("--- a/{}", old_name));
                    parts.push(format!("+++ b/{}", file.filename));
                }
            }
            if let Some(ref patch) = file.patch {
                parts.push(patch.clone());
            } else {
                parts.push(format!(
                    "Binary file or content unchanged ({})",
                    file.status
                ));
            }
        }
        if parts.is_empty() {
            (String::new(), Some("No patch data found in commit".to_string()))
        } else {
            (parts.join("\n"), None)
        }
    } else {
        (String::new(), Some("No file patches available".to_string()))
    };

    let author_avatar = json.author.as_ref().map(|a| a.avatar_url.clone());
    let author_name = json
        .author
        .as_ref()
        .map(|a| a.login.clone())
        .unwrap_or_else(|| json.commit.author.name.clone());
    let stats = json.stats.as_ref();
    let files_changed = json.files.as_ref().map(|f| f.len() as u32).unwrap_or(0);

    let detail = CommitDetail {
        message: json.commit.message,
        author_name,
        author_avatar,
        date_display: format_commit_date(&json.commit.author.date),
        diff,
        diff_error,
        additions: stats.map(|s| s.additions).unwrap_or(0),
        deletions: stats.map(|s| s.deletions).unwrap_or(0),
        files_changed,
    };

    COMMIT_CACHE.with(|c| {
        COMMIT_CACHE_ORDER.with(|order| {
            let mut cache = c.borrow_mut();
            let mut order = order.borrow_mut();
            if !cache.contains_key(&cache_key) {
                if order.len() >= COMMIT_CACHE_MAX
                    && let Some(oldest) = order.pop_front()
                {
                    cache.remove(&oldest);
                }
                order.push_back(cache_key.clone());
            }
            cache.insert(cache_key, detail.clone());
        });
    });

    Ok(detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_commit_sha_validation_and_response_bound() {
        assert!(is_valid_commit_sha("0123456"));
        assert!(is_valid_commit_sha("0123456789abcdef0123456789abcdef01234567"));
        assert!(!is_valid_commit_sha("short"));
        assert!(!is_valid_commit_sha("0123456/../../etc"));
        assert!(!is_valid_commit_sha("zzzzzzz"));
        assert_eq!(MAX_GITHUB_COMMIT_JSON_BYTES, 8 * 1024 * 1024);
    }
}
