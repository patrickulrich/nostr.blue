//! Read-Only NIP-15 Legacy Marketplace Cards & Standalone Address Viewer.
//!
//! Renders legacy NIP-15 stalls (`30017`), products (`30018`), curated
//! marketplaces (`30019`), and auctions (`30020` + `1021`/`1022` bids) strictly
//! read-only: no cart/buy mutations, clean "Legacy NIP-15 · Read-Only" labeling,
//! WoT author cues, and "Message Seller" DM fallback.

use crate::components::icons::{
    ArrowLeftIcon, BookmarkIcon, CalendarDaysIcon, ClockIcon, GlobeIcon, MailIcon,
    ShoppingBagIcon, SpinnerIcon, UsersIcon,
};
use crate::components::WotAuthorCue;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::services::btc_price;
use crate::stores::{dms, nostr_client, profiles, shop_store};
use crate::stores::ui::settings_store;
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use dioxus::router::Navigator;
use nostr::prelude::ToBech32;
use nostrblue_protocol::nip15::{
    parse_auction, parse_marketplace, parse_product, parse_stall, Nip15Auction, Nip15AuctionPhase,
    Nip15AuctionSummary, Nip15Bid, Nip15BidStatus, Nip15Marketplace, Nip15Product, Nip15Stall,
    KIND_AUCTION, KIND_MARKETPLACE, KIND_PRODUCT, KIND_STALL,
};
use nostrblue_protocol::nip99_commerce::{format_market_price, format_sats_exact};

fn merchant_display_name(pubkey: &str) -> String {
    profiles::get_profile_tracked(pubkey)
        .and_then(|p| p.display_name.or(p.name))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(pubkey))
}

fn merchant_npub(pubkey: &str) -> String {
    nostr::key::PublicKey::from_hex(pubkey)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_else(|| pubkey.to_string())
}

fn open_seller_dm(navigator: Navigator, pubkey: String) {
    dms::open_conversation_with(pubkey);
    navigator.push(crate::route_paths::dms());
}

fn auction_phase_badge(phase: Nip15AuctionPhase) -> (&'static str, &'static str) {
    match phase {
        Nip15AuctionPhase::Live => (
            "Live Auction",
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-400 border-emerald-500/30",
        ),
        Nip15AuctionPhase::Upcoming => (
            "Upcoming",
            "bg-amber-500/15 text-amber-700 dark:text-amber-400 border-amber-500/30",
        ),
        Nip15AuctionPhase::Ended => (
            "Ended",
            "bg-muted text-muted-foreground border-border",
        ),
        Nip15AuctionPhase::Unscheduled => (
            "Unscheduled",
            "bg-muted text-muted-foreground border-border",
        ),
    }
}

