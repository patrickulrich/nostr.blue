//! Starter Packs Home Page
//!
//! Discovery/browse page for Nostr starter packs (kind 39089).
//! Tabs: All Packs, From Following, Packs I'm In, My Packs.

use dioxus::prelude::*;

use crate::components::icons::{LayersIcon, SearchIcon, XIcon};
use crate::components::{
    ClientInitializing, PackCard, PackCardSkeleton, PublishQueueIndicator, WotTogglePill,
};
use crate::routes::MobileMenuAvatarTrigger;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::stores::packs_store::StarterPack;
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client, packs_store, profiles, relay};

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
    let mut wot_only = use_signal(|| false);
    let mut packs = use_signal(Vec::<StarterPack>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let request_id = use_stale_guard();

    let is_authenticated = auth_store::is_authenticated();

    // Load packs when tab, client, or auth/relay readiness changes
    use_effect(move || {
        let tab = *active_tab.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *relay::USER_RELAYS_APPLIED.read();
        let pubkey = auth_store::AUTH_STATE.read().pubkey.clone();

        if !client_initialized {
            return;
        }
        if tab != PacksTab::All && has_signer && !user_relays_applied {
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

    let apply_wot = *active_tab.read() == PacksTab::All && *wot_only.read() && wot_store::is_wot_active();
    let show_wot_cue = *active_tab.read() == PacksTab::All;

    let filter_packs = |items: &[StarterPack], query: &str, filter_wot: bool| -> Vec<StarterPack> {
        let q = query.trim().to_lowercase();
        items
            .iter()
            .filter(|p| {
                if filter_wot && !wot_store::is_known_or_trusted(&p.author_pubkey) {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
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
            // Sticky frosted 52px header
            div { class: "sticky top-0 pt-safe-top lg:pt-0 bg-background/85 backdrop-blur-xl z-20 border-b border-border",
                div { class: "flex items-center justify-between gap-2 px-4 h-[52px]",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-7 h-7 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center shrink-0",
                            LayersIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold text-foreground truncate", "Packs" }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if *active_tab.read() == PacksTab::All {
                            WotTogglePill {
                                active: *wot_only.read(),
                                compact: true,
                                on_toggle: move |_| {
                                    let cur = *wot_only.peek();
                                    wot_only.set(!cur);
                                },
                            }
                        }
                        PublishQueueIndicator {}
                    }
                }
                // Search
                div { class: "px-4 pb-2.5",
                    div { class: "relative",
                        SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3.5 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                        input {
                            class: "w-full pl-9 pr-8 py-2 bg-muted/70 border border-border rounded-full text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            r#type: "text",
                            placeholder: "Search starter packs...",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                        }
                        if !search_query.read().is_empty() {
                            button {
                                r#type: "button",
                                aria_label: "Clear search",
                                class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| search_query.set(String::new()),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }
                // Tab pills
                div { class: "flex gap-1.5 px-4 pb-2.5 overflow-x-auto scrollbar-hide",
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
                    EmptyState { message: format!("Error loading packs: {}", e), show_wot_reset: false, on_reset_wot: move |_| {} }
                } else {
                    {
                        let filtered = filter_packs(&packs.read(), &search_query.read(), apply_wot);
                        let wot_hid_all = apply_wot && filtered.is_empty() && !packs.read().is_empty();
                        if filtered.is_empty() {
                            let msg = if wot_hid_all {
                                "No packs from your Web of Trust match this view"
                            } else {
                                match *active_tab.read() {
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
                                }
                            };
                            rsx! {
                                EmptyState {
                                    message: msg.to_string(),
                                    show_wot_reset: wot_hid_all,
                                    on_reset_wot: move |_| wot_only.set(false),
                                }
                            }
                        } else {
                            rsx! {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                    for pack in filtered {
                                        PackCard { key: "{pack.naddr}", pack, show_wot_cue }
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
            r#type: "button",
            class: if active {
                "px-3.5 py-1.5 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 font-semibold text-xs sm:text-sm whitespace-nowrap transition cursor-pointer"
            } else {
                "px-3.5 py-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent font-medium text-xs sm:text-sm whitespace-nowrap transition cursor-pointer"
            },
            onclick,
            "{label}"
        }
    }
}

/// Empty state
#[component]
fn EmptyState(
    message: String,
    show_wot_reset: bool,
    on_reset_wot: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "flex flex-col items-center justify-center py-16 text-center gap-3",
            div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center",
                LayersIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
            }
            p { class: "text-sm text-muted-foreground", "{message}" }
            if show_wot_reset {
                button {
                    r#type: "button",
                    class: "px-4 py-1.5 rounded-full bg-blue-500/12 hover:bg-blue-500/20 text-blue-600 dark:text-blue-400 text-xs font-semibold transition cursor-pointer",
                    onclick: move |_| on_reset_wot.call(()),
                    "Show all packs"
                }
            }
        }
    }
}
