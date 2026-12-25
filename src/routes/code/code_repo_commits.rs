//! Repository Commits Page
//!
//! View commit history for a repository.
//! Uses forge REST APIs (GitHub/GitLab/Codeberg) first for instant zero-clone loading,
//! then falls back to `GitService::get_log`. Every commit links directly to `CodeRepoCommit`
//! and the header exposes a "Compare" link to `CodeRepoCompare`.
use crate::components::code::CodeRepoShell;
use crate::components::icons;
use crate::components::CopyButton;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::{fetch_repository, file_fetcher, git_service};
use crate::services::git_types::CommitEntry;
use crate::stores::{auth_store, nostr_client};
use crate::utils::format_time_ago;
use crate::utils::nip34::Repository;
use dioxus::prelude::*;

/// Split a commit message into its first-line title and optional body.
pub(super) fn split_commit_message(message: &str) -> (&str, Option<&str>) {
    match message.find('\n') {
        Some(idx) => (message[..idx].trim(), Some(message[idx..].trim())),
        None => (message.trim(), None),
    }
}

/// Return the first 7 characters of a hash, or the full string if shorter.
pub(super) fn short_hash(hash: &str) -> &str {
    hash.get(..7).unwrap_or(hash)
}

/// Repository commits page component
#[component]
pub fn CodeRepoCommits(naddr: String) -> Element {
    let mut repo_result = use_signal(|| None::<Result<Repository, String>>);
    let mut commits_result = use_signal(|| None::<Result<Vec<CommitEntry>, String>>);
    let mut reload_tick = use_signal(|| 0u32);
    let request_gen = use_stale_guard();

    use_effect(use_reactive((&naddr, &reload_tick), move |(n, _tick)| {
        let generation = request_gen.bump();
        commits_result.set(None);
        repo_result.set(None);
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        spawn(async move {
            let result = fetch_repository(&n).await;
            if request_gen.current() != generation {
                return;
            }
            if let Ok(ref repo) = result {
                // Fast-path: multi-forge REST commits (GitHub/GitLab/Codeberg)
                if let Ok(rest_commits) = file_fetcher::fetch_commits_rest(repo, None, 50).await
                    && !rest_commits.is_empty()
                {
                    if request_gen.current() != generation {
                        return;
                    }
                    commits_result.set(Some(Ok(rest_commits)));
                    repo_result.set(Some(result));
                    return;
                }

                // Fallback: universal GitService clone + auto-deepened log (GRASP / self-hosted)
                if git_service::GitService::is_initialized()
                    || git_service::GitService::init().await.is_ok()
                {
                    match git_service().get_log(repo, None, 50).await {
                        Ok(entries) => {
                            if request_gen.current() != generation {
                                return;
                            }
                            commits_result.set(Some(Ok(entries)));
                            repo_result.set(Some(result));
                            return;
                        }
                        Err(e) => {
                            if request_gen.current() != generation {
                                return;
                            }
                            commits_result.set(Some(Err(format!(
                                "Could not load commits: {e}"
                            ))));
                            repo_result.set(Some(result));
                            return;
                        }
                    }
                }

                if request_gen.current() != generation {
                    return;
                }
                commits_result.set(Some(Err(
                    "Could not initialize git backend to load commits.".to_string(),
                )));
            } else if let Err(ref e) = result {
                if request_gen.current() != generation {
                    return;
                }
                commits_result.set(Some(Err(format!("Failed to load repository: {e}"))));
            }
            if request_gen.current() != generation {
                return;
            }
            repo_result.set(Some(result));
        });
    }));

    let repo_snapshot = repo_result.read().as_ref().and_then(|r| r.as_ref().ok()).cloned();
    let repo_name = repo_snapshot
        .as_ref()
        .map(|r| r.display_name().to_string())
        .unwrap_or_else(|| "Repository".to_string());
    let is_owner = repo_snapshot.as_ref().is_some_and(|r| {
        auth_store::AUTH_STATE
            .read()
            .pubkey
            .as_deref()
            .is_some_and(|pk| pk.eq_ignore_ascii_case(&r.pubkey))
    });

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Commits".to_string(),
            subtitle: Some(repo_name),
            title_icon: Some(rsx! { icons::GitCommitHorizontalIcon { class: "w-5 h-5".to_string() } }),
            active_tab: Some("commits".to_string()),
            is_owner,
            trailing: Some(rsx! {
                Link {
                    to: Route::CodeRepoCompare { naddr: naddr.clone() },
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium border border-border rounded-lg hover:bg-accent transition",
                    icons::GitCompareIcon { class: "w-3.5 h-3.5".to_string() }
                    span { "Compare" }
                }
            }),
            match &*commits_result.read() {
                Some(Ok(list)) if !list.is_empty() => rsx! {
                    div { class: "space-y-3",
                        p { class: "text-xs font-medium text-muted-foreground",
                            "{list.len()} commits"
                        }
                        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs divide-y divide-border/60 overflow-hidden",
                            for commit in list.iter() {
                                GitCommitRow {
                                    key: "{commit.oid}",
                                    naddr: naddr.clone(),
                                    commit: commit.clone(),
                                }
                            }
                        }
                    }
                },
                Some(Ok(_)) => rsx! { EmptyCommits {} },
                Some(Err(e)) => rsx! {
                    div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full bg-destructive/10 flex items-center justify-center",
                            icons::InfoCircleIcon { class: "w-7 h-7 text-destructive".to_string() }
                        }
                        h3 { class: "font-semibold text-base", "Failed to load commits" }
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
fn GitCommitRow(naddr: String, commit: CommitEntry) -> Element {
    let (title, body) = split_commit_message(&commit.message);
    let formatted_date = if commit.timestamp > 0 {
        format_time_ago(commit.timestamp)
    } else {
        "Unknown".to_string()
    };
    let short_oid = short_hash(&commit.oid).to_string();
    let initial = commit
        .author
        .chars()
        .next()
        .unwrap_or('?')
        .to_ascii_uppercase();

    rsx! {
        div { class: "p-4 hover:bg-accent/35 transition flex items-start justify-between gap-4",
            div { class: "flex-1 min-w-0",
                Link {
                    to: Route::CodeRepoCommit {
                        naddr: naddr.clone(),
                        sha: commit.oid.clone(),
                    },
                    class: "font-medium text-sm text-foreground hover:text-primary hover:underline truncate block",
                    "{title}"
                }
                if let Some(b) = body {
                    if !b.is_empty() {
                        p { class: "text-xs text-muted-foreground mt-1 line-clamp-2", "{b}" }
                    }
                }
                div { class: "flex items-center gap-3 mt-2 text-xs text-muted-foreground flex-wrap",
                    div { class: "flex items-center gap-1.5",
                        div { class: "w-5 h-5 rounded-full bg-muted flex items-center justify-center text-[11px] font-semibold text-foreground/80",
                            "{initial}"
                        }
                        span { class: "font-medium text-foreground/80", "{commit.author}" }
                    }
                    span { "committed {formatted_date}" }
                }
            }
            div { class: "flex items-center gap-1.5 shrink-0",
                Link {
                    to: Route::CodeRepoCommit {
                        naddr,
                        sha: commit.oid.clone(),
                    },
                    class: "inline-flex items-center gap-1.5 px-2.5 py-1 bg-muted hover:bg-accent rounded-lg text-xs font-mono text-foreground transition",
                    icons::GitCommitIcon { class: "w-3 h-3 text-muted-foreground".to_string() }
                    "{short_oid}"
                }
                CopyButton {
                    value: commit.oid.clone(),
                    label: String::new(),
                    copied_label: String::new(),
                    title: "Copy full commit SHA".to_string(),
                    icon: true,
                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition".to_string(),
                }
            }
        }
    }
}

#[component]
fn EmptyCommits() -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-2",
            div { class: "w-14 h-14 mx-auto rounded-full bg-muted flex items-center justify-center",
                icons::GitCommitHorizontalIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
            }
            h3 { class: "font-semibold text-base", "No Commits" }
            p { class: "text-muted-foreground text-sm", "This repository has no commits yet." }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-3 animate-pulse",
            for i in 0..5 {
                div { key: "{i}", class: "rounded-2xl bg-card p-4 border border-border/60",
                    div { class: "h-4 bg-muted rounded w-3/4 mb-3" }
                    div { class: "flex items-center gap-3",
                        div { class: "h-5 w-5 bg-muted rounded-full" }
                        div { class: "h-3 bg-muted rounded w-32" }
                    }
                }
            }
        }
    }
}