/// Read-only card for a NIP-15 Stall (kind 30017).
#[component]
pub fn Nip15StallCard(stall: Nip15Stall, #[props(default = false)] compact: bool) -> Element {
    let navigator = use_navigator();
    let seller_name = merchant_display_name(&stall.pubkey);
    let seller_pk = stall.pubkey.clone();
    let stall_naddr = stall.naddr.clone();

    rsx! {
        div { class: "bg-card border border-border/80 rounded-2xl p-4 flex flex-col gap-3 hover:border-primary/40 transition",
            div { class: "flex items-start justify-between gap-2",
                div { class: "min-w-0 flex-1 space-y-1",
                    div { class: "flex flex-wrap items-center gap-1.5",
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold uppercase tracking-wide bg-muted text-muted-foreground border border-border/60",
                            ShoppingBagIcon { class: "w-3 h-3" }
                            "Legacy NIP-15 Stall"
                        }
                        if !stall.currency.is_empty() {
                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-primary/10 text-primary",
                                "{stall.currency}"
                            }
                        }
                    }
                    h3 { class: "font-bold text-base text-foreground truncate", "{stall.name}" }
                    div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                        span { class: "truncate", "by {seller_name}" }
                        WotAuthorCue { author_pubkey: stall.pubkey.clone() }
                    }
                }
            }

            if !compact {
                if let Some(ref desc) = stall.description {
                    if !desc.trim().is_empty() {
                        p { class: "text-xs text-muted-foreground line-clamp-3", "{desc}" }
                    }
                }

                if !stall.shipping.is_empty() {
                    div { class: "space-y-1 pt-2 border-t border-border/60",
                        p { class: "text-[11px] font-semibold text-muted-foreground uppercase tracking-wide",
                            "Shipping Zones ({stall.shipping.len()})"
                        }
                        div { class: "flex flex-wrap gap-1.5",
                            for zone in stall.shipping.iter().take(4) {
                                span {
                                    key: "{zone.id}",
                                    class: "px-2 py-0.5 rounded-lg text-[11px] bg-muted/70 text-foreground/85 border border-border/50",
                                    {
                                        let label = zone
                                            .name
                                            .clone()
                                            .filter(|s| !s.trim().is_empty())
                                            .unwrap_or_else(|| {
                                                if zone.regions.is_empty() {
                                                    "Standard".to_string()
                                                } else {
                                                    zone.regions.join(", ")
                                                }
                                            });
                                        if let Some(cost) = zone.cost {
                                            format!("{label} · {}", format_market_price(cost, &stall.currency))
                                        } else {
                                            label
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "mt-auto pt-2 border-t border-border/60 flex items-center gap-2",
                if !stall_naddr.is_empty() {
                    Link {
                        to: crate::route_paths::shop_legacy_stall(&(stall_naddr)),
                        class: "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                        ShoppingBagIcon { class: "w-3.5 h-3.5" }
                        "Visit Stall"
                    }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                    onclick: move |evt| {
                        evt.stop_propagation();
                        open_seller_dm(navigator, seller_pk.clone());
                    },
                    MailIcon { class: "w-3.5 h-3.5" }
                    "Message Seller"
                }
            }
        }
    }
}

/// Read-only card for a NIP-15 Product (kind 30018).
#[component]
pub fn Nip15ProductCard(product: Nip15Product, #[props(default = false)] compact: bool) -> Element {
    let navigator = use_navigator();
    let seller_name = merchant_display_name(&product.pubkey);
    let seller_pk = product.pubkey.clone();
    let display_currency = settings_store::SETTINGS
        .read()
        .payments
        .display_currency
        .clone();
    let primary_price = format_market_price(product.price, &product.currency);
    let secondary_price =
        btc_price::format_secondary_price(product.price, &product.currency, &display_currency);
    let cover_image = product.images.first().cloned();
    let in_stock = product.is_in_stock();
    let stall_naddr = product.stall_naddr.clone();
    let item_naddr = product.naddr.clone();

    rsx! {
        div { class: "bg-card border border-border/80 rounded-2xl overflow-hidden flex flex-col hover:border-primary/40 transition",
            // Image header
            div { class: "relative aspect-[4/3] bg-muted overflow-hidden",
                if let Some(ref img_url) = cover_image {
                    img {
                        src: "{img_url}",
                        alt: "{product.name}",
                        class: "w-full h-full object-cover",
                        loading: "lazy",
                    }
                } else {
                    div { class: "w-full h-full flex items-center justify-center text-muted-foreground/50",
                        ShoppingBagIcon { class: "w-10 h-10" }
                    }
                }
                div { class: "absolute top-2.5 left-2.5 flex flex-wrap gap-1.5",
                    span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-background/85 backdrop-blur-sm text-foreground border border-border/60",
                        "Legacy NIP-15"
                    }
                    if !in_stock {
                        span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-destructive/90 text-destructive-foreground",
                            {tr("marketplace.out_of_stock")}
                        }
                    }
                }
            }

            div { class: "p-3.5 flex-1 flex flex-col gap-2.5",
                div { class: "space-y-1",
                    if !item_naddr.is_empty() {
                        Link {
                            to: crate::route_paths::address(&(item_naddr)),
                            class: "font-bold text-sm text-foreground hover:text-primary line-clamp-2 transition",
                            "{product.name}"
                        }
                    } else {
                        h3 { class: "font-bold text-sm text-foreground line-clamp-2", "{product.name}" }
                    }
                    div { class: "flex items-baseline flex-wrap gap-x-2 gap-y-0.5",
                        span { class: "text-base font-bold text-foreground", "{primary_price}" }
                        if let Some(ref sec) = secondary_price {
                            span { class: "text-xs text-muted-foreground", "≈ {sec}" }
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                        span { class: "truncate", "{seller_name}" }
                        WotAuthorCue { author_pubkey: product.pubkey.clone() }
                    }
                }

                if !compact {
                    if let Some(ref desc) = product.description {
                        if !desc.trim().is_empty() {
                            p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                        }
                    }
                    if !product.specs.is_empty() {
                        div { class: "flex flex-wrap gap-1",
                            for (k, v) in product.specs.iter().take(3) {
                                span {
                                    key: "{k}:{v}",
                                    class: "px-2 py-0.5 rounded-md text-[11px] bg-muted/70 text-muted-foreground",
                                    "{k}: {v}"
                                }
                            }
                        }
                    }
                }

                div { class: "mt-auto pt-2 border-t border-border/60 flex items-center gap-2",
                    if !stall_naddr.is_empty() {
                        Link {
                            to: crate::route_paths::shop_legacy_stall(&(stall_naddr)),
                            class: "flex-1 inline-flex items-center justify-center gap-1 px-2.5 py-1.5 rounded-xl text-xs font-semibold border border-border hover:bg-accent transition",
                            ShoppingBagIcon { class: "w-3.5 h-3.5" }
                            "Visit Stall"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "flex-1 inline-flex items-center justify-center gap-1 px-2.5 py-1.5 rounded-xl text-xs font-semibold bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                        onclick: move |evt| {
                            evt.stop_propagation();
                            open_seller_dm(navigator, seller_pk.clone());
                        },
                        MailIcon { class: "w-3.5 h-3.5" }
                        "Message Seller"
                    }
                }
            }
        }
    }
}

/// Read-only card for a NIP-15 Curated Marketplace (kind 30019).
#[component]
pub fn Nip15MarketplaceCard(marketplace: Nip15Marketplace) -> Element {
    let curator_name = merchant_display_name(&marketplace.pubkey);
    let m_naddr = marketplace.naddr.clone();

    rsx! {
        div { class: "bg-card border border-border/80 rounded-2xl overflow-hidden flex flex-col hover:border-primary/40 transition",
            if let Some(ref banner) = marketplace.banner {
                div { class: "h-24 bg-muted overflow-hidden",
                    img {
                        src: "{banner}",
                        alt: "{marketplace.name}",
                        class: "w-full h-full object-cover",
                        loading: "lazy",
                    }
                }
            }
            div { class: "p-4 flex-1 flex flex-col gap-3",
                div { class: "flex items-start gap-3",
                    if let Some(ref pic) = marketplace.picture {
                        img {
                            src: "{pic}",
                            alt: "{marketplace.name}",
                            class: "w-11 h-11 rounded-xl object-cover shrink-0 border border-border/60 bg-muted",
                            loading: "lazy",
                        }
                    } else {
                        div { class: "w-11 h-11 rounded-xl bg-primary/12 text-primary flex items-center justify-center shrink-0",
                            GlobeIcon { class: "w-5 h-5" }
                        }
                    }
                    div { class: "min-w-0 flex-1 space-y-0.5",
                        span { class: "inline-block px-2 py-0.5 rounded-full text-[10px] font-semibold uppercase tracking-wide bg-muted text-muted-foreground border border-border/60",
                            "NIP-15 Curated Market"
                        }
                        if !m_naddr.is_empty() {
                            Link {
                                to: crate::route_paths::address(&(m_naddr)),
                                class: "block font-bold text-base text-foreground hover:text-primary truncate transition",
                                "{marketplace.name}"
                            }
                        } else {
                            h3 { class: "font-bold text-base text-foreground truncate", "{marketplace.name}" }
                        }
                        div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                            span { class: "truncate", "Curated by {curator_name}" }
                            WotAuthorCue { author_pubkey: marketplace.pubkey.clone() }
                        }
                    }
                }

                if let Some(ref about) = marketplace.about {
                    if !about.trim().is_empty() {
                        p { class: "text-xs text-muted-foreground line-clamp-3", "{about}" }
                    }
                }

                div { class: "mt-auto pt-2 border-t border-border/60 flex items-center justify-between gap-2 text-xs text-muted-foreground",
                    span { class: "inline-flex items-center gap-1.5",
                        UsersIcon { class: "w-3.5 h-3.5" }
                        "{marketplace.merchants.len()} listed merchants"
                    }
                    if let Some(first_merchant) = marketplace.merchants.first() {
                        Link {
                            to: crate::route_paths::shop_storefront(&(merchant_npub(first_merchant))),
                            class: "text-primary font-medium hover:underline",
                            "View Merchant"
                        }
                    }
                }
            }
        }
    }
}

/// Read-only card for a NIP-15 Auction (kind 30020) with on-demand bid & status summary.
#[component]
pub fn Nip15AuctionCard(
    auction: Nip15Auction,
    #[props(default = false)] auto_load_bids: bool,
) -> Element {
    let navigator = use_navigator();
    let seller_name = merchant_display_name(&auction.pubkey);
    let seller_pk = auction.pubkey.clone();
    let stall_naddr = auction.stall_naddr.clone();
    let auction_naddr = auction.naddr.clone();
    let cover_image = auction.images.first().cloned();

    let mut summary = use_signal(|| None::<Nip15AuctionSummary>);
    let mut loading_bids = use_signal(|| false);
    let guard = use_stale_guard();

    let auction_for_effect = auction.clone();
    use_effect(move || {
        if !auto_load_bids || !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = guard.bump();
        let a = auction_for_effect.clone();
        loading_bids.set(true);
        spawn(async move {
            if let Ok((_bids, _statuses, s)) = shop_store::fetch_legacy_auction_summary(&a).await
                && !guard.is_stale(stamp)
            {
                summary.set(Some(s));
            }
            if !guard.is_stale(stamp) {
                loading_bids.set(false);
            }
        });
    });

    let computed_summary = summary.read().clone().unwrap_or_else(|| {
        nostrblue_protocol::nip15::summarize_auction(
            &auction,
            &[],
            &[],
            crate::platform::timestamp::now_secs(),
        )
    });
    let (phase_label, phase_class) = auction_phase_badge(computed_summary.phase);
    let starting_label = format_market_price(auction.starting_bid, &auction.currency);
    let auction_for_btn = auction.clone();

    rsx! {
        div { class: "bg-card border border-border/80 rounded-2xl overflow-hidden flex flex-col hover:border-primary/40 transition",
            div { class: "relative aspect-[4/3] bg-muted overflow-hidden",
                if let Some(ref img_url) = cover_image {
                    img {
                        src: "{img_url}",
                        alt: "{auction.name}",
                        class: "w-full h-full object-cover",
                        loading: "lazy",
                    }
                } else {
                    div { class: "w-full h-full flex items-center justify-center text-muted-foreground/50",
                        ClockIcon { class: "w-10 h-10" }
                    }
                }
                div { class: "absolute top-2.5 left-2.5 flex flex-wrap gap-1.5",
                    span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-background/85 backdrop-blur-sm text-foreground border border-border/60",
                        "NIP-15 Auction · Read-Only"
                    }
                    span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold border {phase_class}",
                        "{phase_label}"
                    }
                }
            }

            div { class: "p-3.5 flex-1 flex flex-col gap-2.5",
                div { class: "space-y-1",
                    if !auction_naddr.is_empty() {
                        Link {
                            to: crate::route_paths::address(&(auction_naddr)),
                            class: "font-bold text-sm text-foreground hover:text-primary line-clamp-2 transition",
                            "{auction.name}"
                        }
                    } else {
                        h3 { class: "font-bold text-sm text-foreground line-clamp-2", "{auction.name}" }
                    }
                    div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                        span { class: "truncate", "{seller_name}" }
                        WotAuthorCue { author_pubkey: auction.pubkey.clone() }
                    }
                }

                div { class: "rounded-xl bg-muted/50 border border-border/60 p-2.5 text-xs space-y-1",
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground", "Starting bid" }
                        span { class: "font-semibold text-foreground", "{starting_label}" }
                    }
                    if let Some(highest) = computed_summary.highest_confirmed_bid {
                        div { class: "flex items-center justify-between",
                            span { class: "text-muted-foreground", "Confirmed high bid" }
                            span { class: "font-bold text-emerald-600 dark:text-emerald-400",
                                "{format_sats_exact(highest)}"
                            }
                        }
                    } else if let Some(unconf) = computed_summary.highest_unconfirmed_bid {
                        div { class: "flex items-center justify-between",
                            span { class: "text-muted-foreground", "Unconfirmed bid" }
                            span { class: "font-semibold text-amber-600 dark:text-amber-400",
                                "{format_sats_exact(unconf)}"
                            }
                        }
                    }
                    if summary.read().is_some() {
                        div { class: "flex items-center justify-between text-[11px] text-muted-foreground",
                            span { "Recorded bids" }
                            span { "{computed_summary.bid_count}" }
                        }
                    } else {
                        button {
                            r#type: "button",
                            disabled: *loading_bids.read(),
                            class: "w-full mt-1 py-1 px-2 rounded-lg text-[11px] font-medium border border-border hover:bg-accent transition cursor-pointer",
                            onclick: move |evt| {
                                evt.stop_propagation();
                                if *loading_bids.peek() {
                                    return;
                                }
                                let a = auction_for_btn.clone();
                                loading_bids.set(true);
                                spawn(async move {
                                    if let Ok((_b, _st, s)) =
                                        shop_store::fetch_legacy_auction_summary(&a).await
                                    {
                                        summary.set(Some(s));
                                    }
                                    loading_bids.set(false);
                                });
                            },
                            if *loading_bids.read() {
                                "Checking relay bids..."
                            } else {
                                "Load Bid History (Kind 1021/1022)"
                            }
                        }
                    }
                }

                div { class: "mt-auto pt-2 border-t border-border/60 flex items-center gap-2",
                    if !stall_naddr.is_empty() {
                        Link {
                            to: crate::route_paths::shop_legacy_stall(&(stall_naddr)),
                            class: "flex-1 inline-flex items-center justify-center gap-1 px-2.5 py-1.5 rounded-xl text-xs font-semibold border border-border hover:bg-accent transition",
                            ShoppingBagIcon { class: "w-3.5 h-3.5" }
                            "Visit Stall"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "flex-1 inline-flex items-center justify-center gap-1 px-2.5 py-1.5 rounded-xl text-xs font-semibold bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                        onclick: move |evt| {
                            evt.stop_propagation();
                            open_seller_dm(navigator, seller_pk.clone());
                        },
                        MailIcon { class: "w-3.5 h-3.5" }
                        "Message Seller"
                    }
                }
            }
        }
    }
}

