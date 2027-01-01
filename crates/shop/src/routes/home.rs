//! Editorial Marketplace Discovery Hub (`/marketplace?:..query`).
//!
//! Powered by:
//! - URL-synced `ShopBrowseQuery` (shareable deep links, Back/Forward safe)
//! - Explicit catalog source switcher (`Open Market` · `Network (WoT)` · `Following`)
//! - Standardized `use_paginated_feed_with_local_cache` + `use_windowed_list_split`
//!   + `use_new_feed_items_typed` (`NewItemsNotice`)
//! - Honest relay freshness telemetry (`SHOP_RELAY_FRESHNESS`) + 1-tap retry
//! - Trailing-debounce `onvisible` review & profile micro-batching
//! - Contextual unfiltered discovery rails: Event Markets, Featured Storefronts,
//!   NBIP-01 Community Wishlists (`DomainBoardsRail`), and Curated Collections
//! - Dynamic faceted `FilterSheet` wrapped in `PanelErrorBoundary`

use nostrblue_protocol::CompactSortExt;
use super::browse_query::{
    ShopAssetParam, ShopBrowseQuery, ShopCatalogSource, ShopFormatParam, ShopSortParam,
};
use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    CalendarDaysIcon, CloseIcon, FilterIcon, MapPinIcon, RefreshIcon, ShoppingBagIcon, WalletIcon,
};
use crate::components::shop::{ProductCardSkeleton, ProductGridCardRow};
use crate::components::{
    DomainBoardsRail, NewItemsNotice, Nip05Badge, PanelErrorBoundary, ResilientImage, Sheet,
    SheetContent, SheetSide, WotAuthorCue,
};
use crate::hooks::{
    use_new_feed_items_typed, use_paginated_feed_with_local_cache, use_windowed_list_split,
    FeedPage, LiveSubscriptionFilter, PagingMode, WindowConfig,
};
use crate::services::btc_price;
use crate::stores::pin_boards_store::BoardDomainId;
use crate::stores::{nostr_client, profiles, settings_store, shop_store};
use crate::utils::format::format_npub_short;
use crate::utils::nip99::{Product, ProductFormat, KIND_PRODUCT};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::{tr, tr_plural};
use nostr::prelude::{Event as NostrEvent, Filter, Kind, ToBech32};
use nostrblue_protocol::nip99_commerce::ISO_COUNTRIES;
use std::collections::{HashMap, HashSet};

const QUICK_CURRENCIES: &[&str] = &["USD", "EUR", "GBP", "CAD", "JPY", "BRL"];

const SHOP_WINDOW_CFG: WindowConfig = WindowConfig {
    activation_threshold: 48,
    max_rendered: 36,
    overscan: 8,
    estimated_item_height_px: 340.0,
    hysteresis_items: 6,
};

fn sort_param_to_store(sort: ShopSortParam) -> shop_store::ProductSortBy {
    match sort {
        ShopSortParam::Fresh => shop_store::ProductSortBy::FreshDiverse,
        ShopSortParam::Trusted => shop_store::ProductSortBy::TrustedSellers,
        ShopSortParam::Newest => shop_store::ProductSortBy::Newest,
        ShopSortParam::PriceAsc => shop_store::ProductSortBy::PriceLow,
        ShopSortParam::PriceDesc => shop_store::ProductSortBy::PriceHigh,
        ShopSortParam::Rating => shop_store::ProductSortBy::Rating,
    }
}

