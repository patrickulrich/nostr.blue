//! Editorial Marketplace Hub (`/marketplace`).
//!
//! Combines:
//! - 52px frosted two-row `ShopHeader` (`WotTogglePill`, Geohash "Near Me",
//!   inline search, slide-over `CartSheet`, overflow menu)
//! - Marketplace Pulse bar (trust lens indicator, secondary display currency switcher)
//! - Live & Upcoming Event Markets Spotlight rail (auto-shown when events exist)
//! - Featured & Trusted Merchants rail (WoT & Brainstorm ranked, linking to `/marketplace/store/:npub`)
//! - Quick category chips + dynamic faceted `FilterSheet` (`crates/ui::Sheet`)
//! - Round-robin merchant-diverse `ProductFamilyGroup` editorial grid
//! - Curated Collections rail

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    CalendarDaysIcon, CloseIcon, FilterIcon, MapPinIcon, RefreshIcon, ShoppingBagIcon,
    WalletIcon,
};
use crate::components::shop::{ProductCard, ProductCardSkeleton};
use crate::components::{ResilientImage, Sheet, SheetContent, SheetSide, WotAuthorCue};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::services::btc_price;
use crate::stores::social::wot_store::{self, TrustVerdict};
use crate::stores::{nostr_client, profiles, settings_store, shop_store};
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::{Product, ProductFormat};
use dioxus::prelude::*;
use nostr::prelude::ToBech32;
use std::collections::HashMap;

const QUICK_CURRENCIES: &[&str] = &["USD", "EUR", "GBP", "CAD", "JPY", "BRL"];