/// Parsed standalone read-only NIP-15 payload for `AddressViewer`.
#[derive(Clone, PartialEq)]
enum Nip15ViewerPayload {
    Stall(Nip15Stall),
    Product(Nip15Product),
    Marketplace(Nip15Marketplace),
    Auction {
        auction: Nip15Auction,
        bids: Vec<Nip15Bid>,
        statuses: Vec<Nip15BidStatus>,
        summary: Nip15AuctionSummary,
    },
}

/// Standalone read-only viewer mounted by `AddressViewer` for kinds `30017`–`30020`.
#[component]
pub fn Nip15AddressViewer(naddr: String, kind: u16) -> Element {
    let navigator = use_navigator();
    let mut payload = use_signal(|| None::<Nip15ViewerPayload>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let guard = use_stale_guard();

    use_effect(use_reactive((&naddr, &kind), move |(naddr_str, ev_kind)| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        error.set(None);
        payload.set(None);
        spawn(async move {
            btc_price::ensure_prices_fresh().await;
            let parsed_coord = match crate::utils::nips::nip19::parse_naddr(&naddr_str) {
                Ok(c) => c,
                Err(e) => {
                    if !guard.is_stale(stamp) {
                        error.set(Some(format!("Invalid NIP-15 address: {e}")));
                        loading.set(false);
                    }
                    return;
                }
            };
            match nostr_client::fetch_event_by_coordinate_with_relays(
                ev_kind,
                parsed_coord.pubkey,
                parsed_coord.identifier,
                parsed_coord.relay_hints,
            )
            .await
            {
                Ok(Some(ev)) => {
                    let parsed = match ev_kind {
                        KIND_STALL => parse_stall(&ev).map(Nip15ViewerPayload::Stall),
                        KIND_PRODUCT => parse_product(&ev).map(Nip15ViewerPayload::Product),
                        KIND_MARKETPLACE => {
                            parse_marketplace(&ev).map(Nip15ViewerPayload::Marketplace)
                        }
                        KIND_AUCTION => match parse_auction(&ev) {
                            Ok(auction) => {
                                let (bids, statuses, summary) =
                                    shop_store::fetch_legacy_auction_summary(&auction)
                                        .await
                                        .unwrap_or_else(|_| {
                                            let s = nostrblue_protocol::nip15::summarize_auction(
                                                &auction,
                                                &[],
                                                &[],
                                                crate::platform::timestamp::now_secs(),
                                            );
                                            (Vec::new(), Vec::new(), s)
                                        });
                                Ok(Nip15ViewerPayload::Auction {
                                    auction,
                                    bids,
                                    statuses,
                                    summary,
                                })
                            }
                            Err(e) => Err(e),
                        },
                        _ => Err("Unsupported NIP-15 kind".to_string()),
                    };
                    if !guard.is_stale(stamp) {
                        match parsed {
                            Ok(item) => payload.set(Some(item)),
                            Err(e) => error.set(Some(e)),
                        }
                        loading.set(false);
                    }
                }
                Ok(None) => {
                    if !guard.is_stale(stamp) {
                        error.set(Some("Legacy NIP-15 listing not found on relays.".to_string()));
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if !guard.is_stale(stamp) {
                        error.set(Some(format!("Failed to load NIP-15 listing: {e}")));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    let display_currency = settings_store::SETTINGS
        .read()
        .payments
        .display_currency
        .clone();

    rsx! {
        div { class: "min-h-screen pb-mobile-shell",
            ShopHeader { active_tab: ShopHubTab::Legacy }
            div { class: "max-w-4xl mx-auto px-4 py-6 space-y-5",
                div { class: "flex items-center justify-between gap-3",
                    Link {
                        to: crate::route_paths::shop_legacy(),
                        class: "inline-flex items-center gap-1.5 text-sm font-medium text-muted-foreground hover:text-foreground transition",
                        ArrowLeftIcon { class: "w-4 h-4" }
                        "Legacy NIP-15 Archive"
                    }
                    span { class: "px-2.5 py-1 rounded-full text-xs font-semibold bg-muted text-muted-foreground border border-border",
                        "Read-Only · NIP-15"
                    }
                }

                if *loading.read() {
                    div { class: "flex items-center justify-center py-20 text-muted-foreground gap-2",
                        SpinnerIcon { class: "w-5 h-5 animate-spin" }
                        span { class: "text-sm", "Loading legacy NIP-15 listing..." }
                    }
                } else if let Some(ref err) = *error.read() {
                    div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-3",
                        p { class: "text-sm font-medium text-foreground", "{err}" }
                        Link {
                            to: crate::route_paths::shop_home(),
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-semibold",
                            ShoppingBagIcon { class: "w-4 h-4" }
                            "Browse NIP-99 Marketplace"
                        }
                    }
                } else if let Some(item) = payload.read().clone() {
                    match item {
                        Nip15ViewerPayload::Stall(stall) => rsx! {
                            Nip15StallCard { stall, compact: false }
                        },
                        Nip15ViewerPayload::Marketplace(market) => rsx! {
                            Nip15MarketplaceCard { marketplace: market }
                        },
                        Nip15ViewerPayload::Product(prod) => {
                            let primary = format_market_price(prod.price, &prod.currency);
                            let secondary = btc_price::format_secondary_price(
                                prod.price,
                                &prod.currency,
                                &display_currency,
                            );
                            let seller_name = merchant_display_name(&prod.pubkey);
                            let seller_pk = prod.pubkey.clone();
                            rsx! {
                                div { class: "bg-card border border-border/80 rounded-2xl overflow-hidden",
                                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-6 p-5",
                                        div { class: "space-y-3",
                                            if let Some(cover) = prod.images.first() {
                                                img {
                                                    src: "{cover}",
                                                    alt: "{prod.name}",
                                                    class: "w-full aspect-square object-cover rounded-xl bg-muted border border-border/60",
                                                }
                                            } else {
                                                div { class: "w-full aspect-square rounded-xl bg-muted flex items-center justify-center text-muted-foreground/50",
                                                    ShoppingBagIcon { class: "w-14 h-14" }
                                                }
                                            }
                                            if prod.images.len() > 1 {
                                                div { class: "grid grid-cols-4 gap-2",
                                                    for img_url in prod.images.iter().skip(1).take(4) {
                                                        img {
                                                            key: "{img_url}",
                                                            src: "{img_url}",
                                                            alt: "{prod.name}",
                                                            class: "w-full aspect-square object-cover rounded-lg bg-muted border border-border/60",
                                                            loading: "lazy",
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        div { class: "space-y-4",
                                            div { class: "space-y-1.5",
                                                h1 { class: "text-2xl font-bold text-foreground", "{prod.name}" }
                                                div { class: "flex items-baseline gap-2",
                                                    span { class: "text-2xl font-extrabold text-foreground", "{primary}" }
                                                    if let Some(ref sec) = secondary {
                                                        span { class: "text-sm text-muted-foreground", "≈ {sec}" }
                                                    }
                                                }
                                                div { class: "flex items-center gap-2 text-sm text-muted-foreground pt-1",
                                                    span { "Sold by {seller_name}" }
                                                    WotAuthorCue { author_pubkey: prod.pubkey.clone() }
                                                }
                                            }
                                            if let Some(ref desc) = prod.description {
                                                p { class: "text-sm text-foreground/90 whitespace-pre-wrap leading-relaxed", "{desc}" }
                                            }
                                            if !prod.specs.is_empty() {
                                                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3 space-y-1.5",
                                                    p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                                        "Specifications"
                                                    }
                                                    for (k, v) in prod.specs.iter() {
                                                        div { key: "{k}:{v}", class: "flex justify-between text-xs gap-4",
                                                            span { class: "text-muted-foreground", "{k}" }
                                                            span { class: "font-medium text-foreground text-right", "{v}" }
                                                        }
                                                    }
                                                }
                                            }
                                            if !prod.categories.is_empty() {
                                                div { class: "flex flex-wrap gap-1.5",
                                                    for cat in prod.categories.iter() {
                                                        span { key: "{cat}", class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-xs bg-muted text-muted-foreground",
                                                            BookmarkIcon { class: "w-3 h-3" }
                                                            "{cat}"
                                                        }
                                                    }
                                                }
                                            }
                                            div { class: "pt-3 border-t border-border/60 space-y-2",
                                                p { class: "text-xs text-muted-foreground",
                                                    "Legacy NIP-15 items are displayed read-only. Message the merchant directly over encrypted Nostr DM to inquire."
                                                }
                                                div { class: "flex flex-wrap gap-2",
                                                    button {
                                                        r#type: "button",
                                                        class: "flex-1 inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                        onclick: move |_| open_seller_dm(navigator, seller_pk.clone()),
                                                        MailIcon { class: "w-4 h-4" }
                                                        "Message Seller"
                                                    }
                                                    if !prod.stall_naddr.is_empty() {
                                                        Link {
                                                            to: crate::route_paths::shop_legacy_stall(&(prod.stall_naddr.clone())),
                                                            class: "inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl text-sm font-semibold border border-border hover:bg-accent transition",
                                                            ShoppingBagIcon { class: "w-4 h-4" }
                                                            "Visit Stall"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Nip15ViewerPayload::Auction { auction, bids, statuses, summary } => {
                            let (phase_label, phase_class) = auction_phase_badge(summary.phase);
                            let seller_pk = auction.pubkey.clone();
                            let status_by_bid =
                                nostrblue_protocol::nip15::latest_verified_bid_statuses(
                                    &auction,
                                    &bids,
                                    &statuses,
                                );
                            rsx! {
                                div { class: "space-y-5",
                                    div { class: "bg-card border border-border/80 rounded-2xl p-5 space-y-4",
                                        div { class: "flex flex-wrap items-center justify-between gap-2",
                                            h1 { class: "text-2xl font-bold text-foreground", "{auction.name}" }
                                            span { class: "px-3 py-1 rounded-full text-xs font-semibold border {phase_class}",
                                                "{phase_label}"
                                            }
                                        }
                                        if let Some(cover) = auction.images.first() {
                                            img {
                                                src: "{cover}",
                                                alt: "{auction.name}",
                                                class: "w-full max-h-96 object-cover rounded-xl bg-muted",
                                            }
                                        }
                                        if let Some(ref desc) = auction.description {
                                            p { class: "text-sm text-foreground/90 whitespace-pre-wrap", "{desc}" }
                                        }
                                        div { class: "grid grid-cols-2 sm:grid-cols-3 gap-3 text-sm",
                                            div { class: "rounded-xl bg-muted/50 p-3",
                                                p { class: "text-xs text-muted-foreground", "Starting Bid" }
                                                p { class: "font-bold text-foreground",
                                                    "{format_market_price(auction.starting_bid, &auction.currency)}"
                                                }
                                            }
                                            div { class: "rounded-xl bg-muted/50 p-3",
                                                p { class: "text-xs text-muted-foreground", "Confirmed High" }
                                                p { class: "font-bold text-emerald-600 dark:text-emerald-400",
                                                    if let Some(h) = summary.highest_confirmed_bid {
                                                        "{format_sats_exact(h)}"
                                                    } else {
                                                        "None yet"
                                                    }
                                                }
                                            }
                                            div { class: "rounded-xl bg-muted/50 p-3",
                                                p { class: "text-xs text-muted-foreground", "Total Bids" }
                                                p { class: "font-bold text-foreground", "{summary.bid_count}" }
                                            }
                                        }
                                        div { class: "flex flex-wrap gap-2 pt-2",
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-2 px-4 py-2.5 rounded-xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                onclick: move |_| open_seller_dm(navigator, seller_pk.clone()),
                                                MailIcon { class: "w-4 h-4" }
                                                "Message Merchant"
                                            }
                                            if !auction.stall_naddr.is_empty() {
                                                Link {
                                                    to: crate::route_paths::shop_legacy_stall(&(auction.stall_naddr.clone())),
                                                    class: "inline-flex items-center gap-2 px-4 py-2.5 rounded-xl text-sm font-semibold border border-border hover:bg-accent transition",
                                                    ShoppingBagIcon { class: "w-4 h-4" }
                                                    "Visit Stall"
                                                }
                                            }
                                        }
                                    }

                                    // Read-only bid ledger
                                    div { class: "bg-card border border-border/80 rounded-2xl p-5 space-y-3",
                                        h2 { class: "text-sm font-bold text-foreground flex items-center gap-2",
                                            CalendarDaysIcon { class: "w-4 h-4 text-primary" }
                                            "Auction Bid Log ({bids.len()})"
                                        }
                                        if bids.is_empty() {
                                            p { class: "text-xs text-muted-foreground", "No bids recorded on connected relays." }
                                        } else {
                                            div { class: "divide-y divide-border/60",
                                                for bid in bids.iter().take(25) {
                                                    {
                                                        let st = status_by_bid
                                                            .get(&bid.event_id.to_ascii_lowercase())
                                                            .copied();
                                                        let bidder_name = merchant_display_name(&bid.bidder_pubkey);
                                                        rsx! {
                                                            div { key: "{bid.event_id}", class: "py-2.5 flex items-center justify-between gap-3 text-xs",
                                                                div { class: "flex items-center gap-2 min-w-0",
                                                                    span { class: "font-medium text-foreground truncate", "{bidder_name}" }
                                                                    WotAuthorCue { author_pubkey: bid.bidder_pubkey.clone() }
                                                                }
                                                                div { class: "flex items-center gap-2 shrink-0",
                                                                    if let Some(s) = st {
                                                                        span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-muted text-muted-foreground",
                                                                            "{s.status:?}"
                                                                        }
                                                                    }
                                                                    span { class: "font-bold text-foreground",
                                                                        "{format_sats_exact(bid.amount_sats)}"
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
                            }
                        }
                    }
                }
            }
        }
    }
}
