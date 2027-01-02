//! Shop Cart - Shopping cart view with multi-merchant support
use crate::components::icons::{
    AlertTriangleIcon, InfoIcon, ShoppingBagIcon, ZapIcon,
};
use crate::components::shop::{CartItemCard, CartSummary};
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::stores::profiles::{self, Profile};
use crate::stores::shop_store::{
    clear_cart, get_cart_count, remove_from_cart, update_cart_quantity, CART_ITEMS,
    CART_TOTAL_BCH_SATS, CART_TOTAL_GRAINS, CART_TOTAL_SATS,
};
use crate::utils::format::{format_sats_with_separator, truncate_id};
use crate::utils::nip99::CartItem;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr_plural;
use std::collections::HashMap;

/// Shopping cart page
#[component]
pub fn ShopCart() -> Element {
    let cart_items = CART_ITEMS.read();
    let total_sats = *CART_TOTAL_SATS.read();
    let total_grains = *CART_TOTAL_GRAINS.read();
    let total_bch_sats = *CART_TOTAL_BCH_SATS.read();
    let item_count = get_cart_count();
    let merchant_groups: HashMap<String, Vec<CartItem>> = {
        let mut groups: HashMap<String, Vec<CartItem>> = HashMap::new();
        for item in cart_items.iter() {
            groups
                .entry(item.product.pubkey.clone())
                .or_default()
                .push(item.clone());
        }
        groups
    };
    let mut merchant_profiles = use_signal(HashMap::<String, Profile>::new);
    let mut profiles_fetched = use_signal(|| false);
    let pubkeys: Vec<String> = merchant_groups.keys().cloned().collect();
    use_effect(move || {
        if *profiles_fetched.peek() || pubkeys.is_empty() {
            return;
        }
        profiles_fetched.set(true);
        let pks = pubkeys.clone();
        spawn(async move {
            let fetch_futures = pks.iter().map(|pk| {
                let pk = pk.clone();
                async move {
                    profiles::fetch_profile(pk.clone())
                        .await
                        .ok()
                        .map(|p| (pk, p))
                }
            });
            let results = futures::future::join_all(fetch_futures).await;
            for result in results.into_iter().flatten() {
                merchant_profiles.write().insert(result.0, result.1);
            }
        });
    });
    let has_multiple_merchants = merchant_groups.len() > 1;
    rsx! {
        div { class: "min-h-screen pb-mobile-shell",
            ShopHeader {
                active_tab: ShopHubTab::Other,
                back_to: Some(crate::route_paths::shop_home().into()),
                compact_title: Some("Shopping Cart".to_string()),
            }
            div { class: "max-w-3xl mx-auto p-4 space-y-5",
                div { class: "flex items-center justify-between gap-3",
                    h1 { class: "text-xl font-bold text-foreground", "Shopping Cart" }
                    if !cart_items.is_empty() {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-destructive hover:underline cursor-pointer",
                            onclick: move |_| clear_cart(),
                            "Clear All"
                        }
                    }
                }
                if cart_items.is_empty() {
                    div { class: "rounded-2xl border border-border/80 bg-card text-center py-12 px-6 space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                            ShoppingBagIcon { class: "w-7 h-7" }
                        }
                        div { class: "space-y-1",
                            h2 { class: "text-lg font-bold text-foreground", "Your Cart is Empty" }
                            p { class: "text-sm text-muted-foreground",
                                "Add products to your cart to see them here"
                            }
                        }
                        Link {
                            to: crate::route_paths::shop_home(),
                            class: "inline-flex items-center gap-2 px-6 py-2.5 bg-primary hover:bg-primary/90 text-primary-foreground rounded-full transition text-sm font-semibold",
                            "Browse Products"
                        }
                    }
                } else {
                    div { class: "space-y-5",
                        if has_multiple_merchants {
                            div { class: "bg-primary/10 border border-primary/30 rounded-2xl p-4 text-sm",
                                div { class: "flex items-center gap-2.5",
                                    InfoIcon { class: "w-4 h-4 text-primary shrink-0" }
                                    span {
                                        "Your cart contains items from "
                                        strong { "{merchant_groups.len()} merchants" }
                                        ". Separate orders will be placed with each."
                                    }
                                }
                            }
                        }
                        for (merchant_pk , items) in merchant_groups.iter() {
                            MerchantCartGroup {
                                key: "{merchant_pk}",
                                merchant_pubkey: merchant_pk.clone(),
                                items: items.clone(),
                                profile: merchant_profiles.read().get(merchant_pk).cloned(),
                                show_header: has_multiple_merchants,
                            }
                        }
                        CartSummary { total_sats, total_grains, total_bch_sats, item_count }
                        Link {
                            to: crate::route_paths::shop_checkout(),
                            class: "block w-full py-3.5 bg-primary hover:bg-primary/90 text-primary-foreground rounded-2xl text-center font-semibold transition",
                            "Proceed to Checkout"
                        }
                        div { class: "text-center",
                            Link {
                                to: crate::route_paths::shop_home(),
                                class: "text-sm text-muted-foreground hover:text-foreground transition",
                                "Continue Shopping"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A group of cart items from a single merchant
#[component]
fn MerchantCartGroup(
    merchant_pubkey: String,
    items: Vec<CartItem>,
    profile: Option<Profile>,
    show_header: bool,
) -> Element {
    let subtotal_sats: u64 = items
        .iter()
        .filter(|item| !item.product.price.is_scruple() && !item.product.price.is_bch())
        .map(|item| crate::stores::shop_store::calculate_item_total_sats(item).unwrap_or(0))
        .sum();
    let subtotal_grains: u64 = items
        .iter()
        .filter(|item| item.product.price.is_scruple())
        .map(|item| crate::stores::shop_store::calculate_item_total_grains(item).unwrap_or(0))
        .sum();
    let subtotal_bch_sats: u64 = items
        .iter()
        .filter(|item| item.product.price.is_bch())
        .map(|item| crate::stores::shop_store::calculate_item_total_bch_sats(item).unwrap_or(0))
        .sum();
    let has_btc_items = items
        .iter()
        .any(|item| !item.product.price.is_scruple() && !item.product.price.is_bch());
    let has_lightning = profile.as_ref().and_then(|p| p.lud16.as_ref()).is_some();
    rsx! {
        div { class: "bg-card border border-border/80 rounded-2xl overflow-hidden",
            if show_header {
                div { class: "bg-muted/40 p-4 border-b border-border/70",
                    div { class: "flex items-center gap-3",
                        div { class: "w-10 h-10 rounded-full bg-muted overflow-hidden shrink-0",
                            if let Some(ref p) = profile {
                                if let Some(ref picture) = p.picture {
                                    img {
                                        src: "{picture}",
                                        class: "w-full h-full object-cover",
                                    }
                                } else {
                                    div { class: "w-full h-full flex items-center justify-center text-muted-foreground",
                                        ShoppingBagIcon { class: "w-5 h-5" }
                                    }
                                }
                            } else {
                                div { class: "w-full h-full flex items-center justify-center text-muted-foreground",
                                    ShoppingBagIcon { class: "w-5 h-5" }
                                }
                            }
                        }
                        div { class: "flex-1 min-w-0",
                            p { class: "font-semibold truncate",
                                if let Some(ref p) = profile {
                                    if let Some(ref name) = p.name {
                                        "{name}"
                                    } else {
                                        "{truncate_id(&merchant_pubkey, 8)}..."
                                    }
                                } else {
                                    "{truncate_id(&merchant_pubkey, 8)}..."
                                }
                            }
                            p { class: "text-xs text-muted-foreground",
                                {
                                    let count = items.len();
                                    tr_plural("marketplace.items", count as u64, &[("count", &count.to_string())])
                                }
                            }
                        }
                        div { class: "text-right space-y-0.5",
                            if subtotal_sats > 0 || (subtotal_grains == 0 && subtotal_bch_sats == 0) {
                                p { class: "font-semibold text-amber-500 inline-flex items-center gap-1 justify-end",
                                    ZapIcon { class: "w-3.5 h-3.5" }
                                    "{format_sats_with_separator(subtotal_sats)} sats"
                                }
                            }
                            if subtotal_grains > 0 {
                                p { class: "font-semibold text-teal-500 text-sm",
                                    "{nostrblue_protocol::scruple_tips::format_scruple_auto(subtotal_grains)}"
                                }
                            }
                            if subtotal_bch_sats > 0 {
                                p { class: "font-semibold text-emerald-600 dark:text-emerald-400 text-sm",
                                    "{nostrblue_protocol::bch_tips::format_bch_auto(subtotal_bch_sats)}"
                                }
                            }
                            if has_btc_items && !has_lightning {
                                p { class: "text-xs text-amber-600 dark:text-amber-400 flex items-center justify-end gap-1",
                                    AlertTriangleIcon { class: "w-3 h-3" }
                                    "No Lightning"
                                }
                            }
                        }
                    }
                }
            }
            div { class: "divide-y divide-border/70",
                for item in items.iter() {
                    div {
                        key: "{item.product.naddr}:{item.event_occurrence_coord.as_deref().unwrap_or(\"\")}",
                        class: "p-4",
                        CartItemCard {
                            item: item.clone(),
                            on_quantity_change: move |(naddr, occ, qty): (String, Option<String>, u32)| {
                                update_cart_quantity(&naddr, occ.as_deref(), qty);
                            },
                            on_remove: move |(naddr, occ): (String, Option<String>)| {
                                remove_from_cart(&naddr, occ.as_deref());
                            },
                        }
                    }
                }
            }
        }
    }
}
