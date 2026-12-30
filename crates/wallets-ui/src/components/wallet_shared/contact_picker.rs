//! Nostr contact picker for wallet Send flows (follows + cached profiles search)
//! with `UserAvatar`, `WotAuthorCue`, and receivable rail badges (`CLINK`, `LN`, `BCH`).

use dioxus::prelude::*;

use crate::components::icons::{SearchIcon, XIcon};
use crate::components::{UserAvatar, WotAuthorCue};
use crate::stores::profiles::{self, Profile};

/// Resolved contact candidate emitted by [`WalletContactPicker`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletContactCandidate {
    pub pubkey: String,
    pub display_name: String,
    pub picture: Option<String>,
    pub nip05: Option<String>,
    pub lud16: Option<String>,
    pub clink_offer: Option<String>,
    pub bch_address: Option<String>,
}

impl From<Profile> for WalletContactCandidate {
    fn from(p: Profile) -> Self {
        let display_name = p.get_display_name();
        Self {
            pubkey: p.pubkey,
            display_name,
            picture: p.picture,
            nip05: p.nip05,
            lud16: p.lud16,
            clink_offer: p.clink_offer,
            bch_address: p.bch_address,
        }
    }
}

impl WalletContactCandidate {
    /// Returns true if this contact advertises at least one direct payment route.
    pub fn has_any_route(&self) -> bool {
        self.clink_offer.is_some() || self.lud16.is_some() || self.bch_address.is_some()
    }
}

#[component]
pub fn WalletContactPicker(
    on_select: EventHandler<WalletContactCandidate>,
    #[props(default = "Search Nostr contacts by name, NIP-05, or pubkey…".to_string())]
    placeholder: String,
    #[props(default = false)]
    require_btc_route: bool,
) -> Element {
    let mut query = use_signal(String::new);

    let results = use_memo(use_reactive(
        (&require_btc_route,),
        move |(require_btc_route,)| {
            let q = query.read().trim().to_string();
            let mut items: Vec<WalletContactCandidate> = if q.is_empty() {
                // Pull quick suggestions from cached profiles that advertise a payment route.
                profiles::search_cached_profiles("@", 24)
                    .into_iter()
                    .map(WalletContactCandidate::from)
                    .collect()
            } else {
                profiles::search_cached_profiles(&q, 16)
                    .into_iter()
                    .map(WalletContactCandidate::from)
                    .collect()
            };

            if require_btc_route {
                items.retain(|c| c.clink_offer.is_some() || c.lud16.is_some());
            } else if q.is_empty() {
                items.retain(|c| c.has_any_route());
            }
            items.truncate(8);
            items
        },
    ));

    let list = results.read().clone();
    let has_query = !query.read().trim().is_empty();

    rsx! {
        div { class: "space-y-2",
            div { class: "relative flex items-center",
                SearchIcon { class: "w-4 h-4 text-muted-foreground absolute start-3 pointer-events-none".to_string() }
                input {
                    r#type: "text",
                    aria_label: "Search Nostr contacts",
                    placeholder: "{placeholder}",
                    value: "{query}",
                    class: "w-full rounded-xl border border-border bg-background ps-9 pe-8 py-2 text-sm text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40",
                    oninput: move |evt| query.set(evt.value()),
                }
                if has_query {
                    button {
                        r#type: "button",
                        aria_label: "Clear contact search",
                        class: "absolute end-2.5 p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| query.set(String::new()),
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }

            if !list.is_empty() {
                div { class: "rounded-xl border border-border bg-card divide-y divide-border/60 overflow-hidden",
                    for contact in list {
                        {
                            let c_clone = contact.clone();
                            let subtitle = contact
                                .lud16
                                .clone()
                                .or_else(|| contact.nip05.clone())
                                .unwrap_or_else(|| super::truncate_middle(&contact.pubkey, 8, 6));
                            rsx! {
                                button {
                                    key: "{contact.pubkey}",
                                    r#type: "button",
                                    class: "w-full px-3 py-2.5 flex items-center justify-between gap-2.5 text-start hover:bg-accent/60 transition cursor-pointer",
                                    onclick: move |_| {
                                        on_select.call(c_clone.clone());
                                        query.set(String::new());
                                    },
                                    div { class: "flex items-center gap-2.5 min-w-0",
                                        UserAvatar {
                                            picture: contact.picture.clone(),
                                            name: contact.display_name.clone(),
                                            class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                            author_pubkey: Some(contact.pubkey.clone()),
                                        }
                                        div { class: "min-w-0",
                                            div { class: "flex items-center gap-1.5 min-w-0",
                                                span { class: "text-sm font-medium text-foreground truncate",
                                                    "{contact.display_name}"
                                                }
                                                WotAuthorCue { author_pubkey: contact.pubkey.clone() }
                                            }
                                            div { class: "text-xs text-muted-foreground truncate font-mono",
                                                "{subtitle}"
                                            }
                                        }
                                    }
                                    div { class: "flex items-center gap-1 shrink-0",
                                        if contact.clink_offer.is_some() {
                                            span { class: "px-1.5 py-0.5 rounded-md bg-orange-500/12 text-orange-600 dark:text-orange-400 text-[10px] font-semibold",
                                                "CLINK"
                                            }
                                        }
                                        if contact.lud16.is_some() {
                                            span { class: "px-1.5 py-0.5 rounded-md bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-semibold",
                                                "LN"
                                            }
                                        }
                                        if contact.bch_address.is_some() {
                                            span { class: "px-1.5 py-0.5 rounded-md bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                                                "BCH"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if has_query {
                p { class: "text-xs text-muted-foreground px-1",
                    "No matching contacts with payment info found in local profile cache."
                }
            }
        }
    }
}
