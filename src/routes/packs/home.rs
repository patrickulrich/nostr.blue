//! Starter Packs Home Page
//!
//! Discovery/browse page for Nostr starter packs (kind 39089).
//! Tabs: All Packs, From Following, Packs I'm In, My Packs.

use dioxus::prelude::*;

use crate::components::icons::LayersIcon;
use crate::components::{ClientInitializing, PackCard, PackCardSkeleton};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::packs_store::StarterPack;
use crate::stores::{auth_store, nostr_client, packs_store, profiles};

/// Tab selection
#[derive(Clone, Copy, PartialEq, Debug)]
enum PacksTab {
    All,
    Following,
    ImIn,
    Mine,
}

impl PacksTab {
    fn label(&self) -> &'static str {
        match self {
            PacksTab::All => "All Packs",
            PacksTab::Following => "From Following",
            PacksTab::ImIn => "Packs I'm In",
            PacksTab::Mine => "My Packs",
        }
    }
}

/// Packs home page
#[component]
pub fn PacksHome() -> Element {
    let mut active_tab = use_signal(|| PacksTab::All);
    let mut search_query = use_signal(String::new);
    let mut packs = use_signal(Vec::<StarterPack>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let request_id = use_stale_guard();

    let is_authenticated = auth_store::is_authenticated();

    // Load packs when tab, client, or auth state changes
    use_effect(move || {
        let tab = *active_tab.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let pubkey = auth_store::AUTH_STATE.read().pubkey.clone();

        if !client_initialized {
            return;
        }
        let current_id = request_id.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            let result = match tab {
                PacksTab::All => packs_store::fetch_starter_packs(50).await,
                PacksTab::Following => {
                    if let Some(pk) = &pubkey {
                        match nostr_client::fetch_contacts(pk.clone()).await {
                            Ok(contacts) => {
                                packs_store::fetch_packs_from_following(&contacts, 50).await
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        Ok(Vec::new())
                    }
                }
                PacksTab::ImIn => {
                    if let Some(pk) = &pubkey {
                        packs_store::fetch_packs_containing_pubkey(pk, 50).await
                    } else {
                        Ok(Vec::new())
                    }
                }
                PacksTab::Mine => {
                    if let Some(pk) = &pubkey {
                        packs_store::fetch_packs_by_author(pk, 50).await
                    } else {
                        Ok(Vec::new())
                    }
                }
            };

            if request_id.current() != current_id {
                log::debug!("Discarding stale packs request");
                return;
            }

            match result {
                Ok(fetched) => {
                    // Prefetch author + first 5 member profiles per pack (deduped)
                    let mut pubkeys_to_prefetch = std::collections::HashSet::new();
                    for pack in &fetched {
                        pubkeys_to_prefetch.insert(pack.author_pubkey.clone());
                        for member in pack.members.iter().take(5) {
                            pubkeys_to_prefetch.insert(member.pubkey.clone());
                        }
                    }
                    let pubkeys_vec: Vec<String> = pubkeys_to_prefetch.into_iter().collect();
                    packs.set(fetched);
                    spawn(async move {
                        profiles::prefetch_profiles(pubkeys_vec).await;
                    });
                }
                Err(e) => {
                    log::warn!("Failed to fetch packs: {}", e);
                    error.set(Some(e));
                    packs.set(Vec::new());
                }
            }
            loading.set(false);
        });
    });

    let filter_packs = |items: &[StarterPack], query: &str| -> Vec<StarterPack> {
        if query.is_empty() {
            return items.to_vec();
        }
        let q = query.to_lowercase();
        items
            .iter()
            .filter(|p| {
                p.name.to_lowercase().contains(&q)
                    || p.description
                        .as_ref()
                        .map(|d| d.to_lowercase().contains(&q))
                        .unwrap_or(false)
            })
            .cloned()
            .collect()
    };

    if !*nostr_client::CLIENT_INITIALIZED.read() {
        return rsx! { ClientInitializing {} };
    }

    rsx! {
        div { class: "min-h-screen",
            // Sticky header
            div { class: "sticky top-0 bg-background/95 backdrop-blur z-20 border-b border-border",
                div { class: "flex items-center justify-between px-4 py-3",
                    h1 { class: "text-xl font-bold", "Packs" }
                    if is_authenticated {
                        Link {
                            to: Route::PackNew {},
                            class: "flex items-center gap-2 px-3 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition text-sm font-medium",
                            crate::components::icons::PlusSignAlt2Icon { class: "w-4 h-4".to_string() }
                            "Create"
                        }
                    }
                }
                // Search
                div { class: "px-4 pb-3",
                    input {
                        class: "w-full px-4 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                        r#type: "text",
                        placeholder: "Search packs...",
                        value: "{search_query}",
                        oninput: move |e| search_query.set(e.value()),
                    }
                }
                // Tab pills
                div { class: "flex gap-2 px-4 pb-3 overflow-x-auto",
                    TabButton {
                        label: PacksTab::All.label(),
                        active: *active_tab.read() == PacksTab::All,
                        onclick: move |_| active_tab.set(PacksTab::All),
                    }
                    if is_authenticated {
                        TabButton {
                            label: PacksTab::Following.label(),
                            active: *active_tab.read() == PacksTab::Following,
                            onclick: move |_| active_tab.set(PacksTab::Following),
                        }
                        TabButton {
                            label: PacksTab::ImIn.label(),
                            active: *active_tab.read() == PacksTab::ImIn,
                            onclick: move |_| active_tab.set(PacksTab::ImIn),
                        }
                        TabButton {
                            label: PacksTab::Mine.label(),
                            active: *active_tab.read() == PacksTab::Mine,
                            onclick: move |_| active_tab.set(PacksTab::Mine),
                        }
                    }
                }
            }

            // Content
            div { class: "p-4",
                if *loading.read() {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                        for _ in 0..8 {
                            PackCardSkeleton {}
                        }
                    }
                } else if let Some(e) = error.read().as_ref() {
                    EmptyState { message: format!("Error loading packs: {}", e) }
                } else {
                    {
                        let filtered = filter_packs(&packs.read(), &search_query.read());
                        if filtered.is_empty() {
                            let msg = match *active_tab.read() {
                                PacksTab::All => {
                                    if search_query.read().is_empty() {
                                        "No starter packs found"
                                    } else {
                                        "No packs match your search"
                                    }
                                }
                                PacksTab::Following => "No packs from people you follow",
                                PacksTab::ImIn => "You're not in any packs yet",
                                PacksTab::Mine => "You haven't created any packs",
                            };
                            rsx! { EmptyState { message: msg.to_string() } }
                        } else {
                            rsx! {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                    for pack in filtered {
                                        PackCard { key: "{pack.naddr}", pack }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Tab button component
#[component]
fn TabButton(label: &'static str, active: bool, onclick: EventHandler<MouseEvent>) -> Element {
    rsx! {
        button {
            class: if active {
                "px-4 py-2 rounded-full bg-primary text-primary-foreground font-medium text-sm whitespace-nowrap"
            } else {
                "px-4 py-2 rounded-full hover:bg-accent font-medium text-sm whitespace-nowrap"
            },
            onclick,
            "{label}"
        }
    }
}

/// Empty state
#[component]
fn EmptyState(message: String) -> Element {
    rsx! {
        div { class: "flex flex-col items-center justify-center py-16 text-center gap-3",
            div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center",
                LayersIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
            }
            p { class: "text-sm text-muted-foreground", "{message}" }
        }
    }
}
