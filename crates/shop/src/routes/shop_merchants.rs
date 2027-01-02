//! Merchants Directory (`/marketplace/merchants`).
//!
//! Searchable, Web-of-Trust-ranked directory of active NIP-99 merchants with
//! verified `Nip05Badge`, product previews, category pills, review stats, and
//! direct links to each merchant's Storefront (`/marketplace/store/:npub`).

use nostrblue_protocol::CompactSortExt;
use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{ShoppingBagIcon, StarFilledIcon, UsersIcon};
use crate::components::{Nip05Badge, ResilientImage, WotAuthorCue};
use crate::hooks::use_stale_guard;
use crate::stores::{nostr_client, profiles, shop_store};
use crate::utils::format::format_npub_short;
use crate::utils::nip99::{Product, ProductType};
use dioxus::prelude::*;
use nostr::prelude::ToBech32;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
struct MerchantDirectoryEntry {
    pubkey: String,
    npub: String,
    product_count: usize,
    preview_images: Vec<String>,
    top_categories: Vec<String>,
    trust_rank: Option<usize>,
    latest_listing_ts: u64,
    avg_rating: Option<f64>,
}

#[component]
pub fn ShopMerchants() -> Element {
    let mut products = use_signal(Vec::<Product>::new);
    let mut trusted_ranks = use_signal(HashMap::<String, usize>::new);
    let mut loading = use_signal(|| true);
    let mut wot_only = use_signal(|| false);
    let mut query = use_signal(String::new);
    let load_guard = use_stale_guard();

    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = load_guard.bump();
        loading.set(true);
        spawn(async move {
            spawn(async {
                crate::services::btc_price::ensure_prices_fresh().await;
            });
            let (prod_res, trust_res) = futures::join!(
                shop_store::fetch_all_products(),
                shop_store::fetch_trusted_merchants(None, 80, false)
            );
            if load_guard.is_stale(stamp) {
                return;
            }
            if let Ok(list) = prod_res {
                let mut pks: Vec<String> = list.iter().map(|p| p.pubkey.clone()).collect();
                pks.sort();
                pks.dedup();
                let prefetch: Vec<String> = pks.into_iter().take(48).collect();
                spawn(async move {
                    let _ = profiles::fetch_profiles_batch(prefetch).await;
                });
                products.set(list);
            }
            if let Ok(snap) = trust_res {
                trusted_ranks.set(snap.rank_by_pubkey);
            }
            loading.set(false);
        });
    });

    let entries: Vec<MerchantDirectoryEntry> = {
        let all = products.read();
        let ranks = trusted_ranks.read();
        let wot_filter = *wot_only.read();
        let q = query.read().trim().to_ascii_lowercase();

        let mut by_merchant: HashMap<String, Vec<&Product>> = HashMap::new();
        // Exclude `ProductType::Variation` child listings so variations are not
        // double-counted alongside their parent listing (`CM-READ-09`).
        for p in all
            .iter()
            .filter(|p| p.is_visible() && p.product_type != ProductType::Variation)
        {
            by_merchant.entry(p.pubkey.clone()).or_default().push(p);
        }

        let mut list: Vec<MerchantDirectoryEntry> = by_merchant
            .into_iter()
            .filter(|(pk, _)| !wot_filter || shop_store::is_wot_trusted(pk))
            .filter_map(|(pk, mut items)| {
                items.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
                let prof = profiles::get_profile_tracked(&pk);
                let name = prof
                    .as_ref()
                    .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let about = prof
                    .as_ref()
                    .and_then(|p| p.about.clone())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if !q.is_empty()
                    && !name.contains(&q)
                    && !about.contains(&q)
                    && !items.iter().any(|p| {
                        p.title.to_ascii_lowercase().contains(&q)
                            || p.categories
                                .iter()
                                .any(|c| c.to_ascii_lowercase().contains(&q))
                    })
                {
                    return None;
                }

                let preview_images: Vec<String> = items
                    .iter()
                    .filter_map(|p| p.images.first().map(|i| i.url.clone()))
                    .take(3)
                    .collect();
                let mut cat_counts: HashMap<String, usize> = HashMap::new();
                let mut rating_sum = 0.0;
                let mut rating_n = 0usize;
                for p in &items {
                    for c in &p.categories {
                        let cl = c.trim().to_ascii_lowercase();
                        if !cl.is_empty() && cl.len() <= 24 {
                            *cat_counts.entry(cl).or_insert(0) += 1;
                        }
                    }
                    if let Some(r) = shop_store::get_product_average_rating(&p.coordinate) {
                        rating_sum += r;
                        rating_n += 1;
                    }
                }
                let mut cats: Vec<(String, usize)> = cat_counts.into_iter().collect();
                cats.sort_compact_by_key(|(_, c)| std::cmp::Reverse(*c));
                let top_categories: Vec<String> = cats.into_iter().take(3).map(|(k, _)| k).collect();
                let npub = nostr::key::PublicKey::from_hex(&pk)
                    .ok()
                    .and_then(|k| k.to_bech32().ok())
                    .unwrap_or_else(|| pk.clone());

                Some(MerchantDirectoryEntry {
                    trust_rank: ranks.get(&pk.to_ascii_lowercase()).copied(),
                    latest_listing_ts: items.first().map(|p| p.created_at).unwrap_or(0),
                    product_count: items.len(),
                    preview_images,
                    top_categories,
                    avg_rating: (rating_n > 0).then(|| rating_sum / rating_n as f64),
                    pubkey: pk,
                    npub,
                })
            })
            .collect();

        list.sort_compact_by(|a, b| {
            let ra = a.trust_rank.unwrap_or(usize::MAX);
            let rb = b.trust_rank.unwrap_or(usize::MAX);
            let a_wot = shop_store::is_wot_trusted(&a.pubkey);
            let b_wot = shop_store::is_wot_trusted(&b.pubkey);
            b_wot
                .cmp(&a_wot)
                .then_with(|| ra.cmp(&rb))
                .then_with(|| b.product_count.cmp(&a.product_count))
                .then_with(|| b.latest_listing_ts.cmp(&a.latest_listing_ts))
        });
        list
    };

    rsx! {
        document::Title { "Merchants · Marketplace · nostr.blue" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader {
                active_tab: ShopHubTab::Merchants,
                wot_only: Some(*wot_only.read()),
                on_toggle_wot: move |_| {
                    wot_only.with_mut(|v| *v = !*v);
                },
                initial_search: query.read().clone(),
                on_search_change: move |val| query.set(val),
            }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-6",
                div { class: "flex flex-wrap items-end justify-between gap-3",
                    div {
                        h1 { class: "text-xl font-bold text-foreground", "Merchants Directory" }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Independent Nostr storefronts ranked by your Web of Trust and active catalog."
                        }
                    }
                    span { class: "text-xs font-medium px-2.5 py-1 rounded-full bg-muted text-muted-foreground tabular-nums",
                        "{entries.len()} storefronts"
                    }
                }

                if *loading.read() && entries.is_empty() {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                        for i in 0..6 {
                            div {
                                key: "m-skel-{i}",
                                class: "rounded-2xl border border-border bg-card p-4 space-y-3 animate-pulse",
                                div { class: "flex items-center gap-3",
                                    div { class: "w-11 h-11 rounded-full bg-muted" }
                                    div { class: "space-y-1.5 flex-1",
                                        div { class: "h-4 bg-muted rounded w-1/2" }
                                        div { class: "h-3 bg-muted rounded w-1/3" }
                                    }
                                }
                                div { class: "grid grid-cols-3 gap-1.5",
                                    div { class: "aspect-square rounded-lg bg-muted" }
                                    div { class: "aspect-square rounded-lg bg-muted" }
                                    div { class: "aspect-square rounded-lg bg-muted" }
                                }
                            }
                        }
                    }
                } else if entries.is_empty() {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                        UsersIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                        h2 { class: "text-base font-semibold text-foreground", "No storefronts match" }
                        p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                            if *wot_only.read() {
                                "No merchants in your current Web of Trust filter matched. Toggle WoT off to browse all global storefronts."
                            } else {
                                "Try clearing your search term or check back once relays finish syncing."
                            }
                        }
                    }
                } else {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                        for entry in entries.iter() {
                            {
                                let prof = profiles::get_profile_tracked(&entry.pubkey);
                                let name = prof
                                    .as_ref()
                                    .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| format_npub_short(&entry.pubkey));
                                let picture = prof.as_ref().and_then(|p| p.picture.clone());
                                let nip05 = prof.as_ref().and_then(|p| p.nip05.clone());
                                let has_lightning = prof
                                    .as_ref()
                                    .and_then(|p| p.lud16.as_deref())
                                    .is_some_and(|s| !s.trim().is_empty());
                                rsx! {
                                    Link {
                                        key: "merch-{entry.pubkey}",
                                        to: crate::route_paths::shop_storefront(&(entry.npub.clone())),
                                        class: "group rounded-2xl border border-border/80 bg-card hover:border-primary/50 hover:shadow-md p-4 flex flex-col gap-3.5 transition",
                                        div { class: "flex items-start gap-3",
                                            if let Some(ref pic) = picture {
                                                img {
                                                    src: "{pic}",
                                                    alt: "{name}",
                                                    class: "w-11 h-11 rounded-full object-cover shrink-0 bg-muted border border-border/60",
                                                    loading: "lazy",
                                                }
                                            } else {
                                                div { class: "w-11 h-11 rounded-full bg-primary/12 text-primary font-bold text-sm flex items-center justify-center shrink-0",
                                                    "{name.chars().next().unwrap_or('S').to_uppercase()}"
                                                }
                                            }
                                            div { class: "flex-1 min-w-0",
                                                div { class: "flex items-center gap-1.5",
                                                    h2 { class: "text-sm font-bold text-foreground group-hover:text-primary truncate transition",
                                                        "{name}"
                                                    }
                                                    WotAuthorCue { author_pubkey: entry.pubkey.clone() }
                                                }
                                                if let Some(ref n05) = nip05 {
                                                    div { class: "text-[11px] text-muted-foreground truncate",
                                                        Nip05Badge {
                                                            pubkey: entry.pubkey.clone(),
                                                            nip05: n05.clone(),
                                                            show_address: true,
                                                        }
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-2 mt-1 text-[11px] text-muted-foreground",
                                                    span { class: "font-medium text-foreground tabular-nums",
                                                        "{entry.product_count} listings"
                                                    }
                                                    if let Some(r) = entry.avg_rating {
                                                        span { class: "inline-flex items-center gap-0.5 text-foreground tabular-nums",
                                                            StarFilledIcon { class: "w-3 h-3 text-amber-500" }
                                                            {format!("{:.1}", r * 5.0)}
                                                        }
                                                    }
                                                    if has_lightning {
                                                        span { class: "px-1.5 py-0.5 rounded bg-amber-500/10 text-amber-700 dark:text-amber-300 font-medium",
                                                            "Lightning"
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // 3-thumbnail showcase
                                        div { class: "grid grid-cols-3 gap-1.5",
                                            for idx in 0..3 {
                                                if let Some(url) = entry.preview_images.get(idx) {
                                                    div {
                                                        key: "prev-{idx}",
                                                        class: "aspect-square rounded-lg overflow-hidden bg-muted/50",
                                                        ResilientImage {
                                                            url: url.clone(),
                                                            alt: "{name} item".to_string(),
                                                            class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                                                        }
                                                    }
                                                } else {
                                                    div {
                                                        key: "empty-{idx}",
                                                        class: "aspect-square rounded-lg bg-muted/30 flex items-center justify-center text-muted-foreground/30",
                                                        ShoppingBagIcon { class: "w-4 h-4" }
                                                    }
                                                }
                                            }
                                        }

                                        if !entry.top_categories.is_empty() {
                                            div { class: "flex flex-wrap gap-1.5",
                                                for cat in entry.top_categories.iter() {
                                                    span {
                                                        key: "{cat}",
                                                        class: "text-[10px] px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                        "#{cat}"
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
