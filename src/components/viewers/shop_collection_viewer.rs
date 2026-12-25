//! Shop Collection Viewer (NIP-99 Kind 30405) with Mutual-Acknowledgment Verification.

use crate::components::icons::{CheckCircleIcon, ShoppingBagIcon};
use crate::components::shop::{ProductCard, ProductCardSkeleton};
use crate::components::{ResilientImage, WotAuthorCue};
use crate::hooks::use_stale_guard;
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::routes::Route;
use crate::stores::{nostr_client, profiles, shop_store};
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::{Product, ProductCollection};
use dioxus::prelude::*;
use nostr::prelude::ToBech32;
use nostrblue_protocol::nip99_commerce::verify_collection_products;
use std::collections::HashMap;

#[component]
pub fn ShopCollectionViewer(naddr: String) -> Element {
    let mut collection = use_signal(|| None::<ProductCollection>);
    let mut products = use_signal(Vec::<Product>::new);
    let mut loading = use_signal(|| true);
    let mut products_loading = use_signal(|| false);
    let mut show_unverified = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let load_guard = use_stale_guard();

    use_effect(use_reactive(&naddr, move |naddr| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = load_guard.bump();
        collection.set(None);
        products.set(Vec::new());
        loading.set(true);
        products_loading.set(false);
        error.set(None);

        spawn(async move {
            crate::services::btc_price::ensure_prices_fresh().await;
            match shop_store::fetch_collection_by_naddr(&naddr).await {
                Ok(Some(c)) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    let pk = c.pubkey.clone();
                    collection.set(Some(c.clone()));
                    loading.set(false);
                    products_loading.set(true);
                    let (prod_res, _) = futures::join!(
                        shop_store::fetch_collection_products(&c),
                        profiles::fetch_profile(pk)
                    );
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    if let Ok(p) = prod_res {
                        products.set(p);
                    }
                    products_loading.set(false);
                }
                Ok(None) => {
                    if !load_guard.is_stale(stamp) {
                        error.set(Some("Collection not found".to_string()));
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if !load_guard.is_stale(stamp) {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader { active_tab: ShopHubTab::Collections }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-6",
                if *loading.read() {
                    div { class: "space-y-4 animate-pulse",
                        div { class: "h-48 rounded-2xl bg-muted/60" }
                        div { class: "grid grid-cols-2 sm:grid-cols-4 gap-4",
                            for i in 0..4 {
                                ProductCardSkeleton { key: "cs-{i}" }
                            }
                        }
                    }
                } else if let Some(ref err) = *error.read() {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                        ShoppingBagIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                        p { class: "text-sm font-semibold text-foreground", "{err}" }
                        Link {
                            to: Route::ShopCollections {},
                            class: "inline-flex px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground",
                            "All Collections"
                        }
                    }
                } else if let Some(col) = collection.read().clone() {
                    {
                        let prof = profiles::get_profile_tracked(&col.pubkey);
                        let author_name = prof
                            .as_ref()
                            .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| truncate_pubkey(&col.pubkey));
                        let author_npub = nostr::key::PublicKey::from_hex(&col.pubkey)
                            .ok()
                            .and_then(|pk| pk.to_bech32().ok())
                            .unwrap_or_else(|| col.pubkey.clone());

                        let by_coord: HashMap<String, Product> = products
                            .read()
                            .iter()
                            .map(|p| (p.coordinate.clone(), p.clone()))
                            .collect();
                        let split = verify_collection_products(
                            &col.coordinate,
                            &col.pubkey,
                            &col.products,
                            |coord| {
                                by_coord
                                    .get(coord)
                                    .map(|p| (p.pubkey.clone(), p.collections.clone()))
                            },
                        );
                        let verified_products: Vec<Product> = split
                            .verified_coordinates
                            .iter()
                            .filter_map(|c| by_coord.get(c).cloned())
                            .collect();
                        let unverified_products: Vec<Product> = split
                            .unverified_coordinates
                            .iter()
                            .filter_map(|c| by_coord.get(c).cloned())
                            .collect();

                        rsx! {
                            section { class: "rounded-3xl border border-border/80 bg-card overflow-hidden",
                                if let Some(ref img) = col.image {
                                    div { class: "aspect-[3/1] bg-muted/40 overflow-hidden",
                                        ResilientImage {
                                            url: img.clone(),
                                            alt: col.title.clone(),
                                            class: "w-full h-full object-cover".to_string(),
                                        }
                                    }
                                }
                                div { class: "p-5 space-y-2.5",
                                    div { class: "flex flex-wrap items-center justify-between gap-2",
                                        h1 { class: "text-xl sm:text-2xl font-bold text-foreground",
                                            "{col.title}"
                                        }
                                        span { class: "inline-flex items-center gap-1 text-xs font-medium px-2.5 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                            CheckCircleIcon { class: "w-3.5 h-3.5" }
                                            "{verified_products.len()} verified items"
                                        }
                                    }
                                    if let Some(ref desc) = col.description.as_ref().or(col.summary.as_ref()) {
                                        p { class: "text-sm text-muted-foreground max-w-2xl", "{desc}" }
                                    }
                                    div { class: "flex items-center gap-2 text-xs text-muted-foreground pt-1",
                                        span { "Curated by" }
                                        Link {
                                            to: Route::ShopStorefront { npub: author_npub },
                                            class: "font-semibold text-foreground hover:text-primary transition inline-flex items-center gap-1",
                                            "{author_name}"
                                            WotAuthorCue { author_pubkey: col.pubkey.clone() }
                                        }
                                    }
                                }
                            }

                            if *products_loading.read() {
                                div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                                    for i in 0..4 {
                                        ProductCardSkeleton { key: "cpl-{i}" }
                                    }
                                }
                            } else if verified_products.is_empty() && unverified_products.is_empty() {
                                div { class: "rounded-2xl border border-border bg-card p-10 text-center text-sm text-muted-foreground",
                                    "No items could be loaded for this collection yet."
                                }
                            } else {
                                if !verified_products.is_empty() {
                                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                                        for prod in verified_products.iter() {
                                            ProductCard {
                                                key: "vc-{prod.naddr}",
                                                product: prod.clone(),
                                                show_merchant: true,
                                                show_quick_add: true,
                                            }
                                        }
                                    }
                                }
                                if !unverified_products.is_empty() {
                                    div { class: "pt-4 border-t border-border/60 space-y-3",
                                        div { class: "flex items-center justify-between gap-2 text-xs text-muted-foreground",
                                            span {
                                                "{unverified_products.len()} third-party listing(s) in this collection haven't mutually acknowledged inclusion."
                                            }
                                            button {
                                                r#type: "button",
                                                class: "text-primary font-semibold hover:underline cursor-pointer",
                                                onclick: move |_| show_unverified.with_mut(|v| *v = !*v),
                                                if *show_unverified.read() { "Hide" } else { "Show anyway" }
                                            }
                                        }
                                        if *show_unverified.read() {
                                            div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4 opacity-85",
                                                for prod in unverified_products.iter() {
                                                    ProductCard {
                                                        key: "uc-{prod.naddr}",
                                                        product: prod.clone(),
                                                        show_merchant: true,
                                                        show_quick_add: true,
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
