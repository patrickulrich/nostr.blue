//! Code Snippets Browse Page
//!
//! Browse NIP-C0 snippets (Kind 1337) inside `CodeHubShell` with language chips,
//! `WotTogglePill` + `"Show all"` recovery, and mute/block filtering.
use crate::components::code::{CodeHubShell, CodeHubTab};
use crate::components::{icons, CodeSnippetCard};
use crate::hooks::{use_mute_block_cache, use_nostr_resource_public, NostrResourceState};
use crate::routes::Route;
use crate::services::git_hosting::fetch_recent_snippets;
use crate::stores::social::wot_store;
use dioxus::prelude::*;

const POPULAR_LANGUAGES: &[&str] = &[
    "rust",
    "javascript",
    "typescript",
    "python",
    "go",
    "java",
    "c",
    "cpp",
    "ruby",
    "php",
    "swift",
    "kotlin",
    "bash",
    "sql",
    "html",
    "css",
];

#[component]
pub fn CodeSnippets() -> Element {
    let mut language_filter = use_signal(|| None::<String>);
    let mut search_query = use_signal(String::new);
    let mut wot_only = use_signal(|| false);
    let (_, cached_blocked_users, _) = use_mute_block_cache();
    let snippets = use_nostr_resource_public(move || async move { fetch_recent_snippets(60).await });
    let snippets_state = snippets.state();

    let wot_active = *wot_only.read();
    let blocked = cached_blocked_users.read().clone();

    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Snippets,
            wot_only: Some(wot_active),
            on_toggle_wot: Some(EventHandler::new(move |_| {
                wot_only.with_mut(|v| *v = !*v);
            })),
            on_search_change: Some(EventHandler::new(move |val: String| {
                search_query.set(val);
            })),
            div { class: "space-y-4",
                // Mobile search + language pills
                div { class: "md:hidden relative",
                    icons::SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                    input {
                        class: "w-full pl-9 pr-3 py-2 bg-muted/60 border border-border/70 rounded-full text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                        r#type: "search",
                        placeholder: "Filter snippets...",
                        value: "{search_query}",
                        oninput: move |e| search_query.set(e.value()),
                    }
                }
                div { class: "flex gap-1.5 overflow-x-auto scrollbar-hide pb-1",
                    button {
                        r#type: "button",
                        class: if language_filter.read().is_none() {
                            "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                        } else {
                            "px-3 py-1 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:bg-accent whitespace-nowrap cursor-pointer"
                        },
                        onclick: move |_| language_filter.set(None),
                        "All"
                    }
                    for lang in POPULAR_LANGUAGES.iter() {
                        {
                            let lang_str = (*lang).to_string();
                            let active = language_filter.read().as_deref() == Some(*lang);
                            rsx! {
                                button {
                                    key: "{lang}",
                                    r#type: "button",
                                    class: if active {
                                        "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                                    } else {
                                        "px-3 py-1 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:bg-accent whitespace-nowrap cursor-pointer"
                                    },
                                    onclick: move |_| language_filter.set(Some(lang_str.clone())),
                                    "{lang}"
                                }
                            }
                        }
                    }
                }

                match &*snippets_state.read() {
                    NostrResourceState::Loaded(list) if !list.is_empty() => {
                        let lang_selected = language_filter.read().clone();
                        let search = search_query.read().trim().to_lowercase();
                        let filtered: Vec<_> = list
                            .iter()
                            .filter(|s| {
                                if let Some(ref set) = blocked
                                    && set.contains(&s.pubkey)
                                {
                                    return false;
                                }
                                if wot_active
                                    && wot_store::is_wot_active()
                                    && !wot_store::is_known_or_trusted(&s.pubkey)
                                {
                                    return false;
                                }
                                let lang_ok = match &lang_selected {
                                    None => true,
                                    Some(wanted) => s
                                        .language
                                        .as_ref()
                                        .is_some_and(|l| l.eq_ignore_ascii_case(wanted))
                                        || s.extension
                                            .as_ref()
                                            .is_some_and(|ext| ext.eq_ignore_ascii_case(wanted)),
                                };
                                if !lang_ok {
                                    return false;
                                }
                                if search.is_empty() {
                                    true
                                } else {
                                    s.code.to_lowercase().contains(&search)
                                        || s.name
                                            .as_ref()
                                            .is_some_and(|n| n.to_lowercase().contains(&search))
                                        || s.description
                                            .as_ref()
                                            .is_some_and(|d| d.to_lowercase().contains(&search))
                                }
                            })
                            .cloned()
                            .collect();
                        rsx! {
                            if filtered.is_empty() {
                                div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                                    p { class: "text-sm text-muted-foreground", "No snippets match your current filters." }
                                    div { class: "flex items-center justify-center gap-2",
                                        if wot_active {
                                            button {
                                                r#type: "button",
                                                class: "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                onclick: move |_| wot_only.set(false),
                                                "Show all"
                                            }
                                        }
                                        if language_filter.read().is_some() || !search.is_empty() {
                                            button {
                                                r#type: "button",
                                                class: "px-4 py-1.5 text-xs font-medium rounded-full border border-border hover:bg-accent transition cursor-pointer",
                                                onclick: move |_| {
                                                    language_filter.set(None);
                                                    search_query.set(String::new());
                                                },
                                                "Clear filters"
                                            }
                                        }
                                    }
                                }
                            } else {
                                div { class: "space-y-4",
                                    for snippet in filtered {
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
                    NostrResourceState::Loaded(_) => rsx! { EmptyState {} },
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center text-sm text-destructive",
                            "Error loading snippets: {e}"
                        }
                    },
                    _ => rsx! { LoadingState {} },
                }
            }
        }
    }
}

#[component]
fn EmptyState() -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-10 text-center space-y-4",
            div { class: "w-16 h-16 mx-auto rounded-full bg-muted flex items-center justify-center",
                icons::CodeBracketIcon { class: "w-8 h-8 text-muted-foreground".to_string() }
            }
            h3 { class: "font-semibold text-lg", "No Snippets Yet" }
            p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                "Be the first to share a syntax-highlighted NIP-C0 snippet with the Nostr community."
            }
            Link {
                to: Route::CodeSnippetNew {},
                class: "inline-flex items-center gap-2 px-5 py-2.5 bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition text-sm font-medium",
                icons::PlusIcon { class: "w-4 h-4".to_string() }
                "Create First Snippet"
            }
        }
    }
}

#[component]
fn LoadingState() -> Element {
    rsx! {
        div { class: "space-y-4",
            for i in 0..4 {
                div {
                    key: "{i}",
                    class: "rounded-2xl border border-border/60 bg-card overflow-hidden animate-pulse",
                    div { class: "px-4 py-2.5 bg-muted/50 border-b border-border/60 flex items-center justify-between",
                        div { class: "h-4 bg-muted rounded w-32" }
                        div { class: "h-4 bg-muted rounded-full w-16" }
                    }
                    div { class: "p-4 space-y-2",
                        div { class: "h-3 bg-muted rounded w-full" }
                        div { class: "h-3 bg-muted rounded w-5/6" }
                        div { class: "h-3 bg-muted rounded w-4/6" }
                    }
                }
            }
        }
    }
}
