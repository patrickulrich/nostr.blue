//! Marketplace Search (`/marketplace/search?:q`).
//!
//! Combines NIP-50 search relays + local catalog fallback with dynamic
//! facets, Geohash proximity filtering, Web of Trust toggle, and Product Family cards.

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::SearchIcon;
use crate::components::shop::{ProductCard, ProductCardSkeleton};
use crate::hooks::use_stale_guard;
use crate::stores::social::wot_store::{self, TrustVerdict};
use crate::stores::{nostr_client, profiles, shop_store};
use crate::utils::nip99::Product;
use dioxus::prelude::*;

fn is_wot_trusted(pk: &str) -> bool {
    if !wot_store::is_wot_active() {
        return true;
    }
    let v = wot_store::get_trust_snapshot(pk).verdict(wot_store::configured_min_score());
    matches!(
        v,
        TrustVerdict::SelfUser
            | TrustVerdict::DirectFollow { .. }
            | TrustVerdict::SecondHop { .. }
            | TrustVerdict::Nip85Trusted { .. }
    )
}

#[component]
pub fn ShopSearch(q: String) -> Element {
    let mut query = use_signal(move || q);
    let mut results = use_signal(Vec::<Product>::new);
    let mut loading = use_signal(|| true);
    let mut wot_only = use_signal(|| false);
    let mut geohash_filter = use_signal(|| Option::<(String, String)>::None);
    let mut sort_by = use_signal(|| shop_store::ProductSortBy::FreshDiverse);
    let load_guard = use_stale_guard();

    let active_q = query.read().clone();
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive((&client_ready, &active_q), move |(ready, q_str): (bool, String)| {
        if !ready {
            return;
        }
        let stamp = load_guard.bump();
        loading.set(true);
        spawn(async move {
            spawn(async {
                crate::services::btc_price::ensure_prices_fresh().await;
            });
            let trimmed = q_str.trim().to_string();
            let fetched = if trimmed.is_empty() {
                shop_store::fetch_all_products().await
            } else {
                shop_store::search_products(&trimmed, 120).await
            };
            if load_guard.current() != stamp {
                return;
            }
            if let Ok(list) = fetched {
                let pks: Vec<String> = list.iter().map(|p| p.pubkey.clone()).take(32).collect();
                spawn(async move {
                    let _ = profiles::fetch_profiles_batch(pks).await;
                });
                results.set(list);
            }
            loading.set(false);
        });
    }));

    let families = {
        let filter_state = shop_store::ShopFilterState {
            search_query: {
                let t = query.read().trim().to_string();
                (!t.is_empty()).then_some(t)
            },
            geohash_prefix: geohash_filter.read().as_ref().map(|(g, _)| g.clone()),
            geohash_precision: 4,
            wot_only: *wot_only.read(),
            ..Default::default()
        };
        let mut list = shop_store::filter_products_with_wot(
            &results.read(),
            &filter_state,
            Some(is_wot_trusted),
        );
        shop_store::sort_products(&mut list, *sort_by.read());
        shop_store::group_products_into_families(list)
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader {
                active_tab: ShopHubTab::Discover,
                wot_only: Some(*wot_only.read()),
                on_toggle_wot: Some(EventHandler::new(move |_| wot_only.with_mut(|v| *v = !*v))),
                around_me_label: geohash_filter.read().as_ref().map(|(_, l)| l.clone()),
                on_select_geohash: Some(EventHandler::new(move |val| geohash_filter.set(val))),
                initial_search: query.read().clone(),
                on_search_change: Some(EventHandler::new(move |val| query.set(val))),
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
                    h1 { class: "text-lg font-bold text-foreground",
                        if query.read().trim().is_empty() {
                            "Browse Marketplace"
                        } else {
                            "Results for \"{query.read().trim()}\""
                        }
                    }
                    div { class: "flex items-center gap-2",
                        span { class: "text-xs text-muted-foreground", "{families.len()} listings" }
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
                            option { value: "price_low", "Price: Low → High" }
                            option { value: "price_high", "Price: High → Low" }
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
            }
        }
    }
}