#[component]
pub fn ShopHome(query: ShopBrowseQuery) -> Element {
    let navigator = use_navigator();
    let mut trusted_snapshot = use_signal(shop_store::TrustedMerchantsSnapshot::default);
    let mut filter_sheet_open = use_signal(|| false);
    let mut geohash_precision = use_signal(|| 4usize);

    // Local draft inputs inside FilterSheet so typing sats bounds stays crisp before URL commit
    let init_min = query
        .min_sats
        .map(|n| n.to_string())
        .unwrap_or_default();
    let mut min_price_input = use_signal(move || init_min);
    let init_max = query
        .max_sats
        .map(|n| n.to_string())
        .unwrap_or_default();
    let mut max_price_input = use_signal(move || init_max);
    {
        let q_min = query.min_sats;
        let q_max = query.max_sats;
        use_effect(use_reactive((&q_min, &q_max), move |(mn, mx)| {
            let next_min = mn.map(|n| n.to_string()).unwrap_or_default();
            let next_max = mx.map(|n| n.to_string()).unwrap_or_default();
            if *min_price_input.peek() != next_min {
                min_price_input.set(next_min);
            }
            if *max_price_input.peek() != next_max {
                max_price_input.set(next_max);
            }
        }));
    }

    // Viewport onvisible micro-batch queues (reviews + missing merchant profiles)
    let mut pending_review_coords = use_signal(Vec::<String>::new);
    let mut hydrated_review_coords = use_signal(HashSet::<String>::new);
    let mut pending_profile_pks = use_signal(Vec::<String>::new);
    let mut hydrated_profile_pks = use_signal(HashSet::<String>::new);

    let mut batch_debounce_task: CopyValue<Option<dioxus::core::Task>> =
        use_hook(|| CopyValue::new(None));
    use_effect(move || {
        let rev_count = pending_review_coords.read().len();
        let pk_count = pending_profile_pks.read().len();
        if rev_count == 0 && pk_count == 0 {
            return;
        }
        if let Some(prev) = batch_debounce_task.write().take() {
            prev.cancel();
        }
        let task = spawn(async move {
            crate::platform::timer::sleep_ms(160).await;
            let coords_batch: Vec<String> = {
                let mut q = pending_review_coords.write();
                let take = q.len().min(24);
                q.drain(..take).collect()
            };
            let pks_batch: Vec<String> = {
                let mut q = pending_profile_pks.write();
                let take = q.len().min(24);
                q.drain(..take).collect()
            };
            if !coords_batch.is_empty() {
                let _ = shop_store::fetch_reviews_batch(&coords_batch).await;
            }
            if !pks_batch.is_empty() {
                let _ = profiles::fetch_profiles_batch(pks_batch).await;
            }
        });
        batch_debounce_task.set(Some(task));
    });

    // Standardized DB-first paginated feed for Kind 30402 marketplace listings.
    let feed = use_paginated_feed_with_local_cache(
        (),
        || true,
        |()| async move {
            let _ = shop_store::init_shop_store().await;
            shop_store::hydrate_commerce_deletions_from_db().await;
            spawn(async {
                btc_price::ensure_prices_fresh().await;
            });
            shop_store::query_products_db_cache()
                .await
                .unwrap_or_default()
        },
        move |(), until, _paint| async move {
            if until.is_none() {
                // Warm Event Markets, Collections, and Trusted Merchants snapshot in parallel
                spawn(async {
                    let _ = shop_store::fetch_event_markets().await;
                });
                spawn(async {
                    let _ = shop_store::fetch_all_collections(40).await;
                });
                spawn(async move {
                    if let Ok(snap) = shop_store::fetch_trusted_merchants(None, 60, false).await {
                        trusted_snapshot.set(snap);
                    }
                });
            }
            match shop_store::fetch_browse_products_page(until, 80).await {
                Ok(page) => {
                    if until.is_none() && page.products.is_empty() {
                        return Ok(FeedPage::keep_painted(None, Some(false)));
                    }
                    let mut pks: Vec<String> =
                        page.products.iter().map(|p| p.pubkey.clone()).collect();
                    pks.sort();
                    pks.dedup();
                    let prefetch: Vec<String> = pks.into_iter().take(48).collect();
                    if !prefetch.is_empty() {
                        spawn(async move {
                            let _ = profiles::fetch_profiles_batch(prefetch).await;
                        });
                    }
                    let next_cursor = page.oldest_ts.map(|ts| ts.saturating_sub(1));
                    Ok(FeedPage::ending_at(
                        page.products,
                        |p| p.created_at.saturating_sub(1),
                        Some(page.has_more),
                    )
                    .with_next(next_cursor))
                }
                Err(e) => Err(e),
            }
        },
        |p: &Product| shop_store::normalize_shop_coord(&p.coordinate),
        PagingMode::Sentinel,
    );

    // Live Kind 30402 arrival notice (paused automatically when backgrounded)
    let new_items = use_new_feed_items_typed(
        &feed,
        Some(LiveSubscriptionFilter::Global(
            Filter::new().kind(Kind::Custom(KIND_PRODUCT)).limit(20),
        )),
        "shop-home-live",
        |p: &Product| shop_store::normalize_shop_coord(&p.coordinate),
        |ev: &NostrEvent| {
            let d = ev.tags.identifier().unwrap_or_default();
            shop_store::normalize_shop_coord(&format!("{}:{}:{}", KIND_PRODUCT, ev.pubkey.to_hex(), d))
        },
        |ev: &NostrEvent| {
            shop_store::is_event_live_commerce(ev, crate::platform::timestamp::now_secs())
        },
    );

    let all_products = feed.items.read();
    let facets = shop_store::compute_catalog_facets(&all_products);

    // Resolve URL query parameters
    let active_source = query.source.unwrap_or(ShopCatalogSource::All);
    let active_sort = query.sort.unwrap_or(ShopSortParam::Fresh);
    let active_format = match query.fmt.unwrap_or(ShopFormatParam::All) {
        ShopFormatParam::All => None,
        ShopFormatParam::Physical => Some(ProductFormat::Physical),
        ShopFormatParam::Digital => Some(ProductFormat::Digital),
    };
    let active_asset = query.asset.unwrap_or(ShopAssetParam::All);
    let active_asset_filter = match active_asset {
        ShopAssetParam::All => None,
        ShopAssetParam::Btc => Some(shop_store::ShopAssetFilter::Btc),
        ShopAssetParam::Bch => Some(shop_store::ShopAssetFilter::Bch),
        ShopAssetParam::Xsl => Some(shop_store::ShopAssetFilter::Xsl),
        ShopAssetParam::Fiat => Some(shop_store::ShopAssetFilter::Fiat),
    };

    let filter_state = shop_store::ShopFilterState {
        category: if query.cat.len() == 1 {
            query.cat.first().cloned()
        } else {
            None
        },
        min_price_sats: query.min_sats,
        max_price_sats: query.max_sats,
        asset: active_asset_filter,
        format: active_format,
        visibility: None,
        merchant_pubkey: if query.merchant.len() == 1 {
            query.merchant.first().cloned()
        } else {
            None
        },
        collection: None,
        search_query: query.q.clone(),
        in_stock_only: query.instock,
        condition: query.cond.clone(),
        geohash_prefix: query.geo.clone(),
        geohash_precision: *geohash_precision.read(),
        wot_only: active_source == ShopCatalogSource::Wot,
        reviewed_only: query.reviewed,
    };

    let filtered_families = {
        let mut filtered = shop_store::filter_products_with_wot(
            &all_products,
            &filter_state,
            Some(shop_store::is_wot_trusted),
        );

        // Following scope filter
        if active_source == ShopCatalogSource::Following {
            filtered.retain(|p| nostr_client::is_following_cached(&p.pubkey));
        }

        // Multi-category filter (OR match across selected categories)
        if query.cat.len() > 1 {
            filtered.retain(|p| {
                query
                    .cat
                    .iter()
                    .any(|c| p.categories.iter().any(|pc| pc.eq_ignore_ascii_case(c)))
            });
        }

        // Multi-merchant filter
        if query.merchant.len() > 1 {
            filtered.retain(|p| {
                query
                    .merchant
                    .iter()
                    .any(|m| p.pubkey.eq_ignore_ascii_case(m))
            });
        }

        // Preferred shipping country bucketing (ships-to-country first; digital always eligible)
        let preferred_country = query.country.as_deref();
        let ranks = &trusted_snapshot.read().rank_by_pubkey;
        shop_store::sort_products_with_trust(&mut filtered, sort_param_to_store(active_sort), ranks);
        if let Some(country) = preferred_country {
            filtered.sort_compact_by_key(|p| {
                if p.format.is_digital() {
                    return 0u8;
                }
                let matches_country = p.shipping_options.iter().any(|r| {
                    r.eq_ignore_ascii_case(country)
                        || r.eq_ignore_ascii_case("worldwide")
                        || r.eq_ignore_ascii_case("global")
                        || shop_store::get_cached_shipping(r).is_some_and(|opt| {
                            opt.countries.is_empty()
                                || opt.countries.iter().any(|c| c.eq_ignore_ascii_case(country))
                                || opt.policy_table.as_ref().is_some_and(|t| {
                                    let countries = t.advertised_countries();
                                    countries.is_empty()
                                        || countries.iter().any(|c| c.eq_ignore_ascii_case(country))
                                })
                        })
                });
                if matches_country { 0u8 } else { 1u8 }
            });
        }

        shop_store::group_products_into_families(filtered)
    };

    // Windowed virtualized slice for large product catalogs
    let head_key = filtered_families.first().map(|f| f.family_key.clone());
    let window = use_windowed_list_split(
        filtered_families.len(),
        head_key,
        None,
        SHOP_WINDOW_CFG,
    );
    let win_slice = *window.slice.read();
    let visible_range = window.clamped_range(filtered_families.len());

    // Featured & Trusted Merchants Strip (top 8 merchants with imagery)
    let featured_merchants: Vec<(String, String, usize, Vec<String>)> = {
        let ranks = &trusted_snapshot.read().rank_by_pubkey;
        let mut by_m: HashMap<String, Vec<&Product>> = HashMap::new();
        for p in all_products.iter().filter(|p| p.is_visible()) {
            if active_source == ShopCatalogSource::Wot && !shop_store::is_wot_trusted(&p.pubkey) {
                continue;
            }
            if active_source == ShopCatalogSource::Following
                && !nostr_client::is_following_cached(&p.pubkey)
            {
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
                Some((
                    pk.clone(),
                    npub,
                    items.len(),
                    imgs,
                    shop_store::is_wot_trusted(&pk),
                    rank,
                ))
            })
            .collect();
        list.sort_compact_by(|a, b| {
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
    let freshness = shop_store::SHOP_RELAY_FRESHNESS.read().clone();
    let active_filter_count = query.active_filter_count();
    let show_discovery_rails = !query.has_any_facet();
    let geo_badge_label = query
        .geo
        .as_ref()
        .map(|g| query.geo_label.clone().unwrap_or_else(|| format!("Area {g}")));

    // Helper for pushing updated URL query cleanly via navigator.replace
    let q_for_wot = query.clone();
    let q_for_geo = query.clone();
    let q_for_search = query.clone();
    let q_for_clear_geo = query.clone();
    let q_for_all_cat = query.clone();
    let q_for_sort = query.clone();
    let q_for_reset = query.clone();
    let q_for_sheet_fmt = query.clone();
    let q_for_sheet_asset = query.clone();
    let q_for_sheet_price = query.clone();
    let q_for_sheet_max = query.clone();
    let q_for_sheet_country = query.clone();
    let q_for_sheet_instock = query.clone();
    let q_for_sheet_reviewed = query.clone();
    let q_for_sheet_reset = query.clone();

    let on_card_visible = use_callback(move |(coord, pk): (String, String)| {
        let norm_coord = shop_store::normalize_shop_coord(&coord);
        if !hydrated_review_coords.peek().contains(&norm_coord) {
            hydrated_review_coords.write().insert(norm_coord);
            pending_review_coords.write().push(coord);
        }
        if profiles::get_profile(&pk).is_none() && !hydrated_profile_pks.peek().contains(&pk) {
            hydrated_profile_pks.write().insert(pk.clone());
            pending_profile_pks.write().push(pk);
        }
    });

    rsx! {
        document::Title { "Marketplace · nostr.blue" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader {
                active_tab: ShopHubTab::Discover,
                wot_only: Some(active_source == ShopCatalogSource::Wot),
                on_toggle_wot: move |_| {
                    let mut next = q_for_wot.clone();
                    next.source = if active_source == ShopCatalogSource::Wot {
                        Some(ShopCatalogSource::All)
                    } else {
                        Some(ShopCatalogSource::Wot)
                    };
                    navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                },
                around_me_label: geo_badge_label.clone(),
                on_select_geohash: move |val: Option<(String, String)>| {
                    let mut next = q_for_geo.clone();
                    match val {
                        Some((g, lbl)) => {
                            next.geo = Some(g);
                            next.geo_label = Some(lbl);
                        }
                        None => {
                            next.geo = None;
                            next.geo_label = None;
                        }
                    }
                    navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                },
                geohash_precision: Some(*geohash_precision.read()),
                on_select_precision: move |prec| geohash_precision.set(prec),
                initial_search: query.q.clone().unwrap_or_default(),
                on_search_change: move |val: String| {
                    let mut next = q_for_search.clone();
                    let trimmed = val.trim().to_string();
                    next.q = (!trimmed.is_empty()).then_some(trimmed);
                    navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                },
            }

            div { class: "max-w-6xl mx-auto px-4 py-5 space-y-6",
                // ── Calm Editorial Pulse & Catalog Source Bar ──
                div { class: "flex flex-wrap items-center justify-between gap-3 px-4 py-2.5 rounded-2xl border border-border/70 bg-card/80 text-xs",
                    div { class: "flex flex-wrap items-center gap-2 text-muted-foreground",
                        // Explicit 3-way Catalog Source Switcher
                        div { class: "inline-flex items-center rounded-full bg-muted/70 p-0.5 border border-border/60",
                            for (src, lbl) in [
                                (ShopCatalogSource::All, "Open Market"),
                                (ShopCatalogSource::Wot, "Network (WoT)"),
                                (ShopCatalogSource::Following, "Following"),
                            ] {
                                {
                                    let q_src = query.clone();
                                    let is_active = active_source == src;
                                    rsx! {
                                        button {
                                            key: "src-{lbl}",
                                            r#type: "button",
                                            class: if is_active {
                                                "px-2.5 py-1 rounded-full text-[11px] font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-[11px] font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                let mut next = q_src.clone();
                                                next.source = if src == ShopCatalogSource::All {
                                                    None
                                                } else {
                                                    Some(src)
                                                };
                                                navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                            },
                                            "{lbl}"
                                        }
                                    }
                                }
                            }
                        }

                        // Relay Freshness Telemetry Pill
                        if let Some(ref fresh) = freshness {
                            span {
                                class: if !fresh.is_partial && fresh.eose_relays > 0 {
                                    "inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 font-medium tabular-nums"
                                } else if fresh.eose_relays > 0 {
                                    "inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 font-medium tabular-nums"
                                } else {
                                    "inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-muted text-muted-foreground font-medium"
                                },
                                span {
                                    class: if !fresh.is_partial && fresh.eose_relays > 0 {
                                        "w-1.5 h-1.5 rounded-full bg-emerald-500"
                                    } else if fresh.eose_relays > 0 {
                                        "w-1.5 h-1.5 rounded-full bg-amber-500"
                                    } else {
                                        "w-1.5 h-1.5 rounded-full bg-muted-foreground"
                                    },
                                }
                                "{fresh.status_label()}"
                                if fresh.is_partial {
                                    button {
                                        r#type: "button",
                                        class: "underline font-semibold ml-0.5 cursor-pointer",
                                        onclick: move |_| feed.refresh.call(()),
                                        {tr("common.retry")}
                                    }
                                }
                            }
                        }

                        span { class: "tabular-nums",
                            "{facets.merchant_count} merchants · {filtered_families.len()} listings"
                        }

                        if let Some(ref lbl) = geo_badge_label {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-primary/10 text-primary font-medium",
                                MapPinIcon { class: "w-3 h-3" }
                                "{lbl}"
                                button {
                                    r#type: "button",
                                    class: "ml-0.5 hover:underline cursor-pointer",
                                    onclick: move |_| {
                                        let mut next = q_for_clear_geo.clone();
                                        next.geo = None;
                                        next.geo_label = None;
                                        navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                    },
                                    "×"
                                }
                            }
                        }
                    }

                    div { class: "flex items-center gap-2",
                        if !payments_enabled {
                            Link {
                                to: crate::route_paths::settings_payments(),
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
                            title: "{tr(\"common.refresh\")}",
                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| feed.refresh.call(()),
                            RefreshIcon { class: "w-3.5 h-3.5" }
                        }
                    }
                }

                // Live arrivals pill (only visible when new Kind-30402 events arrive after settle)
                NewItemsNotice {
                    count: *new_items.count.read(),
                    singular: "listing",
                    plural: "listings",
                    on_show: move |_| new_items.show.call(()),
                }

                // ── Live & Upcoming Event Markets Spotlight (unfiltered view) ──
                if show_discovery_rails && !spotlight_events.is_empty() {
                    section { class: "space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2",
                                CalendarDaysIcon { class: "w-4.5 h-4.5 text-primary" }
                                h2 { class: "text-sm font-bold text-foreground", "Happening & Upcoming Event Markets" }
                            }
                            Link {
                                to: crate::route_paths::shop_events(),
                                class: "text-xs font-semibold text-primary hover:underline",
                                "All Events"
                            }
                        }
                        div { class: "flex gap-3 overflow-x-auto pb-1 scrollbar-hide",
                            for bundle in spotlight_events.iter() {
                                {
                                    let live = bundle.is_live(now);
                                    let title = bundle.display_title();
                                    rsx! {
                                        Link {
                                            key: "ev-spot-{bundle.roster.coordinate}",
                                            to: crate::route_paths::shop_event_detail(&(bundle.roster.naddr.clone())),
                                            class: "shrink-0 w-72 rounded-2xl border border-border/80 bg-card hover:border-primary/50 p-3.5 space-y-2 transition",
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: if live {
                                                    "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-bold bg-emerald-500/15 text-emerald-600 dark:text-emerald-300"
                                                } else {
                                                    "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-primary/10 text-primary"
                                                },
                                                    if live { "LIVE NOW" } else { "UPCOMING" }
                                                }
                                                span { class: "text-[11px] text-muted-foreground tabular-nums",
                                                    "{bundle.authorized_merchants.len().max(bundle.roster.merchant_pubkeys.len())} vendors"
                                                }
                                            }
                                            h3 { class: "text-sm font-bold text-foreground line-clamp-1",
                                                "{title}"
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

                // ── Featured Storefronts Rail (unfiltered view) ──
                if show_discovery_rails && !featured_merchants.is_empty() {
                    section { class: "space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            h2 { class: "text-sm font-bold text-foreground", "Featured Storefronts" }
                            Link {
                                to: crate::route_paths::shop_merchants(),
                                class: "text-xs font-semibold text-primary hover:underline",
                                "Browse All Merchants"
                            }
                        }
                        div { class: "flex gap-3 overflow-x-auto pb-1 scrollbar-hide",
                            for (pk, npub, count, imgs) in featured_merchants.iter() {
                                {
                                    let prof = profiles::get_profile_tracked(pk);
                                    let name = prof
                                        .as_ref()
                                        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                                        .filter(|s| !s.trim().is_empty())
                                        .unwrap_or_else(|| format_npub_short(pk));
                                    let pic = prof.as_ref().and_then(|p| p.picture.clone());
                                    let nip05 = prof.as_ref().and_then(|p| p.nip05.clone());
                                    rsx! {
                                        Link {
                                            key: "fm-{pk}",
                                            to: crate::route_paths::shop_storefront(&(npub.clone())),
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
                                                        if let Some(ref n05) = nip05 {
                                                            Nip05Badge {
                                                                pubkey: pk.clone(),
                                                                nip05: n05.clone(),
                                                                show_address: false,
                                                            }
                                                        }
                                                    }
                                                    span { class: "text-[11px] text-muted-foreground",
                                                        {tr_plural("marketplace.items", *count as u64, &[("count", &count.to_string())])}
                                                    }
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

                // ── Category Chips + Sort + Faceted FilterSheet Trigger ──
                div { class: "flex flex-wrap items-center justify-between gap-3",
                    div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide flex-1 min-w-0 py-0.5",
                        button {
                            r#type: "button",
                            class: if query.cat.is_empty() {
                                "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer transition"
                            } else {
                                "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 cursor-pointer transition"
                            },
                            onclick: move |_| {
                                let mut next = q_for_all_cat.clone();
                                next.cat.clear();
                                navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                            },
                            "All"
                        }
                        for (cat, count) in facets.categories.iter().take(12) {
                            {
                                let c = cat.clone();
                                let q_cat = query.clone();
                                let active = query.cat.iter().any(|s| s.eq_ignore_ascii_case(&c));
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
                                            let mut next = q_cat.clone();
                                            if active {
                                                next.cat.retain(|existing| !existing.eq_ignore_ascii_case(&c));
                                            } else {
                                                next.cat.push(c.clone());
                                            }
                                            navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                        },
                                        "#{cat} "
                                        span { class: "tabular-nums", "({count})" }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "flex items-center gap-2 shrink-0",
                        select {
                            class: "px-3 py-1.5 rounded-xl border border-border bg-card text-xs font-medium text-foreground cursor-pointer",
                            aria_label: "Sort listings",
                            value: "{active_sort.as_str()}",
                            onchange: move |evt| {
                                let mut next = q_for_sort.clone();
                                let parsed = ShopSortParam::parse(&evt.value()).unwrap_or(ShopSortParam::Fresh);
                                next.sort = (parsed != ShopSortParam::Fresh).then_some(parsed);
                                navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                            },
                            option { value: "fresh", selected: active_sort == ShopSortParam::Fresh, "Fresh & Diverse" }
                            option { value: "trusted", selected: active_sort == ShopSortParam::Trusted, "Trusted Sellers (WoT)" }
                            option { value: "newest", selected: active_sort == ShopSortParam::Newest, "Newest" }
                            option { value: "price_asc", selected: active_sort == ShopSortParam::PriceAsc, "Price: Low to High" }
                            option { value: "price_desc", selected: active_sort == ShopSortParam::PriceDesc, "Price: High to Low" }
                            option { value: "rating", selected: active_sort == ShopSortParam::Rating, "Top Rated" }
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
                                span { class: "px-1.5 rounded-full bg-primary text-primary-foreground text-[10px] font-bold tabular-nums",
                                    "{active_filter_count}"
                                }
                            }
                        }
                    }
                }

                // ── Error State ──
                if let Some(ref err) = *feed.error.read() {
                    div { class: "rounded-2xl border border-destructive/30 bg-destructive/10 p-4 text-xs text-destructive flex items-center justify-between gap-3",
                        span { "Could not refresh catalog: {err}" }
                        button {
                            r#type: "button",
                            class: "px-3 py-1 rounded-lg bg-destructive text-destructive-foreground font-semibold cursor-pointer",
                            onclick: move |_| feed.refresh.call(()),
                            {tr("common.retry")}
                        }
                    }
                }

                // ── Primary Windowed Product Family Grid ──
                if *feed.loading.read() && filtered_families.is_empty() {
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
                            "Try clearing one of your active filters, expanding your location radius, or switching catalog source to Open Market."
                        }
                        if query.has_any_facet() || active_source != ShopCatalogSource::All {
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| {
                                    let mut next = q_for_reset.clone();
                                    next.clear_facets();
                                    next.source = None;
                                    navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                },
                                "Reset All Filters"
                            }
                        }
                    }
                } else {
                    if win_slice.top_spacer_px > 0.0 {
                        div { style: "height: {win_slice.top_spacer_px:.0}px;" }
                    }
                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                        for (offset, family) in filtered_families[visible_range.clone()].iter().enumerate() {
                            div {
                                key: "{family.family_key}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{visible_range.start + offset}",
                                ProductGridCardRow {
                                    product: family.lowest_price_variant().clone(),
                                    show_merchant: true,
                                    variant_count: family.variant_count(),
                                    from_price_prefix: family.has_price_range(),
                                    family_variants: family.variants.clone(),
                                    on_visible_hydrate: Some(on_card_visible),
                                }
                            }
                        }
                    }
                    if win_slice.bottom_spacer_px > 0.0 {
                        div { style: "height: {win_slice.bottom_spacer_px:.0}px;" }
                    }

                    // Infinite scroll sentinel + manual Load More / retry
                    div { id: "{feed.sentinel_id}", class: "h-2" }
                    if let Some(ref more_err) = *feed.load_more_error.read() {
                        div { class: "text-center py-3 space-y-2",
                            p { class: "text-xs text-muted-foreground", "Couldn't load older listings: {more_err}" }
                            button {
                                r#type: "button",
                                class: "px-4 py-1.5 rounded-full text-xs font-semibold border border-border hover:bg-accent transition cursor-pointer",
                                onclick: move |_| feed.retry_load_more.call(()),
                                "Retry Load More"
                            }
                        }
                    } else if *feed.loading_more.read() {
                        div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4 pt-2",
                            for i in 0..4 {
                                ProductCardSkeleton { key: "more-skel-{i}" }
                            }
                        }
                    } else if *feed.has_more.read() {
                        div { class: "text-center pt-2",
                            button {
                                r#type: "button",
                                class: "px-5 py-2 rounded-full text-xs font-semibold border border-border bg-card hover:bg-accent transition cursor-pointer",
                                onclick: move |_| feed.load_more.call(()),
                                "Load Older Listings"
                            }
                        }
                    }
                }

                // ── NBIP-01 Community Wishlists Rail (unfiltered view) ──
                if show_discovery_rails {
                    DomainBoardsRail {
                        domain: BoardDomainId::Wishlist,
                        heading: Some("Community Wishlists".to_string()),
                        subtitle: Some("Curated product wishlists pinned across Nostr".to_string()),
                        limit: 10,
                        hide_when_empty: true,
                    }
                }

                // ── Curated Collections Rail (unfiltered view) ──
                if show_discovery_rails && !spotlight_collections.is_empty() {
                    section { class: "pt-2 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            h2 { class: "text-sm font-bold text-foreground", "Curated Collections" }
                            Link {
                                to: crate::route_paths::shop_collections(),
                                class: "text-xs font-semibold text-primary hover:underline",
                                "All Collections"
                            }
                        }
                        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                            for col in spotlight_collections.iter() {
                                Link {
                                    key: "home-col-{col.coordinate}",
                                    to: crate::route_paths::shop_collection(&(col.naddr.clone())),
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
                                        p { class: "text-xs text-muted-foreground",
                                            {
                                                let count = col.products.len();
                                                tr_plural("marketplace.items", count as u64, &[("count", &count.to_string())])
                                            }
                                        }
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
                        to: crate::route_paths::shop_legacy(),
                        class: "hover:text-foreground hover:underline transition",
                        "Browse Legacy NIP-15 Stalls (Read-Only)"
                    }
                }
            }

            // ── Dynamic Faceted FilterSheet (wrapped in PanelErrorBoundary) ──
            if *filter_sheet_open.read() {
                PanelErrorBoundary { label: "marketplace filters",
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
                                    aria_label: "{tr(\"common.close\")}",
                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                    onclick: move |_| filter_sheet_open.set(false),
                                    CloseIcon { class: "w-4 h-4" }
                                }
                            }
                            div { class: "flex-1 overflow-y-auto scrollbar-minimal p-4 space-y-5 text-xs",
                                // Settlement Asset chips (`All / BTC / BCH / XSL / Fiat`; BCH & XSL feature-gated)
                                {
                                    let q_asset = q_for_sheet_asset.clone();
                                    let mut asset_choices = vec![
                                        (ShopAssetParam::All, tr("marketplace.all_assets")),
                                        (ShopAssetParam::Btc, "BTC".to_string()),
                                    ];
                                    #[cfg(feature = "bch")]
                                    asset_choices.push((ShopAssetParam::Bch, "BCH".to_string()));
                                    #[cfg(feature = "scruple")]
                                    asset_choices.push((ShopAssetParam::Xsl, "XSL".to_string()));
                                    asset_choices.push((ShopAssetParam::Fiat, "Fiat".to_string()));
                                    rsx! {
                                        div { class: "space-y-2",
                                            span { class: "font-semibold uppercase tracking-wider text-muted-foreground", "Settlement Asset" }
                                            div { class: "flex flex-wrap gap-1.5",
                                                for (choice, lbl) in asset_choices {
                                                    {
                                                        let q_c = q_asset.clone();
                                                        let is_sel = active_asset == choice;
                                                        rsx! {
                                                            button {
                                                                key: "asset-{choice.as_str()}",
                                                                r#type: "button",
                                                                class: if is_sel {
                                                                    "px-2.5 py-1.5 rounded-xl font-semibold bg-primary text-primary-foreground cursor-pointer"
                                                                } else {
                                                                    "px-2.5 py-1.5 rounded-xl font-medium border border-border bg-background hover:bg-accent cursor-pointer"
                                                                },
                                                                onclick: move |_| {
                                                                    let mut next = q_c.clone();
                                                                    next.asset = (choice != ShopAssetParam::All).then_some(choice);
                                                                    navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                                                },
                                                                "{lbl}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Product Format
                                div { class: "space-y-2",
                                    span { class: "font-semibold uppercase tracking-wider text-muted-foreground", "Product Format" }
                                    div { class: "grid grid-cols-3 gap-1.5",
                                        for (fmt, label) in [
                                            (ShopFormatParam::All, "All".to_string()),
                                            (ShopFormatParam::Physical, format!("Physical ({})", facets.physical_count)),
                                            (ShopFormatParam::Digital, format!("Digital ({})", facets.digital_count)),
                                        ] {
                                            {
                                                let q_f = q_for_sheet_fmt.clone();
                                                let active = query.fmt.unwrap_or(ShopFormatParam::All) == fmt;
                                                rsx! {
                                                    button {
                                                        key: "fmt-{label}",
                                                        r#type: "button",
                                                        class: if active {
                                                            "py-2 px-2 rounded-xl font-semibold bg-primary text-primary-foreground cursor-pointer"
                                                        } else {
                                                            "py-2 px-2 rounded-xl font-medium border border-border bg-background hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            let mut next = q_f.clone();
                                                            next.fmt = (fmt != ShopFormatParam::All).then_some(fmt);
                                                            navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                                        },
                                                        "{label}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Price Range (unit-aware across BTC/Fiat sats, BCH sats, and Scruple grains)
                                {
                                    let (range_title, min_ph, max_ph) = match active_asset {
                                        ShopAssetParam::Bch => ("Price Range (BCH sats)", "Min BCH sats", "Max BCH sats"),
                                        ShopAssetParam::Xsl => ("Price Range (grains)", "Min grains", "Max grains"),
                                        _ => ("Price Range (sats)", "Min sats", "Max sats"),
                                    };
                                    rsx! {
                                        div { class: "space-y-2",
                                            span { class: "font-semibold uppercase tracking-wider text-muted-foreground", "{range_title}" }
                                            div { class: "grid grid-cols-2 gap-2",
                                                input {
                                                    r#type: "number",
                                                    class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                                    placeholder: "{min_ph}",
                                                    value: "{min_price_input}",
                                                    oninput: move |evt| {
                                                        let v = evt.value();
                                                        min_price_input.set(v.clone());
                                                        let mut next = q_for_sheet_price.clone();
                                                        next.min_sats = v.trim().parse::<u64>().ok();
                                                        navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                                    },
                                                }
                                                input {
                                                    r#type: "number",
                                                    class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                                    placeholder: "{max_ph}",
                                                    value: "{max_price_input}",
                                                    oninput: move |evt| {
                                                        let v = evt.value();
                                                        max_price_input.set(v.clone());
                                                        let mut next = q_for_sheet_max.clone();
                                                        next.max_sats = v.trim().parse::<u64>().ok();
                                                        navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                                    },
                                                }
                                            }
                                            {
                                                #[cfg(any(feature = "bch", feature = "scruple"))]
                                                {
                                                    if active_asset == ShopAssetParam::All {
                                                        rsx! {
                                                            p { class: "text-[11px] text-muted-foreground",
                                                                "BCH listings convert via cached FX when available; unquoted BCH/XSL listings stay visible unless filtered by asset."
                                                            }
                                                        }
                                                    } else {
                                                        rsx! {}
                                                    }
                                                }
                                                #[cfg(not(any(feature = "bch", feature = "scruple")))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                        }
                                    }
                                }

                                // Preferred Shipping Destination (full ISO 3166-1 alpha-2 catalog)
                                div { class: "space-y-2",
                                    span { class: "font-semibold uppercase tracking-wider text-muted-foreground", "Ships To (Prioritized)" }
                                    select {
                                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground cursor-pointer",
                                        value: "{query.country.clone().unwrap_or_default()}",
                                        onchange: move |evt| {
                                            let val = evt.value();
                                            let mut next = q_for_sheet_country.clone();
                                            next.country = (!val.is_empty()).then_some(val);
                                            navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                        },
                                        option {
                                            value: "",
                                            selected: query.country.as_deref().unwrap_or("").is_empty(),
                                            "Any destination"
                                        }
                                        for (code, label) in ISO_COUNTRIES {
                                            option {
                                                key: "ctry-{code}",
                                                value: "{code}",
                                                selected: query.country.as_deref().unwrap_or("") == *code,
                                                "{label} ({code})"
                                            }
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
                                                    let q_cond = query.clone();
                                                    let active = query
                                                        .cond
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
                                                                let mut next = q_cond.clone();
                                                                next.cond = if active { None } else { Some(c.clone()) };
                                                                navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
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
                                if query.geo.is_some() {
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
                                                        "py-1.5 rounded-xl font-medium border border-border bg-background hover:bg-accent cursor-pointer"
                                                    },
                                                    onclick: move |_| geohash_precision.set(prec),
                                                    "{lbl}"
                                                }
                                            }
                                        }
                                    }
                                }

                                // Boolean toggles
                                div { class: "space-y-2.5 pt-2 border-t border-border/60",
                                    label { class: "flex items-center justify-between gap-2 cursor-pointer",
                                        span { class: "font-medium text-foreground", {tr("marketplace.in_stock")} }
                                        input {
                                            r#type: "checkbox",
                                            checked: query.instock,
                                            onchange: move |evt| {
                                                let mut next = q_for_sheet_instock.clone();
                                                next.instock = evt.checked();
                                                navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                            },
                                        }
                                    }
                                    label { class: "flex items-center justify-between gap-2 cursor-pointer",
                                        span { class: "font-medium text-foreground", "Reviewed Listings Only" }
                                        input {
                                            r#type: "checkbox",
                                            checked: query.reviewed,
                                            onchange: move |evt| {
                                                let mut next = q_for_sheet_reviewed.clone();
                                                next.reviewed = evt.checked();
                                                navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                            },
                                        }
                                    }
                                }
                            }
                            div { class: "p-4 border-t border-border flex items-center gap-2 shrink-0",
                                button {
                                    r#type: "button",
                                    class: "flex-1 py-2.5 rounded-xl text-xs font-semibold border border-border hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        let mut next = q_for_sheet_reset.clone();
                                        next.clear_facets();
                                        navigator.replace(crate::route_paths::shop_home_with_query(&(next).to_string()));
                                    },
                                    "Clear Filters"
                                }
                                button {
                                    r#type: "button",
                                    class: "flex-1 py-2.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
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
}