fn is_wot_trusted(pk: &str) -> bool {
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

#[component]
pub fn ShopHome() -> Element {
    let mut products = use_signal(Vec::<Product>::new);
    let mut trusted_snapshot = use_signal(shop_store::TrustedMerchantsSnapshot::default);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| Option::<String>::None);

    // Interactive filter & sort state
    let mut search_query = use_signal(String::new);
    let mut selected_category = use_signal(|| Option::<String>::None);
    let mut selected_format = use_signal(|| Option::<ProductFormat>::None);
    let mut selected_condition = use_signal(|| Option::<String>::None);
    let mut in_stock_only = use_signal(|| false);
    let mut reviewed_only = use_signal(|| false);
    let mut min_price_input = use_signal(String::new);
    let mut max_price_input = use_signal(String::new);
    let mut wot_only = use_signal(|| false);
    let mut geohash_filter = use_signal(|| Option::<(String, String)>::None);
    let mut geohash_precision = use_signal(|| 4usize);
    let mut sort_by = use_signal(|| shop_store::ProductSortBy::FreshDiverse);
    let mut filter_sheet_open = use_signal(|| false);
    let refresh_guard = use_stale_guard();
    let load_guard = use_stale_guard();

    // Hydrate FX rates, shop DB/cart, products, WoT trusted merchants, Event Markets, and Collections.
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    let nonce_val = refresh_guard.track();
    use_effect(use_reactive((&client_ready, &nonce_val), move |(ready, _)| {
        if !ready {
            return;
        }
        let stamp = load_guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            let _ = shop_store::init_shop_store().await;
            spawn(async {
                btc_price::ensure_prices_fresh().await;
            });

            // Phase 1: Instant paint from local DB cache before network completes.
            if let Ok(cached) = shop_store::query_products_db_cache().await
                && !cached.is_empty()
                && load_guard.current() == stamp
            {
                products.set(cached);
                loading.set(false);
            }

            // Warm Event Markets and Collections in background without blocking products.
            spawn(async {
                let _ = shop_store::fetch_event_markets().await;
            });
            spawn(async {
                let _ = shop_store::fetch_all_collections(40).await;
            });

            let (prod_res, trust_res) = futures::join!(
                shop_store::fetch_all_products(),
                shop_store::fetch_trusted_merchants(None, 60, false)
            );
            if load_guard.current() != stamp {
                return;
            }
            match prod_res {
                Ok(list) => {
                    let mut pks: Vec<String> = list.iter().map(|p| p.pubkey.clone()).collect();
                    pks.sort();
                    pks.dedup();
                    let prefetch: Vec<String> = pks.into_iter().take(48).collect();
                    spawn(async move {
                        let _ = profiles::fetch_profiles_batch(prefetch).await;
                    });
                    products.set(list);
                }
                Err(e) => error.set(Some(e)),
            }
            if let Ok(snap) = trust_res {
                trusted_snapshot.set(snap);
            }
            loading.set(false);
        });
    }));

    let all_products = products.read();
    let facets = shop_store::compute_catalog_facets(&all_products);

    let filter_state = shop_store::ShopFilterState {
        category: selected_category.read().clone(),
        min_price_sats: min_price_input.read().trim().parse::<u64>().ok(),
        max_price_sats: max_price_input.read().trim().parse::<u64>().ok(),
        format: *selected_format.read(),
        visibility: None,
        merchant_pubkey: None,
        collection: None,
        search_query: {
            let q = search_query.read().trim().to_string();
            (!q.is_empty()).then_some(q)
        },
        in_stock_only: *in_stock_only.read(),
        condition: selected_condition.read().clone(),
        geohash_prefix: geohash_filter.read().as_ref().map(|(g, _)| g.clone()),
        geohash_precision: *geohash_precision.read(),
        wot_only: *wot_only.read(),
        reviewed_only: *reviewed_only.read(),
    };
    let active_filter_count = filter_state.active_filter_count();

    let filtered_families = {
        let mut filtered = shop_store::filter_products_with_wot(
            &all_products,
            &filter_state,
            Some(is_wot_trusted),
        );
        let ranks = &trusted_snapshot.read().rank_by_pubkey;
        shop_store::sort_products_with_trust(&mut filtered, *sort_by.read(), ranks);
        shop_store::group_products_into_families(filtered)
    };

    // Featured & Trusted Merchants Strip (top 8 merchants with imagery)
    let featured_merchants: Vec<(String, String, usize, Vec<String>)> = {
        let ranks = &trusted_snapshot.read().rank_by_pubkey;
        let mut by_m: HashMap<String, Vec<&Product>> = HashMap::new();
        for p in all_products.iter().filter(|p| p.is_visible()) {
            if *wot_only.read() && !is_wot_trusted(&p.pubkey) {
                continue;
            }
            by_m.entry(p.pubkey.clone()).or_default().push(p);
        }
        let mut list: Vec<(String, String, usize, Vec<String>, bool, usize)> = by_m
            .into_iter()
            .filter_map(|(pk, items)| {
                let imgs: Vec<String> = items
                    .iter()
                    .filter_map(|p| p.images.first().map(|i| i.url.clone()))
                    .take(3)
                    .collect();
                if imgs.is_empty() {
                    return None;
                }
                let npub = nostr::key::PublicKey::from_hex(&pk)
                    .ok()
                    .and_then(|k| k.to_bech32().ok())
                    .unwrap_or_else(|| pk.clone());
                let rank = ranks
                    .get(&pk.to_ascii_lowercase())
                    .copied()
                    .unwrap_or(usize::MAX);
                Some((pk.clone(), npub, items.len(), imgs, is_wot_trusted(&pk), rank))
            })
            .collect();
        list.sort_by(|a, b| {
            b.4.cmp(&a.4)
                .then_with(|| a.5.cmp(&b.5))
                .then_with(|| b.2.cmp(&a.2))
        });
        list.into_iter()
            .take(8)
            .map(|(pk, npub, cnt, imgs, _, _)| (pk, npub, cnt, imgs))
            .collect()
    };

    let now = crate::platform::timestamp::now_secs();
    let spotlight_events: Vec<shop_store::EventMarketBundle> = shop_store::EVENT_MARKETS
        .read()
        .iter()
        .filter(|b| b.is_live(now) || b.is_upcoming(now))
        .take(6)
        .cloned()
        .collect();

    let spotlight_collections = shop_store::ALL_COLLECTIONS
        .read()
        .iter()
        .filter(|c| !c.products.is_empty())
        .take(6)
        .cloned()
        .collect::<Vec<_>>();

    let display_currency = settings_store::SETTINGS
        .read()
        .payments
        .display_currency
        .clone();
    let payments_enabled = settings_store::SETTINGS.read().payments.enabled;
    let show_discovery_rails = filter_state.is_empty();

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader {
                active_tab: ShopHubTab::Discover,
                wot_only: Some(*wot_only.read()),
                on_toggle_wot: Some(EventHandler::new(move |_| {
                    wot_only.with_mut(|v| *v = !*v);
                })),
                around_me_label: geohash_filter.read().as_ref().map(|(_, lbl)| lbl.clone()),
                on_select_geohash: Some(EventHandler::new(move |val| {
                    geohash_filter.set(val);
                })),
                initial_search: search_query.read().clone(),
                on_search_change: Some(EventHandler::new(move |val| search_query.set(val))),
            }

            div { class: "max-w-6xl mx-auto px-4 py-5 space-y-7",
                // ── Marketplace Pulse Strip ──
                div { class: "flex flex-wrap items-center justify-between gap-3 px-4 py-2.5 rounded-2xl border border-border/70 bg-card/80 text-xs",
                    div { class: "flex flex-wrap items-center gap-2 text-muted-foreground",
                        span { class: "w-2 h-2 rounded-full bg-emerald-500 shrink-0" }
                        span { class: "font-medium text-foreground",
                            if *wot_only.read() {
                                "Trusted Network (WoT)"
                            } else {
                                "Open Nostr Market"
                            }
                        }
                        span { "·" }
                        span { "{facets.merchant_count} merchants · {filtered_families.len()} listings" }
                        if let Some((_, ref lbl)) = *geohash_filter.read() {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-primary/10 text-primary font-medium",
                                MapPinIcon { class: "w-3 h-3" }
                                "{lbl}"
                                button {
                                    r#type: "button",
                                    class: "ml-0.5 hover:underline cursor-pointer",
                                    onclick: move |_| geohash_filter.set(None),
                                    "×"
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-2",
                        if !payments_enabled {
                            Link {
                                to: Route::SettingsPayments {},
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 font-medium hover:bg-amber-500/20 transition",
                                WalletIcon { class: "w-3 h-3" }
                                "Enable Wallets"
                            }
                        }
                        select {
                            class: "px-2 py-1 rounded-lg border border-border bg-background text-xs font-medium text-foreground cursor-pointer",
                            aria_label: "Secondary conversion currency",
                            value: "{display_currency}",
                            onchange: move |evt| {
                                let c = evt.value();
                                spawn(async move {
                                    settings_store::set_payments_display_currency(c).await;
                                });
                            },
                            for code in QUICK_CURRENCIES {
                                option {
                                    key: "{code}",
                                    value: "{code}",
                                    selected: display_currency.eq_ignore_ascii_case(code),
                                    "≈ {code}"
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            title: "Refresh catalog",
                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| { refresh_guard.bump(); },
                            RefreshIcon { class: "w-3.5 h-3.5" }
                        }
                    }
                }

                // ── Live & Upcoming Event Markets Spotlight (auto-shown when available) ──
                if show_discovery_rails && !spotlight_events.is_empty() {
                    section { class: "space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                CalendarDaysIcon { class: "w-4.5 h-4.5 text-primary" }
                                h2 { class: "text-sm font-bold text-foreground", "Happening & Upcoming Event Markets" }
                            }
                            Link {
                                to: Route::ShopEvents {},
                                class: "text-xs font-semibold text-primary hover:underline",
                                "All Events →"
                            }
                        }
                        div { class: "flex gap-3 overflow-x-auto pb-1 scrollbar-none",
                            for bundle in spotlight_events.iter() {
                                {
                                    let live = bundle.is_live(now);
                                    rsx! {
                                        Link {
                                            key: "ev-spot-{bundle.roster.coordinate}",
                                            to: Route::ShopEventDetail { naddr: bundle.roster.naddr.clone() },
                                            class: "shrink-0 w-72 rounded-2xl border border-border/80 bg-card hover:border-primary/50 p-3.5 space-y-2 transition",
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: if live {
                                                    "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-bold bg-emerald-500/15 text-emerald-600 dark:text-emerald-300"
                                                } else {
                                                    "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-primary/10 text-primary"
                                                },
                                                    if live { "LIVE NOW" } else { "UPCOMING" }
                                                }
                                                span { class: "text-[11px] text-muted-foreground",
                                                    "{bundle.authorized_merchants.len().max(bundle.roster.merchant_pubkeys.len())} vendors"
                                                }
                                            }
                                            h3 { class: "text-sm font-bold text-foreground line-clamp-1",
                                                "{bundle.roster.title}"
                                            }
                                            if let Some(ref loc) = bundle.roster.location {
                                                p { class: "text-xs text-muted-foreground inline-flex items-center gap-1 truncate",
                                                    MapPinIcon { class: "w-3 h-3 shrink-0" }
                                                    span { class: "truncate", "{loc}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // ── Featured & Trusted Merchants Rail ──
                if show_discovery_rails && !featured_merchants.is_empty() {
                    section { class: "space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            h2 { class: "text-sm font-bold text-foreground", "Featured Storefronts" }
                            Link {
                                to: Route::ShopMerchants {},
                                class: "text-xs font-semibold text-primary hover:underline",
                                "Browse All Merchants →"
                            }
                        }
                        div { class: "flex gap-3 overflow-x-auto pb-1 scrollbar-none",
                            for (pk, npub, count, imgs) in featured_merchants.iter() {
                                {
                                    let prof = profiles::get_profile_tracked(pk);
                                    let name = prof
                                        .as_ref()
                                        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                                        .filter(|s| !s.trim().is_empty())
                                        .unwrap_or_else(|| truncate_pubkey(pk));
                                    let pic = prof.as_ref().and_then(|p| p.picture.clone());
                                    rsx! {
                                        Link {
                                            key: "fm-{pk}",
                                            to: Route::ShopStorefront { npub: npub.clone() },
                                            class: "shrink-0 w-60 rounded-2xl border border-border/80 bg-card hover:border-primary/50 p-3 space-y-2.5 transition",
                                            div { class: "flex items-center gap-2.5",
                                                if let Some(ref p_url) = pic {
                                                    img {
                                                        src: "{p_url}",
                                                        alt: "{name}",
                                                        class: "w-9 h-9 rounded-full object-cover shrink-0 bg-muted",
                                                        loading: "lazy",
                                                    }
                                                } else {
                                                    div { class: "w-9 h-9 rounded-full bg-primary/12 text-primary font-bold text-xs flex items-center justify-center shrink-0",
                                                        "{name.chars().next().unwrap_or('S').to_uppercase()}"
                                                    }
                                                }
                                                div { class: "min-w-0 flex-1",
                                                    div { class: "flex items-center gap-1",
                                                        span { class: "text-xs font-bold text-foreground truncate", "{name}" }
                                                        WotAuthorCue { author_pubkey: pk.clone() }
                                                    }
                                                    span { class: "text-[11px] text-muted-foreground", "{count} items" }
                                                }
                                            }
                                            div { class: "grid grid-cols-3 gap-1",
                                                for (idx, url) in imgs.iter().enumerate() {
                                                    div {
                                                        key: "fmi-{idx}",
                                                        class: "aspect-square rounded-lg overflow-hidden bg-muted/50",
                                                        ResilientImage {
                                                            url: url.clone(),
                                                            alt: "{name}".to_string(),
                                                            class: "w-full h-full object-cover".to_string(),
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

                // ── Category Strip + Sort + Faceted FilterSheet Trigger ──
                div { class: "flex flex-wrap items-center justify-between gap-3",
                    div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none flex-1 min-w-0 py-0.5",
                        button {
                            r#type: "button",
                            class: if selected_category.read().is_none() {
                                "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer transition"
                            } else {
                                "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 cursor-pointer transition"
                            },
                            onclick: move |_| selected_category.set(None),
                            "All"
                        }
                        for (cat, count) in facets.categories.iter().take(12) {
                            {
                                let c = cat.clone();
                                let active = selected_category
                                    .read()
                                    .as_deref()
                                    .is_some_and(|s| s.eq_ignore_ascii_case(&c));
                                rsx! {
                                    button {
                                        key: "cat-{c}",
                                        r#type: "button",
                                        class: if active {
                                            "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer transition"
                                        } else {
                                            "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 cursor-pointer transition"
                                        },
                                        onclick: move |_| {
                                            if active {
                                                selected_category.set(None);
                                            } else {
                                                selected_category.set(Some(c.clone()));
                                            }
                                        },
                                        "#{cat} "
                                        span { class: "opacity-65", "({count})" }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "flex items-center gap-2 shrink-0",
                        select {
                            class: "px-3 py-1.5 rounded-xl border border-border bg-card text-xs font-medium text-foreground cursor-pointer",
                            aria_label: "Sort listings",
                            onchange: move |evt| {
                                let next = match evt.value().as_str() {
                                    "trusted" => shop_store::ProductSortBy::TrustedSellers,
                                    "newest" => shop_store::ProductSortBy::Newest,
                                    "price_low" => shop_store::ProductSortBy::PriceLow,
                                    "price_high" => shop_store::ProductSortBy::PriceHigh,
                                    "rating" => shop_store::ProductSortBy::Rating,
                                    _ => shop_store::ProductSortBy::FreshDiverse,
                                };
                                sort_by.set(next);
                            },
                            option { value: "fresh", selected: *sort_by.read() == shop_store::ProductSortBy::FreshDiverse, "Fresh & Diverse" }
                            option { value: "trusted", selected: *sort_by.read() == shop_store::ProductSortBy::TrustedSellers, "Trusted Sellers (WoT)" }
                            option { value: "newest", selected: *sort_by.read() == shop_store::ProductSortBy::Newest, "Newest" }
                            option { value: "price_low", selected: *sort_by.read() == shop_store::ProductSortBy::PriceLow, "Price: Low → High" }
                            option { value: "price_high", selected: *sort_by.read() == shop_store::ProductSortBy::PriceHigh, "Price: High → Low" }
                            option { value: "rating", selected: *sort_by.read() == shop_store::ProductSortBy::Rating, "Top Rated" }
                        }

                        button {
                            r#type: "button",
                            class: if active_filter_count > 0 {
                                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold bg-primary/12 text-primary border border-primary/35 hover:bg-primary/20 transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-card hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| filter_sheet_open.set(true),
                            FilterIcon { class: "w-3.5 h-3.5" }
                            span { "Filters" }
                            if active_filter_count > 0 {
                                span { class: "px-1.5 rounded-full bg-primary text-primary-foreground text-[10px] font-bold",
                                    "{active_filter_count}"
                                }
                            }
                        }
                    }
                }

                // ── Error State ──
                if let Some(ref err) = *error.read() {
                    div { class: "rounded-2xl border border-destructive/30 bg-destructive/10 p-4 text-xs text-destructive flex items-center justify-between gap-3",
                        span { "Could not refresh catalog: {err}" }
                        button {
                            r#type: "button",
                            class: "px-3 py-1 rounded-lg bg-destructive text-destructive-foreground font-semibold cursor-pointer",
                            onclick: move |_| { refresh_guard.bump(); },
                            "Retry"
                        }
                    }
                }

                // ── Primary Product Family Grid ──
                if *loading.read() && filtered_families.is_empty() {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                        for i in 0..8 {
                            ProductCardSkeleton { key: "home-skel-{i}" }
                        }
                    }
                } else if filtered_families.is_empty() {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                        ShoppingBagIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                        h3 { class: "text-base font-semibold text-foreground", "No listings match your filters" }
                        p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                            "Try clearing one of your active filters, expanding your location radius, or toggling WoT off."
                        }
                        if active_filter_count > 0 || !search_query.read().is_empty() {
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| {
                                    selected_category.set(None);
                                    selected_format.set(None);
                                    selected_condition.set(None);
                                    in_stock_only.set(false);
                                    reviewed_only.set(false);
                                    min_price_input.set(String::new());
                                    max_price_input.set(String::new());
                                    wot_only.set(false);
                                    geohash_filter.set(None);
                                    search_query.set(String::new());
                                },
                                "Reset All Filters"
                            }
                        }
                    }
                } else {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                        for family in filtered_families.iter().take(64) {
                            ProductCard {
                                key: "{family.family_key}",
                                product: family.lowest_price_variant().clone(),
                                show_merchant: true,
                                variant_count: family.variant_count(),
                                from_price_prefix: family.has_price_range(),
                            }
                        }
                    }
                }

                // ── Curated Collections Rail ──
                if show_discovery_rails && !spotlight_collections.is_empty() {
                    section { class: "pt-2 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            h2 { class: "text-sm font-bold text-foreground", "Curated Collections" }
                            Link {
                                to: Route::ShopCollections {},
                                class: "text-xs font-semibold text-primary hover:underline",
                                "All Collections →"
                            }
                        }
                        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                            for col in spotlight_collections.iter() {
                                Link {
                                    key: "home-col-{col.coordinate}",
                                    to: Route::ShopCollection { naddr: col.naddr.clone() },
                                    class: "rounded-2xl border border-border/80 bg-card hover:border-primary/50 overflow-hidden flex items-center gap-3 p-3 transition",
                                    div { class: "w-16 h-16 rounded-xl bg-muted/50 overflow-hidden shrink-0 flex items-center justify-center",
                                        if let Some(ref img) = col.image {
                                            ResilientImage {
                                                url: img.clone(),
                                                alt: col.title.clone(),
                                                class: "w-full h-full object-cover".to_string(),
                                            }
                                        } else {
                                            ShoppingBagIcon { class: "w-6 h-6 text-muted-foreground/50" }
                                        }
                                    }
                                    div { class: "min-w-0 flex-1",
                                        h3 { class: "text-sm font-semibold text-foreground truncate", "{col.title}" }
                                        p { class: "text-xs text-muted-foreground", "{col.products.len()} items" }
                                    }
                                }
                            }
                        }
                    }
                }

                // Quiet footer link to Read-Only NIP-15 Legacy Space
                div { class: "pt-4 border-t border-border/50 flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground",
                    span { "Decentralized NIP-99 / Open Markets commerce on Nostr" }
                    Link {
                        to: Route::ShopLegacy {},
                        class: "hover:text-foreground hover:underline transition",
                        "Browse Legacy NIP-15 Stalls (Read-Only) →"
                    }
                }
            }

            // ── Dynamic Faceted FilterSheet ──
            if *filter_sheet_open.read() {
                Sheet {
                    open: true,
                    on_open_change: move |next: bool| {
                        if !next {
                            filter_sheet_open.set(false);
                        }
                    },
                    SheetContent {
                        side: SheetSide::Right,
                        class: "bg-card h-full p-0 border-l border-border flex flex-col overflow-hidden".to_string(),
                        style: "width: min(22rem, 100vw); gap: 0;",
                        aria_label: "Marketplace filters",
                        div { class: "px-4 py-3.5 border-b border-border flex items-center justify-between shrink-0",
                            h2 { class: "text-sm font-bold text-foreground", "Filter Marketplace" }
                            button {
                                r#type: "button",
                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                onclick: move |_| filter_sheet_open.set(false),
                                CloseIcon { class: "w-4 h-4" }
                            }
                        }
                        div { class: "flex-1 overflow-y-auto scrollbar-minimal p-4 space-y-5 text-xs",
                            // Fulfillment Format
                            div { class: "space-y-2",
                                span { class: "font-semibold uppercase tracking-wider text-muted-foreground", "Product Format" }
                                div { class: "grid grid-cols-3 gap-1.5",
                                    for (fmt, label) in [
                                        (None, "All".to_string()),
                                        (Some(ProductFormat::Physical), format!("Physical ({})", facets.physical_count)),
                                        (Some(ProductFormat::Digital), format!("Digital ({})", facets.digital_count)),
                                    ] {
                                        button {
                                            key: "{label}",
                                            r#type: "button",
                                            class: if *selected_format.read() == fmt {
                                                "py-2 px-2 rounded-xl font-semibold bg-primary text-primary-foreground cursor-pointer"
                                            } else {
                                                "py-2 px-2 rounded-xl font-medium border border-border bg-background hover:bg-accent cursor-pointer"
                                            },
                                            onclick: move |_| selected_format.set(fmt),
                                            "{label}"
                                        }
                                    }
                                }
                            }

                            // Price Range (sats)
                            div { class: "space-y-2",
                                span { class: "font-semibold uppercase tracking-wider text-muted-foreground", "Price Range (sats)" }
                                div { class: "grid grid-cols-2 gap-2",
                                    input {
                                        r#type: "number",
                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                        placeholder: "Min sats",
                                        value: "{min_price_input}",
                                        oninput: move |evt| min_price_input.set(evt.value()),
                                    }
                                    input {
                                        r#type: "number",
                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                        placeholder: "Max sats",
                                        value: "{max_price_input}",
                                        oninput: move |evt| max_price_input.set(evt.value()),
                                    }
                                }
                            }

                            // Condition Facets
                            if !facets.conditions.is_empty() {
                                div { class: "space-y-2",
                                    span { class: "font-semibold uppercase tracking-wider text-muted-foreground", "Condition" }
                                    div { class: "flex flex-wrap gap-1.5",
                                        for (cond, cnt) in facets.conditions.iter() {
                                            {
                                                let c = cond.clone();
                                                let active = selected_condition
                                                    .read()
                                                    .as_deref()
                                                    .is_some_and(|s| s.eq_ignore_ascii_case(&c));
                                                rsx! {
                                                    button {
                                                        key: "cond-{c}",
                                                        r#type: "button",
                                                        class: if active {
                                                            "px-2.5 py-1 rounded-full font-semibold bg-primary text-primary-foreground capitalize cursor-pointer"
                                                        } else {
                                                            "px-2.5 py-1 rounded-full font-medium border border-border bg-background hover:bg-accent capitalize cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            if active {
                                                                selected_condition.set(None);
                                                            } else {
                                                                selected_condition.set(Some(c.clone()));
                                                            }
                                                        },
                                                        "{cond} ({cnt})"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Geohash radius (when active)
                            if geohash_filter.read().is_some() {
                                div { class: "space-y-2",
                                    span { class: "font-semibold uppercase tracking-wider text-muted-foreground", "Around Me Radius" }
                                    div { class: "grid grid-cols-3 gap-1.5",
                                        for (prec, lbl) in [(5usize, "~5 km"), (4usize, "~20 km"), (3usize, "~150 km")] {
                                            button {
                                                key: "prec-{prec}",
                                                r#type: "button",
                                                class: if *geohash_precision.read() == prec {
                                                    "py-1.5 rounded-xl font-semibold bg-primary text-primary-foreground cursor-pointer"
                                                } else {
                                                    "py-1.5 rounded-xl font-medium border border-border bg-background cursor-pointer"
                                                },
                                                onclick: move |_| geohash_precision.set(prec),
                                                "{lbl}"
                                            }
                                        }
                                    }
                                }
                            }

                            // Availability & Trust toggles
                            div { class: "space-y-2.5 pt-2 border-t border-border/60",
                                label { class: "flex items-center justify-between cursor-pointer",
                                    span { class: "font-medium text-foreground", "In stock only ({facets.in_stock_count})" }
                                    input {
                                        r#type: "checkbox",
                                        checked: *in_stock_only.read(),
                                        onchange: move |evt| in_stock_only.set(evt.checked()),
                                    }
                                }
                                label { class: "flex items-center justify-between cursor-pointer",
                                    span { class: "font-medium text-foreground", "Web of Trust sellers only" }
                                    input {
                                        r#type: "checkbox",
                                        checked: *wot_only.read(),
                                        onchange: move |evt| wot_only.set(evt.checked()),
                                    }
                                }
                                label { class: "flex items-center justify-between cursor-pointer",
                                    span { class: "font-medium text-foreground", "Reviewed products only" }
                                    input {
                                        r#type: "checkbox",
                                        checked: *reviewed_only.read(),
                                        onchange: move |evt| reviewed_only.set(evt.checked()),
                                    }
                                }
                            }
                        }

                        div { class: "p-4 border-t border-border grid grid-cols-2 gap-2 shrink-0",
                            button {
                                r#type: "button",
                                class: "py-2 rounded-xl text-xs font-semibold border border-border hover:bg-accent cursor-pointer",
                                onclick: move |_| {
                                    selected_category.set(None);
                                    selected_format.set(None);
                                    selected_condition.set(None);
                                    in_stock_only.set(false);
                                    reviewed_only.set(false);
                                    min_price_input.set(String::new());
                                    max_price_input.set(String::new());
                                    wot_only.set(false);
                                    geohash_filter.set(None);
                                },
                                "Clear All"
                            }
                            button {
                                r#type: "button",
                                class: "py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer",
                                onclick: move |_| filter_sheet_open.set(false),
                                "Show {filtered_families.len()} Items"
                            }
                        }
                    }
                }
            }
        }
    }
}
