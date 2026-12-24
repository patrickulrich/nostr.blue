//! Repository Detail Page
//!
//! View a single NIP-34 Git repository with README, NIP-34 RepoState (30618) HEAD fast-path,
//! owner Settings tab visibility, contextual AI handoff, and semantic Design System cards.
use crate::components::code::{
    encode_git_ref_param, CloneHelpModal, ContributorsList, ReadmeViewer, RelayDisplay,
    RepoActionBar, RepoHeader, RepoTabNav,
};
use crate::components::icons;
use crate::components::viewers::ViewerHeader;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::{fetch_readme, fetch_repo_state, fetch_repository};
use crate::stores::{auth_store, nostr_client};
use crate::utils::format_relative_time_or;
use crate::utils::nip34::{decode_naddr, RepoState, Repository};
use dioxus::prelude::*;

/// Repository detail page component
#[component]
pub fn CodeRepoViewer(naddr: String) -> Element {
    let mut repo_result = use_signal(|| None::<Result<Repository, String>>);
    let mut loading = use_signal(|| true);
    let mut reload_tick = use_signal(|| 0u32);
    let request_gen = use_stale_guard();
    let naddr_for_render = naddr.clone();
    use_effect(use_reactive((&naddr, &reload_tick), move |(naddr_val, _tick)| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            log::info!("CodeRepo: Waiting for client initialization...");
            return;
        }
        let generation = request_gen.bump();
        repo_result.set(None);
        spawn(async move {
            loading.set(true);
            let result = fetch_repository(&naddr_val).await;
            if request_gen.current() != generation {
                return;
            }
            repo_result.set(Some(result));
            loading.set(false);
        });
    }));
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            ViewerHeader {
                back_to: Some(Route::CodeHome {}),
                title: "Repository".to_string(),
                title_icon: rsx! {
                    icons::CodeBracketIcon { class: "w-5 h-5".to_string() }
                },
            }
            div { class: "max-w-6xl mx-auto px-3 sm:px-4 py-4",
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (*loading.read() && repo_result.read().is_none())
                {
                    LoadingSkeleton {}
                } else {
                    match repo_result.read().as_ref() {
                        Some(Ok(r)) => rsx! {
                            RepoContent { repo: r.clone(), naddr: naddr_for_render.clone() }
                        },
                        Some(Err(e)) => rsx! {
                            ErrorState {
                                message: e.clone(),
                                on_retry: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                            }
                        },
                        None => rsx! {
                            LoadingSkeleton {}
                        },
                    }
                }
            }
            crate::components::code::CodeKeyboardShortcuts {}
        }
    }
}

