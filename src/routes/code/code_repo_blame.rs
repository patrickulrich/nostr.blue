//! Repository Blame View
//!
//! Displays file content with line-by-line blame attribution (native `git2` on Desktop/Mobile,
//! GitHub REST commit history or isomorphic-git fallback on Web) and pure-Rust syntax highlighting.
use crate::components::code::{
    decode_git_ref_param, encode_git_ref_param, split_path, CodeRepoShell,
};
use crate::components::icons;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::{
    fetch_repository, file_fetcher,
    git_service::{self, extract_github_info},
    github_import::{fetch_file_commits, GitHubCommit},
};
use crate::services::git_types::BlameLineEntry;
use crate::stores::{auth_store, nostr_client};
use crate::utils::{format_time_ago, is_safe_path, nip34::Repository};
use dioxus::prelude::*;
use nostrblue_protocol::code_highlight::{highlight_code, Language};

const MAX_BLAME_DISPLAY_LINES: usize = 5000;

#[component]
pub fn CodeRepoBlame(naddr: String, git_ref: String, path: Vec<String>) -> Element {
    let path_str = path.join("/");
    let decoded_ref = decode_git_ref_param(&git_ref);
    let encoded_ref = encode_git_ref_param(&decoded_ref);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut file_content = use_signal(String::new);
    let mut blame_lines = use_signal(Vec::<BlameLineEntry>::new);
    let mut commits = use_signal(Vec::<GitHubCommit>::new);
    let mut repo_signal = use_signal(|| None::<Repository>);
    let mut github_info = use_signal(|| None::<(String, String)>);
    let mut reload_tick = use_signal(|| 0u32);

    let filename = path_str.rsplit('/').next().unwrap_or(&path_str).to_string();
    let stale_gen = use_stale_guard();

    use_effect(use_reactive(
        (&naddr, &decoded_ref, &path_str, &reload_tick),
        move |(naddr, git_ref, path, _tick)| {
            let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
            if !client_initialized {
                return;
            }
            let current_gen = stale_gen.bump();
            loading.set(true);
            error.set(None);
            commits.set(Vec::new());
            blame_lines.set(Vec::new());
            file_content.set(String::new());
            spawn(async move {
                if !is_safe_path(&path) {
                    error.set(Some("Invalid path".to_string()));
                    loading.set(false);
                    return;
                }
                let repo = match fetch_repository(&naddr).await {
                    Ok(r) => r,
                    Err(e) => {
                        if stale_gen.current() != current_gen {
                            return;
                        }
                        error.set(Some(format!("Repository not found: {e}")));
                        loading.set(false);
                        return;
                    }
                };
                if stale_gen.current() != current_gen {
                    return;
                }
                repo_signal.set(Some(repo.clone()));
                let gh_info = extract_github_info(&repo);
                github_info.set(gh_info.clone());

                // 1. Try native/universal `git_service().blame_file` first on native targets
                //    or whenever there is no GitHub host (works on GRASP / GitLab / Codeberg / self-hosted)
                let try_git_blame = cfg!(not(feature = "web")) || gh_info.is_none();
                if try_git_blame
                    && (git_service::GitService::is_initialized()
                        || git_service::GitService::init().await.is_ok())
                    && let Ok(entries) = git_service::git_service()
                        .blame_file(&repo, &path, Some(&git_ref))
                        .await
                    && !entries.is_empty()
                {
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    let joined = entries
                        .iter()
                        .map(|l| l.content.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    file_content.set(joined);
                    blame_lines.set(entries);
                    loading.set(false);
                    return;
                }

                // 2. Forge REST fast-path (GitHub commits + multi-forge file content)
                if let Some((owner, repo_name)) = gh_info {
                    let (file_res, commits_res) = futures::join!(
                        file_fetcher::fetch_file(&repo, &path, Some(&git_ref)),
                        fetch_file_commits(&owner, &repo_name, &path, &git_ref, 30),
                    );
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    match file_res {
                        Ok(content) => file_content.set(content),
                        Err(e) => {
                            error.set(Some(format!("Failed to load file: {e}")));
                            loading.set(false);
                            return;
                        }
                    }
                    if let Ok(c) = commits_res {
                        commits.set(c);
                    }
                    loading.set(false);
                    return;
                }

                // 3. Final fallback: REST file content without GitHub commits
                match file_fetcher::fetch_file(&repo, &path, Some(&git_ref)).await {
                    Ok(content) => {
                        if stale_gen.current() == current_gen {
                            file_content.set(content);
                            loading.set(false);
                        }
                    }
                    Err(e) => {
                        if stale_gen.current() == current_gen {
                            error.set(Some(format!("Failed to load blame data: {e}")));
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    let github_blame_url = {
        let gh = github_info();
        let dp = path_str.clone();
        let gr = decoded_ref.clone();
        gh.map(|(owner, repo_name)| {
            format!(
                "https://github.com/{}/{}/blame/{}/{}",
                urlencoding::encode(&owner),
                urlencoding::encode(&repo_name),
                urlencoding::encode(&gr),
                dp.split('/')
                    .map(|seg| urlencoding::encode(seg))
                    .collect::<Vec<_>>()
                    .join("/")
            )
        })
    };

    let repo_snapshot = repo_signal();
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
            title: format!("Blame · {filename}"),
            subtitle: Some(format!("{decoded_ref} · {path_str}")),
            title_icon: Some(rsx! { icons::ClockIcon { class: "w-5 h-5".to_string() } }),
            back_to: Some(Route::CodeRepoBlob {
                naddr: naddr.clone(),
                git_ref: encoded_ref.clone(),
                path: split_path(&path_str),
            }),
            back_label: "Back to file".to_string(),
            active_tab: Some("code".to_string()),
            is_owner,
            trailing: github_blame_url.as_ref().map(|url| {
                let u = url.clone();
                rsx! {
                    a {
                        href: "{u}",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 text-xs font-medium text-primary bg-primary/10 hover:bg-primary/20 rounded-lg transition",
                        span { class: "hidden sm:inline", "GitHub Blame" }
                        icons::ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }),
            div { class: "space-y-4",
                if loading() {
                    BlameLoadingSkeleton {}
                } else if let Some(err) = error() {
                    div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full bg-destructive/10 flex items-center justify-center",
                            icons::InfoCircleIcon { class: "w-7 h-7 text-destructive".to_string() }
                        }
                        h3 { class: "text-base font-semibold", "Unable to Load Blame" }
                        p { class: "text-muted-foreground text-sm", "{err}" }
                        div { class: "flex items-center justify-center gap-3 pt-1",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                                "Retry"
                            }
                            Link {
                                to: Route::CodeRepoBlob {
                                    naddr: naddr.clone(),
                                    git_ref: encoded_ref.clone(),
                                    path: split_path(&path_str),
                                },
                                class: "px-4 py-2 text-sm font-medium border border-border hover:bg-accent rounded-lg transition",
                                "Back to File"
                            }
                        }
                    }
                } else {
                    if !commits().is_empty() {
                        BlameCommitHeader {
                            naddr: naddr.clone(),
                            commits: commits(),
                            filename: filename.clone(),
                        }
                    }
                    BlameFileContent {
                        naddr: naddr.clone(),
                        content: file_content(),
                        blame_lines: blame_lines(),
                        filename: filename.clone(),
                    }
                }
            }
        }
    }
}

#[component]
fn BlameCommitHeader(naddr: String, commits: Vec<GitHubCommit>, filename: String) -> Element {
    let Some(latest) = commits.first() else {
        return rsx! {};
    };
    let title = latest
        .commit
        .message
        .lines()
        .next()
        .unwrap_or("")
        .trim();
    let short_sha = latest.sha.get(..7).unwrap_or(&latest.sha);
    let formatted_date = latest
        .commit
        .author
        .date
        .split('T')
        .next()
        .unwrap_or(&latest.commit.author.date);
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
            div { class: "p-4 border-b border-border/60 flex items-start justify-between gap-4",
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-center gap-2 mb-1",
                        icons::GitCommitHorizontalIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        Link {
                            to: Route::CodeRepoCommit {
                                naddr: naddr.clone(),
                                sha: latest.sha.clone(),
                            },
                            class: "font-medium text-sm hover:text-primary hover:underline truncate",
                            "{title}"
                        }
                    }
                    div { class: "flex items-center gap-3 text-xs text-muted-foreground ml-6",
                        if let Some(author) = &latest.author {
                            div { class: "flex items-center gap-1.5",
                                img {
                                    class: "w-4 h-4 rounded-full",
                                    src: "{author.avatar_url}",
                                    alt: "{author.login}",
                                }
                                span { "{author.login}" }
                            }
                        } else {
                            span { "{latest.commit.author.name}" }
                        }
                        span { "{formatted_date}" }
                    }
                }
                Link {
                    to: Route::CodeRepoCommit {
                        naddr,
                        sha: latest.sha.clone(),
                    },
                    class: "px-2 py-1 bg-muted hover:bg-accent rounded-lg text-xs font-mono shrink-0 transition",
                    "{short_sha}"
                }
            }
            div { class: "px-4 py-2 bg-muted/40 text-xs text-muted-foreground flex items-center gap-2",
                icons::ClockIcon { class: "w-3.5 h-3.5".to_string() }
                if commits.len() >= 30 {
                    "30+ commits touching {filename}"
                } else {
                    "{commits.len()} commit(s) touching {filename}"
                }
            }
        }
    }
}

#[component]
fn BlameFileContent(
    naddr: String,
    content: String,
    blame_lines: Vec<BlameLineEntry>,
    filename: String,
) -> Element {
    let lang = Language::detect(&filename);
    let highlighted_all = highlight_code(lang, &content);
    let line_count = highlighted_all.len();
    let truncated = line_count > MAX_BLAME_DISPLAY_LINES;
    let visible_lines = if truncated {
        &highlighted_all[..MAX_BLAME_DISPLAY_LINES]
    } else {
        &highlighted_all[..]
    };
    let has_per_line_blame = !blame_lines.is_empty();

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
            div { class: "px-4 py-2.5 border-b border-border/60 bg-muted/40 flex items-center justify-between",
                div { class: "flex items-center gap-2 text-sm",
                    icons::FileTextIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    span { class: "font-medium font-mono", "{filename}" }
                    if lang != Language::Plain {
                        span { class: "text-xs px-2 py-0.5 rounded-full bg-primary/10 text-primary",
                            "{lang.id()}"
                        }
                    }
                }
                span { class: "text-xs text-muted-foreground tabular-nums", "{line_count} lines" }
            }
            div { class: "overflow-x-auto scrollbar-styled",
                table { class: "w-full text-xs sm:text-sm font-mono border-collapse",
                    tbody {
                        for (i , spans) in visible_lines.iter().enumerate() {
                            {
                                let blame = blame_lines.get(i);
                                let prev_oid = if i > 0 {
                                    blame_lines.get(i - 1).map(|b| b.commit_oid.as_str())
                                } else {
                                    None
                                };
                                let same_as_prev = blame
                                    .zip(prev_oid)
                                    .is_some_and(|(cur, prev)| cur.commit_oid == prev);
                                rsx! {
                                    tr { key: "{i}", class: "hover:bg-muted/30 transition-colors",
                                        if has_per_line_blame {
                                            td { class: "w-56 px-3 py-0.5 text-[11px] font-sans border-r border-border/50 align-top whitespace-nowrap bg-muted/20",
                                                if let Some(entry) = blame {
                                                    if !same_as_prev {
                                                        div { class: "flex items-center gap-1.5 min-w-0",
                                                            if !entry.commit_oid.is_empty() {
                                                                Link {
                                                                    to: Route::CodeRepoCommit {
                                                                        naddr: naddr.clone(),
                                                                        sha: entry.commit_oid.clone(),
                                                                    },
                                                                    class: "font-mono text-primary hover:underline shrink-0",
                                                                    title: "{entry.summary}",
                                                                    "{entry.commit_oid.get(..7).unwrap_or(&entry.commit_oid)}"
                                                                }
                                                            }
                                                            span { class: "truncate text-foreground/80 max-w-[90px]", title: "{entry.author}", "{entry.author}" }
                                                            if entry.timestamp > 0 {
                                                                span { class: "text-muted-foreground ml-auto shrink-0",
                                                                    "{format_time_ago(entry.timestamp)}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        td { class: "w-12 px-3 py-0.5 text-right text-muted-foreground/60 select-none border-r border-border/50 align-top tabular-nums",
                                            "{i + 1}"
                                        }
                                        td { class: "px-4 py-0.5 whitespace-pre text-foreground",
                                            for (j, tok) in spans.iter().enumerate() {
                                                {
                                                    let cls = tok.kind.css_class();
                                                    if !cls.is_empty() {
                                                        rsx! { span { key: "{j}", class: "{cls}", "{tok.text}" } }
                                                    } else {
                                                        rsx! { span { key: "{j}", "{tok.text}" } }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if visible_lines.is_empty() {
                            tr {
                                td {
                                    class: "px-4 py-8 text-center text-muted-foreground",
                                    colspan: if has_per_line_blame { "3" } else { "2" },
                                    "Empty file"
                                }
                            }
                        }
                    }
                }
            }
            if truncated {
                div { class: "px-4 py-3 border-t border-border/60 bg-muted/40 text-center text-xs text-muted-foreground",
                    "Showing first {MAX_BLAME_DISPLAY_LINES} of {line_count} lines."
                }
            }
        }
    }
}

#[component]
fn BlameLoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-4 animate-pulse",
            div { class: "rounded-2xl bg-card border border-border/60 p-4",
                div { class: "h-4 bg-muted rounded w-3/4 mb-3" }
                div { class: "h-3 bg-muted rounded w-32" }
            }
            div { class: "rounded-2xl bg-card border border-border/60 p-4 space-y-2",
                for i in 0..12 {
                    div { key: "{i}", class: "flex gap-4",
                        div { class: "h-4 bg-muted rounded w-8 shrink-0" }
                        div { class: "h-4 bg-muted rounded flex-1" }
                    }
                }
            }
        }
    }
}
