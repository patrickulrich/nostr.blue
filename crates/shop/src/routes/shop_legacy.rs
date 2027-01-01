//! Dedicated Quiet Read-Only NIP-15 Legacy Archive (`/marketplace/legacy` & `/marketplace/legacy/stall/:naddr`).
//!
//! Intentionally separated from primary NIP-99 commerce tabs so legacy stalls,
//! products, auctions, and curated markets can be inspected cleanly on demand
//! without cluttering modern checkout flows.

use crate::components::icons::{
    ArrowLeftIcon, ClockIcon, GlobeIcon, InfoIcon, MailIcon, RefreshIcon, ShoppingBagIcon,
    SpinnerIcon,
};
use crate::components::shop::{
    Nip15AuctionCard, Nip15MarketplaceCard, Nip15ProductCard, Nip15StallCard,
};
use crate::components::WotAuthorCue;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::services::btc_price;
use crate::stores::social::wot_store::{self, TrustVerdict};
use crate::stores::{dms, nostr_client, profiles, shop_store};

fn author_in_wot(pk: &str) -> bool {
    if !wot_store::is_wot_active() {
        return true;
    }
    let verdict = wot_store::get_trust_snapshot(pk).verdict(wot_store::configured_min_score());
    matches!(
        verdict,
        TrustVerdict::SelfUser
            | TrustVerdict::DirectFollow { .. }
            | TrustVerdict::SecondHop { .. }
            | TrustVerdict::Nip85Trusted { .. }
    )
}
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_protocol::nip99_commerce::format_market_price;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LegacyTab {
    Stalls,
    Products,
    Auctions,
    Markets,
}