#[component]
fn RepoContent(repo: Repository, naddr: String) -> Element {
    let is_owner = auth_store::AUTH_STATE
        .read()
        .pubkey
        .as_deref()
        .is_some_and(|pk| pk.eq_ignore_ascii_case(&repo.pubkey));

    // Hydrate NIP-34 Repository State (Kind 30618) for instant default branch & branch count
    let repo_state: Resource<Option<RepoState>> = use_resource(use_reactive(&repo, move |r| async move {
        let Ok(coord) = decode_naddr(&r.naddr) else {
            return None;
        };
        fetch_repo_state(&coord, &r.relays).await.ok().flatten()
    }));

    let default_branch = repo_state
        .read()
        .as_ref()
        .and_then(|s| s.as_ref())
        .and_then(|s| s.head_branch.clone())
        .unwrap_or_else(|| "HEAD".to_string());

    rsx! {
        div { class: "space-y-4",
            div { class: "flex flex-col lg:flex-row lg:items-center justify-between gap-4",
                RepoHeader { repo: repo.clone() }
                div { class: "flex flex-wrap items-center gap-2",
                    {
                        #[cfg(feature = "ai_chat")]
                        {
                            let r_name = repo.display_name().to_string();
                            let r_desc = repo.description.clone().unwrap_or_default();
                            let r_topics = repo.topics.join(", ");
                            let r_clone = repo.clone.first().cloned().unwrap_or_default();
                            let r_naddr = naddr.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                                    onclick: move |_| {
                                        crate::stores::ui::ai_chat_seed_store::open_quick_ai(
                                            crate::stores::ui::ai_chat_seed_store::AiContextPayload {
                                                kind: crate::stores::ui::ai_chat_seed_store::AiContextKind::CodeRepo,
                                                title: r_name.clone(),
                                                subtitle: if r_topics.is_empty() { None } else { Some(r_topics.clone()) },
                                                excerpt: r_desc.clone(),
                                                system_context: format!(
                                                    "NIP-34 Git Repository:\nName: {r_name}\nDescription: {r_desc}\nTopics: {r_topics}\nClone URL: {r_clone}\nNaddr: {r_naddr}"
                                                ),
                                                source_route: Some(Route::CodeRepo { naddr: r_naddr.clone() }),
                                                suggested_prompts: vec![
                                                    crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                                        "Explain project",
                                                        "Give me a quick overview of what this repository does and how to get started.",
                                                    ),
                                                    crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                                        "Contributing guide",
                                                        "How should I contribute via NIP-34 patches or pull requests?",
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
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        {
                            rsx! {}
                        }
                    }
                    RepoActionBar { repo: repo.clone(), naddr: naddr.clone() }
                }
            }
            if let Some(desc) = &repo.description {
                p { class: "text-sm text-muted-foreground leading-relaxed", "{desc}" }
            }
            if let Some(fork_ref) = &repo.fork_of {
                div { class: "flex items-center gap-2 text-xs text-muted-foreground",
                    icons::GitForkIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "Forked from" }
                    code { class: "px-1.5 py-0.5 bg-muted rounded text-xs font-mono",
                        if fork_ref.chars().count() > 16 {
                            "{fork_ref.chars().take(16).collect::<String>()}..."
                        } else {
                            "{fork_ref}"
                        }
                    }
                }
            }
            RepoTabNav {
                naddr: naddr.clone(),
                active_tab: "overview".to_string(),
                issue_count: Some(repo.issue_count),
                pr_count: Some(repo.pr_count),
                is_owner,
            }
            div { class: "pt-2",
                OverviewTab {
                    repo: repo.clone(),
                    naddr: naddr.clone(),
                    default_branch,
                    repo_state: repo_state.read().as_ref().and_then(|s| s.clone()),
                    is_owner,
                }
            }
        }
    }
}

#[component]
fn OverviewTab(
    repo: Repository,
    naddr: String,
    default_branch: String,
    repo_state: Option<RepoState>,
    is_owner: bool,
) -> Element {
    let mut show_clone_modal = use_signal(|| false);
    let readme_ref = if default_branch == "HEAD" {
        None
    } else {
        Some(default_branch.clone())
    };
    let readme_resource: Resource<Result<String, String>> = use_resource(use_reactive(
        (&repo, &readme_ref),
        move |(r, git_ref)| async move { fetch_readme(&r, git_ref.as_deref()).await },
    ));
    use_effect(move || {
        if let Some(Err(e)) = &*readme_resource.read() {
            log::warn!("Failed to fetch readme: {}", e);
        }
    });
    let encoded_branch = encode_git_ref_param(&default_branch);
    let branch_count = repo_state
        .as_ref()
        .map(|s| s.branches.len())
        .unwrap_or(0);
    let tag_count = repo_state.as_ref().map(|s| s.tags.len()).unwrap_or(0);

    rsx! {
        div { class: "flex flex-col lg:flex-row gap-6",
            // Main column
            div { class: "flex-1 min-w-0 space-y-5",
                if !repo.clone.is_empty() {
                    div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 flex flex-col sm:flex-row sm:items-center gap-3",
                        div { class: "flex flex-wrap items-center gap-2 shrink-0",
                            Link {
                                to: Route::CodeRepoTree {
                                    naddr: naddr.clone(),
                                    git_ref: encoded_branch.clone(),
                                    path: vec![],
                                },
                                class: "inline-flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition text-sm font-medium",
                                icons::FolderIcon { class: "w-4 h-4".to_string() }
                                "Browse Files"
                            }
                            if branch_count > 0 || tag_count > 0 {
                                span { class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-xl bg-muted/70 text-xs text-muted-foreground font-mono",
                                    icons::GitBranchIcon { class: "w-3.5 h-3.5".to_string() }
                                    "{default_branch}"
                                    if branch_count > 1 {
                                        span { class: "text-muted-foreground/70", "· {branch_count} branches" }
                                    }
                                    if tag_count > 0 {
                                        span { class: "text-muted-foreground/70", "· {tag_count} tags" }
                                    }
                                }
                            }
                        }
                        div { class: "flex-1 min-w-0 p-2.5 bg-muted/60 rounded-xl border border-border/50",
                            div { class: "flex items-center justify-between mb-1",
                                span { class: "text-[11px] font-medium text-muted-foreground uppercase tracking-wide", "Clone" }
                                button {
                                    r#type: "button",
                                    class: "text-xs font-medium text-primary hover:underline cursor-pointer",
                                    onclick: move |_| show_clone_modal.set(true),
                                    "All URLs & SSH"
                                }
                            }
                            code { class: "text-xs font-mono text-foreground overflow-x-auto scrollbar-styled block whitespace-nowrap",
                                "{repo.clone.first().map(String::as_str).unwrap_or(\"\")}"
                            }
                        }
                    }
                }
                match &*readme_resource.read() {
                    Some(Ok(content)) => rsx! {
                        ReadmeViewer {
                            content: Some(content.clone()),
                            loading: false,
                            repo: Some(repo.clone()),
                            git_ref: default_branch.clone(),
                        }
                    },
                    Some(Err(e)) => rsx! {
                        ReadmeViewer {
                            content: None,
                            loading: false,
                            error: Some(e.clone()),
                            repo: Some(repo.clone()),
                            git_ref: default_branch.clone(),
                        }
                    },
                    None => rsx! {
                        ReadmeViewer { loading: true }
                    },
                }
            }
            // Sidebar
            div { class: "lg:w-72 space-y-4 shrink-0",
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4",
                    ContributorsList {
                        owner: repo.pubkey.clone(),
                        maintainers: repo.maintainers.clone(),
                        issue_count: Some(repo.issue_count),
                        pr_count: Some(repo.pr_count),
                    }
                }
                if !repo.relays.is_empty() {
                    RelayDisplay { relays: repo.relays.clone() }
                }
                if !repo.web.is_empty() {
                    div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4",
                        h3 { class: "text-sm font-semibold text-foreground mb-3", "Links" }
                        div { class: "space-y-2",
                            for url in repo.web.iter().filter(|u| crate::utils::validation::safe_external_href(u).is_some()) {
                                a {
                                    key: "{url}",
                                    href: "{url}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "text-sm text-primary hover:underline flex items-center gap-1.5 max-w-[14rem] truncate",
                                    title: "{url}",
                                    icons::ExternalLinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                    span { class: "truncate", "{url}" }
                                }
                            }
                        }
                    }
                }
                if !repo.topics.is_empty() {
                    div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4",
                        h3 { class: "text-sm font-semibold text-foreground mb-3", "Topics" }
                        div { class: "flex flex-wrap gap-1.5",
                            for topic in repo.topics.iter() {
                                Link {
                                    key: "{topic}",
                                    to: Route::CodeSearch { q: topic.clone() },
                                    class: "px-2.5 py-0.5 rounded-full bg-primary/10 text-primary text-xs font-medium hover:bg-primary/20 transition",
                                    "#{topic}"
                                }
                            }
                        }
                    }
                }
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4",
                    h3 { class: "text-sm font-semibold text-foreground mb-3", "About" }
                    div { class: "text-xs text-muted-foreground space-y-1.5",
                        p { class: "font-mono truncate", title: "{repo.event_id}", "Event: {repo.event_id}" }
                        p {
                            "Published "
                            {format_relative_time_or(repo.created_at, "Unknown")}
                        }
                    }
                }
                crate::components::code::RepoPagesPanel {
                    repo: repo.clone(),
                    naddr: naddr.clone(),
                    is_owner,
                }
            }
        }
        if *show_clone_modal.read() {
            CloneHelpModal {
                clone_urls: repo.clone.clone(),
                naddr: naddr.clone(),
                on_close: move |_| show_clone_modal.set(false),
            }
        }
    }
}

