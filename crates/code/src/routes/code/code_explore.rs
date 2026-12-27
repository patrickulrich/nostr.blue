//! Code Explore Page
//!
//! Discover repositories and code snippets across Nostr with `CodeHubShell`,
//! `WotTogglePill` + 1-tap `"Show all"` recovery, and mute/block filtering.
use crate::components::code::{CodeHubShell, CodeHubTab};
use crate::components::{icons, CodeRepoCard, CodeSnippetCard};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::services::git_hosting::{fetch_recent_repositories, fetch_recent_snippets};
use crate::stores::nostr_client;
use crate::stores::social::wot_store;
use crate::utils::nip34::{DisplaySnippet, Repository};
use dioxus::prelude::*;

#[derive(Clone, Copy, PartialEq)]
enum ExploreFilter {
    All,
    Repositories,
    Snippets,
}

#[component]
pub fn CodeExplore() -> Element {
    let mut filter = use_signal(|| ExploreFilter::All);
    let mut wot_only = use_signal(|| false);
    let mut repos = use_signal(|| None::<Result<Vec<Repository>, String>>);
    let mut snippets = use_signal(|| None::<Result<Vec<DisplaySnippet>, String>>);
    let mut reload_tick = use_signal(|| 0u32);
    let (_, cached_blocked_users, _) = use_mute_block_cache();
    let stale_gen = use_stale_guard();

    use_effect(use_reactive(&reload_tick, move |_tick| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let current_gen = stale_gen.bump();
        repos.set(None);
        snippets.set(None);
        spawn(async move {
            let (repos_res, snippets_res) = futures::join!(
                fetch_recent_repositories(50, None),
                fetch_recent_snippets(50),
            );
            if stale_gen.current() != current_gen {
                return;
            }
            repos.set(Some(repos_res));
            snippets.set(Some(snippets_res));
        });
    }));

    let wot_active = *wot_only.read();
    let blocked = cached_blocked_users.read().clone();
    let is_visible_author = move |pubkey: &str| -> bool {
        if let Some(ref set) = blocked
            && set.contains(pubkey)
        {
            return false;
        }
        !(wot_active && wot_store::is_wot_active() && !wot_store::is_known_or_trusted(pubkey))
    };

    let current_filter = *filter.read();
    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Explore,
            wot_only: Some(wot_active),
            on_toggle_wot: Some(EventHandler::new(move |_| {
                wot_only.with_mut(|v| *v = !*v);
            })),
            div { class: "space-y-6",
                // Category pill filter
                div { class: "flex items-center gap-2 overflow-x-auto scrollbar-hide",
                    ExploreChip {
                        label: "All",
                        active: current_filter == ExploreFilter::All,
                        onclick: move |_| filter.set(ExploreFilter::All),
                    }
                    ExploreChip {
                        label: "Repositories",
                        active: current_filter == ExploreFilter::Repositories,
                        onclick: move |_| filter.set(ExploreFilter::Repositories),
                    }
                    ExploreChip {
                        label: "Snippets",
                        active: current_filter == ExploreFilter::Snippets,
                        onclick: move |_| filter.set(ExploreFilter::Snippets),
                    }
                }

                // Intro banner
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 flex items-start gap-3",
                    div { class: "w-10 h-10 rounded-xl bg-primary/10 text-primary flex items-center justify-center shrink-0",
                        icons::CompassIcon { class: "w-5 h-5".to_string() }
                    }
                    div {
                        h2 { class: "font-semibold text-base text-foreground", "Discover Code on Nostr" }
                        p { class: "text-sm text-muted-foreground mt-0.5",
                            "Browse decentralized NIP-34 repositories and NIP-C0 snippets published by developers across relays."
                        }
                    }
                }

                // Repositories section
                if matches!(current_filter, ExploreFilter::All | ExploreFilter::Repositories) {
                    div { class: "space-y-3",
                        div { class: "flex items-center justify-between",
                            h3 { class: "font-semibold text-foreground", "Recent Repositories" }
                            Link {
                                to: crate::route_paths::code_repositories(),
                                class: "text-xs font-medium text-primary hover:underline",
                                "My Repositories"
                            }
                        }
                        match &*repos.read() {
                            Some(Ok(list)) => {
                                let limit = if current_filter == ExploreFilter::All { 8 } else { list.len() };
                                let visible: Vec<Repository> = list
                                    .iter()
                                    .filter(|r| is_visible_author(&r.pubkey))
                                    .take(limit)
                                    .cloned()
                                    .collect();
                                if visible.is_empty() && !list.is_empty() && wot_active {
                                    rsx! {
                                        WotEmptyRecovery {
                                            noun: "repositories",
                                            on_show_all: move |_| wot_only.set(false),
                                        }
                                    }
                                } else if visible.is_empty() {
                                    rsx! {
                                        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                                            icons::GitBranchIcon { class: "w-8 h-8 text-muted-foreground mx-auto".to_string() }
                                            h4 { class: "font-semibold text-base", "No repositories found" }
                                            p { class: "text-sm text-muted-foreground", "Import an existing repository or announce a new one using the + menu." }
                                            Link {
                                                to: crate::route_paths::code_import(),
                                                class: "inline-flex items-center gap-1.5 px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition",
                                                icons::DownloadIcon { class: "w-4 h-4".to_string() }
                                                "Import Repository"
                                            }
                                        }
                                    }
                                } else {
                                    rsx! {
                                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                                            for repo in visible {
                                                CodeRepoCard {
                                                    key: "{repo.event_id}",
                                                    repo,
                                                    show_wot_cue: true,
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Some(Err(e)) => rsx! {
                                ErrorRetryCard {
                                    message: e.clone(),
                                    on_retry: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                                }
                            },
                            None => rsx! { SkeletonCards { count: 4 } },
                        }
                    }
                }

                // Snippets section
                if matches!(current_filter, ExploreFilter::All | ExploreFilter::Snippets) {
                    div { class: "space-y-3",
                        div { class: "flex items-center justify-between",
                            h3 { class: "font-semibold text-foreground", "Recent Snippets" }
                            Link {
                                to: crate::route_paths::code_snippets(),
                                class: "text-xs font-medium text-primary hover:underline",
                                "Browse all snippets"
                            }
                        }
                        match &*snippets.read() {
                            Some(Ok(list)) => {
                                let limit = if current_filter == ExploreFilter::All { 6 } else { list.len() };
                                let visible: Vec<DisplaySnippet> = list
                                    .iter()
                                    .filter(|s| is_visible_author(&s.pubkey))
                                    .take(limit)
                                    .cloned()
                                    .collect();
                                if visible.is_empty() && !list.is_empty() && wot_active {
                                    rsx! {
                                        WotEmptyRecovery {
                                            noun: "snippets",
                                            on_show_all: move |_| wot_only.set(false),
                                        }
                                    }
                                } else if visible.is_empty() {
                                    rsx! {
                                        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-2",
                                            icons::CodeBracketIcon { class: "w-8 h-8 text-muted-foreground mx-auto".to_string() }
                                            h4 { class: "font-semibold text-base", "No snippets yet" }
                                            p { class: "text-sm text-muted-foreground", "Share your first NIP-C0 snippet using the + launcher." }
                                        }
                                    }
                                } else {
                                    rsx! {
                                        div { class: "space-y-4",
                                            for snippet in visible {
                                                CodeSnippetCard {
                                                    key: "{snippet.event_id}",
                                                    snippet,
                                                    show_wot_cue: true,
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Some(Err(e)) => rsx! {
                                ErrorRetryCard {
                                    message: e.clone(),
                                    on_retry: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                                }
                            },
                            None => rsx! { SkeletonCards { count: 3 } },
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ExploreChip(label: &'static str, active: bool, onclick: EventHandler<MouseEvent>) -> Element {
    let class = if active {
        "px-3.5 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground shrink-0 cursor-pointer transition"
    } else {
        "px-3.5 py-1.5 text-xs font-medium rounded-full bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 cursor-pointer transition"
    };
    rsx! {
        button {
            r#type: "button",
            class: "{class}",
            aria_pressed: "{active}",
            onclick: move |e| onclick.call(e),
            "{label}"
        }
    }
}

#[component]
fn WotEmptyRecovery(noun: &'static str, on_show_all: EventHandler<()>) -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-6 text-center space-y-3",
            icons::ShieldIcon { class: "w-7 h-7 text-emerald-500 mx-auto".to_string() }
            p { class: "text-sm font-medium text-foreground",
                "No {noun} from your Web of Trust in this batch."
            }
            button {
                r#type: "button",
                class: "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                onclick: move |_| on_show_all.call(()),
                "Show all"
            }
        }
    }
}

#[component]
fn ErrorRetryCard(message: String, on_retry: EventHandler<()>) -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-6 text-center space-y-3",
            p { class: "text-sm text-destructive", "{message}" }
            button {
                r#type: "button",
                class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                onclick: move |_| on_retry.call(()),
                "Retry"
            }
        }
    }
}

#[component]
fn SkeletonCards(count: usize) -> Element {
    rsx! {
        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
            for i in 0..count {
                div {
                    key: "{i}",
                    class: "p-4 rounded-2xl bg-card border border-border/60 animate-pulse space-y-3",
                    div { class: "flex items-start gap-3",
                        div { class: "w-10 h-10 rounded-xl bg-muted" }
                        div { class: "flex-1 space-y-2",
                            div { class: "h-4 bg-muted rounded w-1/3" }
                            div { class: "h-3 bg-muted rounded w-1/4" }
                        }
                    }
                    div { class: "h-3 bg-muted rounded w-2/3" }
                }
            }
        }
    }
}