/// `/marketplace/legacy` — quiet dedicated read-only browse space for NIP-15.
#[component]
pub fn ShopLegacy() -> Element {
    let mut catalog = use_signal(shop_store::Nip15LegacyCatalog::default);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut active_tab = use_signal(|| LegacyTab::Stalls);
    let mut wot_only = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    let refresh_guard = use_stale_guard();
    let guard = use_stale_guard();

    let nonce = refresh_guard.track();
    use_effect(use_reactive((&*nostr_client::CLIENT_INITIALIZED.read(), &nonce), move |(ready, _)| {
        if !ready {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            spawn(async {
                btc_price::ensure_prices_fresh().await;
            });
            match shop_store::fetch_legacy_nip15_catalog(60).await {
                Ok(data) => {
                    if !guard.is_stale(stamp) {
                        catalog.set(data);
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if !guard.is_stale(stamp) {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    let wot_filter = *wot_only.read();
    let q = search_query.read().trim().to_ascii_lowercase();
    let cat = catalog.read();

    let filtered_stalls: Vec<_> = cat
        .stalls
        .iter()
        .filter(|s| !wot_filter || author_in_wot(&s.pubkey))
        .filter(|s| {
            q.is_empty()
                || s.name.to_ascii_lowercase().contains(&q)
                || s.description
                    .as_deref()
                    .is_some_and(|d| d.to_ascii_lowercase().contains(&q))
        })
        .cloned()
        .collect();

    let filtered_products: Vec<_> = cat
        .products
        .iter()
        .filter(|p| !wot_filter || author_in_wot(&p.pubkey))
        .filter(|p| {
            q.is_empty()
                || p.name.to_ascii_lowercase().contains(&q)
                || p.description
                    .as_deref()
                    .is_some_and(|d| d.to_ascii_lowercase().contains(&q))
                || p.categories
                    .iter()
                    .any(|c| c.to_ascii_lowercase().contains(&q))
        })
        .cloned()
        .collect();

    let filtered_auctions: Vec<_> = cat
        .auctions
        .iter()
        .filter(|a| !wot_filter || author_in_wot(&a.pubkey))
        .filter(|a| {
            q.is_empty()
                || a.name.to_ascii_lowercase().contains(&q)
                || a.description
                    .as_deref()
                    .is_some_and(|d| d.to_ascii_lowercase().contains(&q))
        })
        .cloned()
        .collect();

    let filtered_markets: Vec<_> = cat
        .marketplaces
        .iter()
        .filter(|m| !wot_filter || author_in_wot(&m.pubkey))
        .filter(|m| {
            q.is_empty()
                || m.name.to_ascii_lowercase().contains(&q)
                || m.about
                    .as_deref()
                    .is_some_and(|d| d.to_ascii_lowercase().contains(&q))
        })
        .cloned()
        .collect();

    let tab = *active_tab.read();

    rsx! {
        div { class: "min-h-screen pb-mobile-shell",
            ShopHeader {
                active_tab: ShopHubTab::Legacy,
                wot_only: Some(wot_filter),
                on_toggle_wot: move |_| {
                    let next = !*wot_only.peek();
                    wot_only.set(next);
                },
                initial_search: search_query.read().clone(),
                on_search_change: move |val: String| search_query.set(val),
            }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-6",
                // Quiet read-only archive notice
                div { class: "rounded-2xl border border-border/80 bg-muted/35 p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                    div { class: "flex items-start gap-3",
                        div { class: "w-9 h-9 rounded-xl bg-muted flex items-center justify-center shrink-0 text-muted-foreground",
                            InfoIcon { class: "w-4.5 h-4.5" }
                        }
                        div { class: "space-y-0.5",
                            h1 { class: "text-base font-bold text-foreground", "Legacy NIP-15 Archive (Read-Only)" }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Browse classic Nostr NIP-15 stalls (30017), products (30018), curated markets (30019), and auctions (30020). Modern checkout and seller tools live on the main NIP-99 Marketplace."
                            }
                        }
                    }
                    div { class: "flex items-center gap-2 shrink-0",
                        button {
                            r#type: "button",
                            disabled: *loading.read(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                refresh_guard.bump();
                            },
                            RefreshIcon { class: "w-3.5 h-3.5" }
                            {tr("common.refresh")}
                        }
                        Link {
                            to: crate::route_paths::shop_home(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                            ShoppingBagIcon { class: "w-3.5 h-3.5" }
                            "NIP-99 Marketplace"
                        }
                    }
                }

                // Category sub-tabs
                div { class: "flex items-center gap-2 overflow-x-auto scrollbar-none pb-1",
                    button {
                        r#type: "button",
                        class: if tab == LegacyTab::Stalls {
                            "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-semibold bg-foreground text-background transition cursor-pointer shrink-0"
                        } else {
                            "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0"
                        },
                        onclick: move |_| active_tab.set(LegacyTab::Stalls),
                        ShoppingBagIcon { class: "w-3.5 h-3.5" }
                        "Stalls ({filtered_stalls.len()})"
                    }
                    button {
                        r#type: "button",
                        class: if tab == LegacyTab::Products {
                            "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-semibold bg-foreground text-background transition cursor-pointer shrink-0"
                        } else {
                            "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0"
                        },
                        onclick: move |_| active_tab.set(LegacyTab::Products),
                        ShoppingBagIcon { class: "w-3.5 h-3.5" }
                        "Products ({filtered_products.len()})"
                    }
                    button {
                        r#type: "button",
                        class: if tab == LegacyTab::Auctions {
                            "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-semibold bg-foreground text-background transition cursor-pointer shrink-0"
                        } else {
                            "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0"
                        },
                        onclick: move |_| active_tab.set(LegacyTab::Auctions),
                        ClockIcon { class: "w-3.5 h-3.5" }
                        "Auctions ({filtered_auctions.len()})"
                    }
                    button {
                        r#type: "button",
                        class: if tab == LegacyTab::Markets {
                            "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-semibold bg-foreground text-background transition cursor-pointer shrink-0"
                        } else {
                            "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0"
                        },
                        onclick: move |_| active_tab.set(LegacyTab::Markets),
                        GlobeIcon { class: "w-3.5 h-3.5" }
                        "Curated Markets ({filtered_markets.len()})"
                    }
                }

                if *loading.read() {
                    div { class: "flex items-center justify-center py-20 text-muted-foreground gap-2",
                        SpinnerIcon { class: "w-5 h-5 animate-spin" }
                        span { class: "text-sm", "Fetching legacy NIP-15 events from relays..." }
                    }
                } else if let Some(ref err) = *error.read() {
                    div { class: "rounded-2xl border border-destructive/40 bg-destructive/5 p-6 text-center text-sm text-destructive",
                        "{err}"
                    }
                } else {
                    match tab {
                        LegacyTab::Stalls => rsx! {
                            if filtered_stalls.is_empty() {
                                div { class: "rounded-2xl border border-border/70 bg-card p-10 text-center text-sm text-muted-foreground",
                                    "No legacy NIP-15 stalls matched your filters on connected relays."
                                }
                            } else {
                                div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4",
                                    for stall in filtered_stalls.iter() {
                                        Nip15StallCard { key: "{stall.coordinate}", stall: stall.clone() }
                                    }
                                }
                            }
                        },
                        LegacyTab::Products => rsx! {
                            if filtered_products.is_empty() {
                                div { class: "rounded-2xl border border-border/70 bg-card p-10 text-center text-sm text-muted-foreground",
                                    "No legacy NIP-15 products matched your filters on connected relays."
                                }
                            } else {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-4",
                                    for product in filtered_products.iter() {
                                        Nip15ProductCard { key: "{product.coordinate}", product: product.clone() }
                                    }
                                }
                            }
                        },
                        LegacyTab::Auctions => rsx! {
                            if filtered_auctions.is_empty() {
                                div { class: "rounded-2xl border border-border/70 bg-card p-10 text-center text-sm text-muted-foreground",
                                    "No legacy NIP-15 auctions matched your filters on connected relays."
                                }
                            } else {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                    for auction in filtered_auctions.iter() {
                                        Nip15AuctionCard { key: "{auction.coordinate}", auction: auction.clone() }
                                    }
                                }
                            }
                        },
                        LegacyTab::Markets => rsx! {
                            if filtered_markets.is_empty() {
                                div { class: "rounded-2xl border border-border/70 bg-card p-10 text-center text-sm text-muted-foreground",
                                    "No legacy NIP-15 curated marketplaces found on connected relays."
                                }
                            } else {
                                div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                                    for market in filtered_markets.iter() {
                                        Nip15MarketplaceCard { key: "{market.coordinate}", marketplace: market.clone() }
                                    }
                                }
                            }
                        },
                    }
                }
            }
        }
    }
}

/// `/marketplace/legacy/stall/:naddr` — read-only view of a single NIP-15 stall and its items.
#[component]
pub fn ShopLegacyStall(naddr: String) -> Element {
    let navigator = use_navigator();
    let mut bundle = use_signal(|| None::<shop_store::Nip15StallBundle>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let guard = use_stale_guard();

    use_effect(use_reactive((&naddr, &*nostr_client::CLIENT_INITIALIZED.read()), move |(na, ready)| {
        if !ready {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        error.set(None);
        bundle.set(None);
        spawn(async move {
            spawn(async {
                btc_price::ensure_prices_fresh().await;
            });
            match shop_store::fetch_legacy_stall_bundle(&na).await {
                Ok(b) => {
                    if !guard.is_stale(stamp) {
                        bundle.set(b);
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if !guard.is_stale(stamp) {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    rsx! {
        div { class: "min-h-screen pb-mobile-shell",
            ShopHeader { active_tab: ShopHubTab::Legacy }
            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-6",
                Link {
                    to: crate::route_paths::shop_legacy(),
                    class: "inline-flex items-center gap-1.5 text-sm font-medium text-muted-foreground hover:text-foreground transition",
                    ArrowLeftIcon { class: "w-4 h-4" }
                    "Back to Legacy NIP-15 Archive"
                }

                if *loading.read() {
                    div { class: "flex items-center justify-center py-20 text-muted-foreground gap-2",
                        SpinnerIcon { class: "w-5 h-5 animate-spin" }
                        span { class: "text-sm", "Loading legacy stall..." }
                    }
                } else if let Some(ref err) = *error.read() {
                    div { class: "rounded-2xl border border-destructive/40 bg-destructive/5 p-6 text-center text-sm text-destructive",
                        "{err}"
                    }
                } else if let Some(b) = bundle.read().clone() {
                    {
                        let seller_name = profiles::get_profile_tracked(&b.stall.pubkey)
                            .and_then(|p| p.display_name.or(p.name))
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| truncate_pubkey(&b.stall.pubkey));
                        let seller_pk = b.stall.pubkey.clone();
                        rsx! {
                            // Stall hero
                            div { class: "bg-card border border-border/80 rounded-2xl p-6 space-y-4",
                                div { class: "flex flex-col sm:flex-row sm:items-start justify-between gap-4",
                                    div { class: "space-y-1.5",
                                        div { class: "flex flex-wrap items-center gap-2",
                                            span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-xs font-semibold bg-muted text-muted-foreground border border-border",
                                                ShoppingBagIcon { class: "w-3.5 h-3.5" }
                                                "Legacy NIP-15 Stall · Read-Only"
                                            }
                                            if !b.stall.currency.is_empty() {
                                                span { class: "px-2.5 py-0.5 rounded-full text-xs font-semibold bg-primary/10 text-primary",
                                                    "{b.stall.currency}"
                                                }
                                            }
                                        }
                                        h1 { class: "text-2xl font-bold text-foreground", "{b.stall.name}" }
                                        div { class: "flex items-center gap-2 text-sm text-muted-foreground",
                                            span { "Operated by {seller_name}" }
                                            WotAuthorCue { author_pubkey: b.stall.pubkey.clone() }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer shrink-0",
                                        onclick: move |_| {
                                            dms::open_conversation_with(seller_pk.clone());
                                            navigator.push(crate::route_paths::dms());
                                        },
                                        MailIcon { class: "w-4 h-4" }
                                        "Message Merchant"
                                    }
                                }

                                if let Some(ref desc) = b.stall.description {
                                    if !desc.trim().is_empty() {
                                        p { class: "text-sm text-foreground/90 whitespace-pre-wrap", "{desc}" }
                                    }
                                }

                                if !b.stall.shipping.is_empty() {
                                    div { class: "pt-3 border-t border-border/60 space-y-2",
                                        h2 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                            "Declared Shipping Zones"
                                        }
                                        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-2.5",
                                            for zone in b.stall.shipping.iter() {
                                                div { key: "{zone.id}", class: "rounded-xl bg-muted/50 border border-border/60 p-3 text-xs space-y-0.5",
                                                    div { class: "flex items-center justify-between gap-2 font-semibold text-foreground",
                                                        span {
                                                            {
                                                                zone.name
                                                                    .clone()
                                                                    .filter(|s| !s.trim().is_empty())
                                                                    .unwrap_or_else(|| zone.id.clone())
                                                            }
                                                        }
                                                        if let Some(cost) = zone.cost {
                                                            span { "{format_market_price(cost, &b.stall.currency)}" }
                                                        }
                                                    }
                                                    if !zone.regions.is_empty() {
                                                        p { class: "text-muted-foreground", "{zone.regions.join(\", \")}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Products in this stall
                            div { class: "space-y-3",
                                h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                                    ShoppingBagIcon { class: "w-5 h-5 text-primary" }
                                    "Stall Products ({b.products.len()})"
                                }
                                if b.products.is_empty() {
                                    div { class: "rounded-2xl border border-border/70 bg-card p-8 text-center text-sm text-muted-foreground",
                                        "No products found for this stall on connected relays."
                                    }
                                } else {
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-4",
                                        for prod in b.products.iter() {
                                            Nip15ProductCard { key: "{prod.coordinate}", product: prod.clone() }
                                        }
                                    }
                                }
                            }

                            // Auctions in this stall
                            if !b.auctions.is_empty() {
                                div { class: "space-y-3",
                                    h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                                        ClockIcon { class: "w-5 h-5 text-primary" }
                                        "Stall Auctions ({b.auctions.len()})"
                                    }
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                        for auction in b.auctions.iter() {
                                            Nip15AuctionCard {
                                                key: "{auction.coordinate}",
                                                auction: auction.clone(),
                                                auto_load_bids: true,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    div { class: "rounded-2xl border border-border/70 bg-card p-10 text-center space-y-3",
                        p { class: "text-sm font-medium text-foreground", "Stall not found on connected relays." }
                        Link {
                            to: crate::route_paths::shop_legacy(),
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-primary text-primary-foreground text-xs font-semibold",
                            "Back to Legacy Archive"
                        }
                    }
                }
            }
        }
    }
}
