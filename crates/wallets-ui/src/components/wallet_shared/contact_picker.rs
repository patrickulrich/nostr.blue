//! Nostr contact picker for wallet Send flows (follows + cached profiles search)
//! with `UserAvatar`, `WotAuthorCue`, and receivable rail badges
//! (`CLINK`, `BOLT12`, `LN`, `NIP-BC`, `BCH`).

use std::collections::HashSet;

use dioxus::prelude::*;
use nostrblue_protocol::CompactSortExt;

use crate::components::icons::{SearchIcon, XIcon};
use crate::components::{UserAvatar, WotAuthorCue};
use crate::stores::profiles::{self, Profile};
use crate::stores::{auth_store, bolt12_store, nostr_client};

/// Resolved contact candidate emitted by [`WalletContactPicker`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletContactCandidate {
    pub pubkey: String,
    pub display_name: String,
    pub picture: Option<String>,
    pub nip05: Option<String>,
    pub lud16: Option<String>,
    pub clink_offer: Option<String>,
    pub bolt12_offer: Option<String>,
    #[cfg(feature = "btc")]
    pub nipbc_address: Option<String>,
    pub bch_address: Option<String>,
}

impl From<Profile> for WalletContactCandidate {
    fn from(p: Profile) -> Self {
        let display_name = p.get_display_name();
        let bolt12_offer = bolt12_store::peek_cached_bolt12_offers(&p.pubkey)
            .and_then(|offers| offers.into_iter().next());
        #[cfg(feature = "btc")]
        let nipbc_address =
            nostrblue_protocol::nips::nip_bc::derive_nostr_taproot_address(&p.pubkey).ok();
        Self {
            pubkey: p.pubkey,
            display_name,
            picture: p.picture,
            nip05: p.nip05,
            lud16: p.lud16,
            clink_offer: p.clink_offer,
            bolt12_offer,
            #[cfg(feature = "btc")]
            nipbc_address,
            bch_address: p.bch_address,
        }
    }
}

impl WalletContactCandidate {
    /// Returns true if this contact advertises an explicit profile/offer payment route
    /// (CLINK, BOLT12, Lightning Address, or BCH address).
    pub fn has_explicit_route(&self) -> bool {
        self.clink_offer.is_some()
            || self.bolt12_offer.is_some()
            || self.lud16.is_some()
            || self.bch_address.is_some()
    }

    /// Returns true if this contact has any BTC-compatible payment route
    /// (CLINK, BOLT12, Lightning Address, or derived NIP-BC Taproot address).
    pub fn has_btc_route(&self) -> bool {
        if self.clink_offer.is_some() || self.bolt12_offer.is_some() || self.lud16.is_some() {
            return true;
        }
        #[cfg(feature = "btc")]
        {
            self.nipbc_address.is_some()
        }
        #[cfg(not(feature = "btc"))]
        {
            false
        }
    }

    /// Returns true if this contact advertises at least one direct payment route.
    pub fn has_any_route(&self) -> bool {
        self.has_explicit_route() || self.has_btc_route()
    }
}

/// Gather default contact suggestions (followed contacts first, then recent cached profiles)
/// without filtering on `"@"`, so BOLT12-only, NIP-BC-only, and BCH-only contacts appear.
fn default_contact_candidates(limit: usize) -> Vec<WalletContactCandidate> {
    let my_pk = auth_store::get_pubkey().map(|s| s.to_ascii_lowercase());
    let mut seen: HashSet<String> = HashSet::new();
    let mut ranked: Vec<(bool, bool, WalletContactCandidate)> = Vec::new();

    let followed_pks: Vec<String> = nostr_client::get_cached_contact_pubkeys();

    for pk in followed_pks {
        let lower = pk.to_ascii_lowercase();
        if my_pk.as_deref() == Some(lower.as_str()) || !seen.insert(lower) {
            continue;
        }
        if let Some(profile) = profiles::get_cached_profile(&pk) {
            let cand = WalletContactCandidate::from(profile);
            let explicit = cand.has_explicit_route();
            ranked.push((true, explicit, cand));
            if ranked.len() >= limit.saturating_mul(2) {
                break;
            }
        }
    }

    if ranked.len() < limit.saturating_mul(2)
        && let Ok(cache) = profiles::PROFILE_CACHE.lock()
    {
        for (_pk, profile) in cache.iter() {
            let lower = profile.pubkey.to_ascii_lowercase();
            if my_pk.as_deref() == Some(lower.as_str()) || !seen.insert(lower) {
                continue;
            }
            let cand = WalletContactCandidate::from(profile.clone());
            let explicit = cand.has_explicit_route();
            let is_followed = nostr_client::is_following_cached(&cand.pubkey);
            ranked.push((is_followed, explicit, cand));
            if ranked.len() >= limit.saturating_mul(3) {
                break;
            }
        }
    }

    ranked.sort_compact_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| {
                a.2.display_name
                    .to_ascii_lowercase()
                    .cmp(&b.2.display_name.to_ascii_lowercase())
            })
            .then_with(|| a.2.pubkey.cmp(&b.2.pubkey))
    });

    ranked.into_iter().take(limit).map(|(_, _, c)| c).collect()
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
            let _contacts_ver = *nostr_client::CONTACTS_VERSION.read();
            let _profiles_ver = *profiles::PROFILE_CACHE_VERSION.read();
            let q = query.read().trim().to_string();
            let mut items: Vec<WalletContactCandidate> = if q.is_empty() {
                default_contact_candidates(24)
            } else {
                profiles::search_cached_profiles(&q, 16)
                    .into_iter()
                    .map(WalletContactCandidate::from)
                    .collect()
            };

            if require_btc_route {
                items.retain(|c| c.has_btc_route());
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
                                .or_else(|| {
                                    contact
                                        .bolt12_offer
                                        .as_deref()
                                        .map(|o| super::truncate_middle(o, 10, 6))
                                })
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
                                    div { class: "flex flex-wrap items-center justify-end gap-1 shrink-0",
                                        if contact.clink_offer.is_some() {
                                            span { class: "px-1.5 py-0.5 rounded-md bg-orange-500/12 text-orange-600 dark:text-orange-400 text-[10px] font-semibold",
                                                "CLINK"
                                            }
                                        }
                                        if contact.bolt12_offer.is_some() {
                                            span { class: "px-1.5 py-0.5 rounded-md bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[10px] font-semibold",
                                                "BOLT12"
                                            }
                                        }
                                        if contact.lud16.is_some() {
                                            span { class: "px-1.5 py-0.5 rounded-md bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-semibold",
                                                "LN"
                                            }
                                        }
                                        {
                                            #[cfg(feature = "btc")]
                                            {
                                                if contact.nipbc_address.is_some() {
                                                    rsx! {
                                                        span { class: "px-1.5 py-0.5 rounded-md bg-muted text-muted-foreground text-[10px] font-semibold",
                                                            "NIP-BC"
                                                        }
                                                    }
                                                } else {
                                                    rsx! {}
                                                }
                                            }
                                            #[cfg(not(feature = "btc"))]
                                            {
                                                rsx! {}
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