#[component]
fn ErrorState(message: String, on_retry: EventHandler<()>) -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
            div { class: "w-14 h-14 mx-auto rounded-full bg-destructive/10 flex items-center justify-center",
                icons::InfoCircleIcon { class: "w-7 h-7 text-destructive".to_string() }
            }
            h3 { class: "font-semibold text-lg", "Repository Not Found" }
            p { class: "text-muted-foreground text-sm", "{message}" }
            div { class: "flex items-center justify-center gap-3 pt-1",
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-sm font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |_| on_retry.call(()),
                    "Retry"
                }
                Link {
                    to: Route::CodeHome {},
                    class: "px-4 py-2 text-sm font-medium rounded-lg border border-border hover:bg-accent transition",
                    "Back to Code"
                }
            }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-6 animate-pulse",
            div { class: "space-y-3",
                div { class: "h-6 bg-muted rounded w-1/3" }
                div { class: "h-4 bg-muted rounded w-2/3" }
                div { class: "flex gap-4",
                    div { class: "h-4 bg-muted rounded w-16" }
                    div { class: "h-4 bg-muted rounded w-20" }
                    div { class: "h-4 bg-muted rounded w-16" }
                }
            }
            div { class: "h-20 bg-muted rounded-2xl" }
            div { class: "flex gap-4 border-b border-border pb-2",
                div { class: "h-6 bg-muted rounded w-20" }
                div { class: "h-6 bg-muted rounded w-16" }
                div { class: "h-6 bg-muted rounded w-24" }
            }
            div { class: "h-48 bg-muted rounded-2xl" }
        }
    }
}
