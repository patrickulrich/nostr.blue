//! Starred & Watched Repositories Page
//!
//! Shows the user's starred (Kind 7) and watched (NIP-51 Kind 10018) repositories
//! inside `CodeHubShell`.
use crate::components::code::{CodeHubShell, CodeHubTab};
use crate::components::{icons, ApiAuthRequiredState, CodeRepoCard};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::services::git_hosting::stars::{load_user_stars, load_watched_repos_from_relays};
use crate::stores::nostr_client::fetch_events_db_merge;
use crate::stores::{auth_store, code_store, nostr_client};
use crate::utils::nip34::Repository;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
enum StarViewTab {
    Starred,
    Watched,
}

#[component]
pub fn CodeStars() -> Element {
    let mut active_view = use_signal(|| StarViewTab::Starred);
    let mut starred_repos = use_signal(Vec::<Repository>::new);
    let mut watched_repos = use_signal(Vec::<Repository>::new);
    let mut loading = use_signal(|| true);
    let mut search_query = use_signal(String::new);
    let mut star_load_error = use_signal(|| None::<String>);
    let mut refresh_counter = use_signal(|| 0u32);
    let request_id = use_stale_guard();

    use_effect(move || {
        let _counter = *refresh_counter.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
        if !is_authenticated {
            loading.set(false);
            return;
        }
        let current_id = request_id.bump();
        spawn(async move {
            loading.set(true);
            star_load_error.set(None);
            let (stars_res, watches_res) =
                futures::join!(load_user_stars(), load_watched_repos_from_relays());
            if request_id.current() != current_id {
                return;
            }
            if let Err(e) = stars_res {
                log::warn!("Failed to load user stars: {e}");
                star_load_error.set(Some(format!("Failed to load stars: {e}")));
                loading.set(false);
                return;
            }
            if let Err(e) = watches_res {
                log::warn!("Failed to load user watches: {e}");
            }

            let mut all_coords: Vec<String> = code_store::STARRED_REPOS.peek().iter().cloned().collect();
            for coord in code_store::WATCHED_REPOS.peek().iter() {
                if !all_coords.contains(coord) {
                    all_coords.push(coord.clone());
                }
            }
            if !all_coords.is_empty() {
                let authors: std::collections::HashSet<PublicKey> = all_coords
                    .iter()
                    .filter_map(|c| {
                        let parts: Vec<&str> = c.split(':').collect();
                        if parts.len() >= 3 && parts[0] == "30617" {
                            PublicKey::from_hex(parts[1]).ok()
                        } else {
                            None
                        }
                    })
                    .collect();
                if !authors.is_empty() {
                    let filter = Filter::new()
                        .kind(Kind::GitRepoAnnouncement)
                        .authors(authors);
                    match fetch_events_db_merge(filter, Duration::from_secs(15)).await {
                        Ok(events) => {
                            if request_id.current() != current_id {
                                return;
                            }
                            code_store::cache_repo_events(&events);
                        }
                        Err(e) => {
                            log::error!("Failed to fetch starred repo events: {e}");
                            if request_id.current() != current_id {
                                return;
                            }
                            star_load_error
                                .set(Some(format!("Failed to load repository details: {e}")));
                            loading.set(false);
                            return;
                        }
                    }
                }
            }
            if request_id.current() != current_id {
                return;
            }
            starred_repos.set(code_store::get_starred_repos());
            let watched: Vec<Repository> = code_store::WATCHED_REPOS
                .peek()
                .iter()
                .filter_map(|coord| code_store::get_cached_repo(coord))
                .collect();
            watched_repos.set(watched);
            loading.set(false);
        });
    });

    let filtered = use_memo(move || {
        let query = search_query.read().trim().to_lowercase();
        let list = match *active_view.read() {
            StarViewTab::Starred => starred_repos.read().clone(),
            StarViewTab::Watched => watched_repos.read().clone(),
        };
        list.into_iter()
            .filter(|r| {
                if query.is_empty() {
                    return true;
                }
                let name = r.name.as_ref().unwrap_or(&r.id).to_lowercase();
                let desc = r.description.as_deref().unwrap_or_default().to_lowercase();
                name.contains(&query) || desc.contains(&query)
            })
            .collect::<Vec<_>>()
    });

    let auth = auth_store::AUTH_STATE.read();
    if !auth.is_authenticated {
        return rsx! {
            CodeHubShell { active_tab: CodeHubTab::Stars,
                ApiAuthRequiredState {
                    description: Some("Connect with your Nostr identity to view your starred and watched repositories.".to_string()),
                    back_to: Some(crate::route_paths::code_home().into()),
                    back_label: "Back to Code".to_string(),
                }
            }
        };
    }

    let current_view = *active_view.read();
    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Stars,
            on_search_change: Some(EventHandler::new(move |val: String| search_query.set(val))),
            div { class: "space-y-4",
                div { class: "flex items-center justify-between gap-3 flex-wrap",
                    div { class: "flex items-center gap-1.5",
                        button {
                            r#type: "button",
                            class: if current_view == StarViewTab::Starred {
                                "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:bg-accent cursor-pointer"
                            },
                            onclick: move |_| active_view.set(StarViewTab::Starred),
                            icons::StarIcon { class: "w-3.5 h-3.5".to_string() }
                            "Starred ({starred_repos.read().len()})"
                        }
                        button {
                            r#type: "button",
                            class: if current_view == StarViewTab::Watched {
                                "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:bg-accent cursor-pointer"
                            },
                            onclick: move |_| active_view.set(StarViewTab::Watched),
                            icons::EyeIcon { class: "w-3.5 h-3.5".to_string() }
                            "Watched ({watched_repos.read().len()})"
                        }
                    }
                    input {
                        class: "w-full sm:w-64 px-3 py-1.5 bg-muted/60 border border-border/70 rounded-full text-xs focus:outline-hidden focus:ring-2 focus:ring-primary",
                        r#type: "search",
                        placeholder: "Filter repositories...",
                        value: "{search_query}",
                        oninput: move |e| search_query.set(e.value()),
                    }
                }

                if let Some(err) = star_load_error.read().as_ref() {
                    div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-3",
                        p { class: "text-sm text-destructive", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition text-sm cursor-pointer",
                            onclick: move |_| refresh_counter += 1,
                            "Retry"
                        }
                    }
                } else if *loading.read() {
                    LoadingState {}
                } else if filtered().is_empty() {
                    EmptyState {
                        has_search: !search_query.read().is_empty(),
                        is_watched: current_view == StarViewTab::Watched,
                    }
                } else {
                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                        for repo in filtered().iter() {
                            CodeRepoCard { key: "{repo.event_id}", repo: repo.clone() }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn EmptyState(has_search: bool, is_watched: bool) -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-10 text-center space-y-3",
            div { class: "w-16 h-16 mx-auto rounded-full bg-muted flex items-center justify-center",
                if is_watched {
                    icons::EyeIcon { class: "w-8 h-8 text-muted-foreground".to_string() }
                } else {
                    icons::StarIcon { class: "w-8 h-8 text-muted-foreground".to_string() }
                }
            }
            h3 { class: "font-semibold text-lg",
                if has_search {
                    "No matching repositories"
                } else if is_watched {
                    "No Watched Repositories Yet"
                } else {
                    "No Starred Repositories Yet"
                }
            }
            p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                if has_search {
                    "Try adjusting your search filter."
                } else if is_watched {
                    "Watch repositories to sync your NIP-51 Kind 10018 repo bookmark list across clients."
                } else {
                    "Star repositories to keep track of interesting projects (NIP-25 Kind 7)."
                }
            }
            if !has_search {
                Link {
                    to: crate::route_paths::code_explore(),
                    class: "inline-flex items-center gap-2 px-5 py-2.5 bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition text-sm font-medium",
                    icons::CompassIcon { class: "w-4 h-4".to_string() }
                    "Explore Repositories"
                }
            }
        }
    }
}

#[component]
fn LoadingState() -> Element {
    rsx! {
        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
            for i in 0..4 {
                div {
                    key: "{i}",
                    class: "rounded-2xl bg-card border border-border/60 p-4 animate-pulse space-y-3",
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
