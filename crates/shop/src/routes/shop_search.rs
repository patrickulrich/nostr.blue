//! Marketplace Search (`/marketplace/search?:q`).
//!
//! Combines 0ms local database FTS (`query_local_fts_products`) with debounced
//! progressive NIP-50 relay streaming (`stream_search_products`), shared WoT
//! filtering, Geohash proximity filtering, and Product Family cards.

use nostrblue_protocol::CompactSortExt;
use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::SearchIcon;
use crate::components::shop::{ProductCardSkeleton, ProductGridCardRow};
use crate::hooks::use_stale_guard;
use crate::stores::{nostr_client, profiles, shop_store};
use crate::utils::nip99::Product;
use dioxus::prelude::*;
use std::collections::HashMap;

#[component]
pub fn ShopSearch(q: String) -> Element {
    let initial_q = q.clone();
    let mut query = use_signal(move || initial_q);
    let mut results = use_signal(Vec::<Product>::new);
    let mut loading = use_signal(|| true);
    let mut streaming = use_signal(|| false);
    let mut wot_only = use_signal(|| false);
    let mut geohash_filter = use_signal(|| Option::<(String, String)>::None);
    let mut geohash_precision = use_signal(|| 4usize);
    let mut sort_by = use_signal(|| shop_store::ProductSortBy::FreshDiverse);
    let load_guard = use_stale_guard();

    // Sync route query prop when navigating between search terms
    use_effect(use_reactive(&q, move |next| {
        if *query.peek() != next {
            query.set(next);
        }
    }));

    let active_q = query.read().clone();
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&client_ready, &active_q),
        move |(ready, q_str): (bool, String)| {
            if !ready {
                return;
            }
            let stamp = load_guard.bump();
            loading.set(true);
            streaming.set(false);
            spawn(async move {
                spawn(async {
                    crate::services::btc_price::ensure_prices_fresh().await;
                });
                let trimmed = q_str.trim().to_string();
                if trimmed.is_empty() {
                    if let Ok(cached) = shop_store::query_products_db_cache().await
                        && !cached.is_empty()
                        && !load_guard.is_stale(stamp)
                    {
                        results.set(cached);
                        loading.set(false);
                    }
                    if let Ok(list) = shop_store::fetch_all_products().await
                        && !load_guard.is_stale(stamp)
                    {
                        let pks: Vec<String> =
                            list.iter().map(|p| p.pubkey.clone()).take(32).collect();
                        spawn(async move {
                            let _ = profiles::fetch_profiles_batch(pks).await;
                        });
                        results.set(list);
                    }
                    if !load_guard.is_stale(stamp) {
                        loading.set(false);
                    }
                    return;
                }

                // Phase 1: Instant 0ms local FTS paint
                if let Ok(local_hits) = shop_store::query_local_fts_products(&trimmed, 80).await
                    && !load_guard.is_stale(stamp)
                    && !local_hits.is_empty()
                {
                    results.set(local_hits);
                    loading.set(false);
                }

                // Debounce relay NIP-50 stream to avoid per-keystroke relay spam
                crate::platform::timer::sleep_ms(280).await;
                if load_guard.is_stale(stamp) {
                    return;
                }

                streaming.set(true);
                let mut merged: HashMap<String, Product> = HashMap::new();
                for p in results.peek().iter() {
                    let key = shop_store::normalize_shop_coord(&p.coordinate);
                    merged
                        .entry(key)
                        .and_modify(|cur| {
                            if shop_store::is_newer_replaceable(
                                p.created_at,
                                &p.event_id,
                                cur.created_at,
                                &cur.event_id,
                            ) {
                                *cur = p.clone();
                            }
                        })
                        .or_insert_with(|| p.clone());
                }

                let stream_res = shop_store::stream_search_products(&trimmed, 120, |prod| {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    let key = shop_store::normalize_shop_coord(&prod.coordinate);
                    let replace = merged.get(&key).is_none_or(|cur| {
                        shop_store::is_newer_replaceable(
                            prod.created_at,
                            &prod.event_id,
                            cur.created_at,
                            &cur.event_id,
                        )
                    });
                    if replace {
                        merged.insert(key, prod);
                        let mut snapshot: Vec<Product> = merged.values().cloned().collect();
                        snapshot.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
                        results.set(snapshot);
                        loading.set(false);
                    }
                })
                .await;

                if load_guard.is_stale(stamp) {
                    return;
                }

                if let Ok(final_list) = stream_res {
                    for prod in final_list {
                        let key = shop_store::normalize_shop_coord(&prod.coordinate);
                        let replace = merged.get(&key).is_none_or(|cur| {
                            shop_store::is_newer_replaceable(
                                prod.created_at,
                                &prod.event_id,
                                cur.created_at,
                                &cur.event_id,
                            )
                        });
                        if replace {
                            merged.insert(key, prod);
                        }
                    }
                    let mut final_vec: Vec<Product> = merged.into_values().collect();
                    final_vec.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
                    let pks: Vec<String> =
                        final_vec.iter().map(|p| p.pubkey.clone()).take(32).collect();
                    spawn(async move {
                        let _ = profiles::fetch_profiles_batch(pks).await;
                    });
                    results.set(final_vec);
                }
                loading.set(false);
                streaming.set(false);
            });
        },
    ));

    let families = {
        let filter_state = shop_store::ShopFilterState {
            search_query: {
                let t = query.read().trim().to_string();
                (!t.is_empty()).then_some(t)
            },
            geohash_prefix: geohash_filter.read().as_ref().map(|(g, _)| g.clone()),
            geohash_precision: *geohash_precision.read(),
            wot_only: *wot_only.read(),
            ..Default::default()
        };
        let mut list = shop_store::filter_products_with_wot(
            &results.read(),
            &filter_state,
            Some(shop_store::is_wot_trusted),
        );
        shop_store::sort_products(&mut list, *sort_by.read());
        shop_store::group_products_into_families(list)
    };

    let page_title = if query.read().trim().is_empty() {
        "Search Marketplace · nostr.blue".to_string()
    } else {
        format!("Search: {} · Marketplace · nostr.blue", query.read().trim())
    };

    rsx! {
        document::Title { "{page_title}" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader {
                active_tab: ShopHubTab::Discover,
                wot_only: Some(*wot_only.read()),
                on_toggle_wot: move |_| wot_only.with_mut(|v| *v = !*v),
                around_me_label: geohash_filter.read().as_ref().map(|(_, l)| l.clone()),
                on_select_geohash: move |val| geohash_filter.set(val),
                geohash_precision: Some(*geohash_precision.read()),
                on_select_precision: move |prec| geohash_precision.set(prec),
                initial_search: query.read().clone(),
                on_search_change: move |val| query.set(val),
            }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-5",
                // Mobile search box
                div { class: "md:hidden relative",
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2" }
                    input {
                        r#type: "search",
                        class: "w-full pl-9 pr-3 py-2.5 rounded-xl border border-border bg-card text-sm",
                        placeholder: "Search products, stores, tags...",
                        value: "{query}",
                        oninput: move |evt| query.set(evt.value()),
                    }
                }

                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        h1 { class: "text-lg font-bold text-foreground",
                            if query.read().trim().is_empty() {
                                "Browse Marketplace"
                            } else {
                                "Results for \"{query.read().trim()}\""
                            }
                        }
                        if *streaming.read() {
                            span { class: "text-[11px] px-2 py-0.5 rounded-full bg-primary/10 text-primary font-medium animate-pulse",
                                "Searching relays..."
                            }
                        }
                    }
                    div { class: "flex items-center gap-2",
                        span { class: "text-xs text-muted-foreground tabular-nums", "{families.len()} listings" }
                        select {
                            class: "px-2.5 py-1 rounded-lg border border-border bg-card text-xs",
                            onchange: move |evt| {
                                let next = match evt.value().as_str() {
                                    "newest" => shop_store::ProductSortBy::Newest,
                                    "price_low" => shop_store::ProductSortBy::PriceLow,
                                    "price_high" => shop_store::ProductSortBy::PriceHigh,
                                    _ => shop_store::ProductSortBy::FreshDiverse,
                                };
                                sort_by.set(next);
                            },
                            option { value: "fresh", "Fresh & Diverse" }
                            option { value: "newest", "Newest" }
                            option { value: "price_low", "Price: Low to High" }
                            option { value: "price_high", "Price: High to Low" }
                        }
                    }
                }

                if *loading.read() && families.is_empty() {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                        for i in 0..8 {
                            ProductCardSkeleton { key: "sr-skel-{i}" }
                        }
                    }
                } else if families.is_empty() {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-2",
                        SearchIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                        p { class: "text-sm font-semibold text-foreground", "No matching listings found" }
                        p { class: "text-xs text-muted-foreground", "Try different keywords or relax active location/WoT filters." }
                    }
                } else {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                        for family in families.iter() {
                            ProductGridCardRow {
                                key: "{family.family_key}",
                                product: family.lowest_price_variant().clone(),
                                show_merchant: true,
                                variant_count: family.variant_count(),
                                from_price_prefix: family.has_price_range(),
                                family_variants: family.variants.clone(),
                            }
                        }
                    }
                }
            }
        }
    }
}
