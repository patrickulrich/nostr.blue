//! Seller Studio (`/marketplace/merchant`).
//!
//! Full merchant control center featuring:
//! - Merchant Readiness Checklist (Profile, Payout Address, NIP-17 DM Inbox Relays, Shipping Zones)
//! - Direct link to live public Storefront (`/marketplace/store/:npub`)
//! - Studio Tabs: `Products`, `Orders`, `Shipping Zones (30406)`, `Collections (30405)`, `Event Markets (30409)`

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    AlertTriangleIcon, CalendarDaysIcon, CheckCircleIcon, EditIcon, ExternalLinkIcon,
    GlobeIcon, PlusIcon, ShoppingBagIcon, TrashIcon,
};
use crate::components::shop::PriceDisplay;
use crate::components::ConfirmModal;
use crate::routes::Route;
use crate::stores::{auth_store, nostr_client, profiles, relay, shop_store};
use dioxus::prelude::*;
use nostr::prelude::ToBech32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StudioTab {
    Products,
    Shipping,
    Collections,
    Events,
}

#[component]
pub fn ShopMerchant() -> Element {
    let is_authenticated = auth_store::is_authenticated();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let my_pubkey = auth_store::get_pubkey();
    let my_npub = my_pubkey
        .as_deref()
        .and_then(|pk| nostr::key::PublicKey::from_hex(pk).ok())
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_default();

    let mut active_tab = use_signal(|| StudioTab::Products);
    let mut pending_delete_product = use_signal(|| Option::<(String, String)>::None);
    let mut pending_delete_shipping = use_signal(|| Option::<String>::None);
    let mut pending_delete_collection = use_signal(|| Option::<String>::None);

    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() || !*nostr_client::HAS_SIGNER.read() {
            return;
        }
        spawn(async move {
            let _ = shop_store::init_shop_store().await;
            spawn(async {
                crate::services::btc_price::ensure_prices_fresh().await;
            });
            let _ = futures::join!(
                shop_store::fetch_my_products(),
                shop_store::fetch_my_shipping_options(),
                shop_store::fetch_my_collections(),
                shop_store::fetch_event_markets()
            );
        });
    });

    let my_products = shop_store::MY_PRODUCTS.read().clone();
    let my_shipping = shop_store::MY_SHIPPING_OPTIONS.read().clone();
    let my_collections = shop_store::MY_COLLECTIONS.read().clone();
    let active_orders = shop_store::get_seller_active_order_count();
    let all_seller_orders = shop_store::SELLER_ORDERS.read().len();

    let my_events: Vec<shop_store::EventMarketBundle> = my_pubkey
        .as_deref()
        .map(|pk| {
            shop_store::EVENT_MARKETS
                .read()
                .iter()
                .filter(|b| {
                    b.roster.organizer_pubkey.eq_ignore_ascii_case(pk)
                        || b.roster
                            .merchant_pubkeys
                            .iter()
                            .any(|m| m.eq_ignore_ascii_case(pk))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    // Readiness Checklist signals
    let profile = my_pubkey
        .as_deref()
        .and_then(profiles::get_profile_tracked);
    let has_profile_name = profile
        .as_ref()
        .and_then(|p| p.display_name.as_deref().or(p.name.as_deref()))
        .is_some_and(|s| !s.trim().is_empty());
    let has_payout = profile
        .as_ref()
        .and_then(|p| p.lud16.as_deref().or(p.lud06.as_deref()))
        .is_some_and(|s| !s.trim().is_empty());
    let has_dm_relays = !relay::USER_RELAY_METADATA
        .read()
        .as_ref()
        .map(|m| m.dm_relays.clone())
        .unwrap_or_default()
        .is_empty();
    let has_shipping = !my_shipping.is_empty();
    let readiness_score = [has_profile_name, has_payout, has_dm_relays, has_shipping]
        .iter()
        .filter(|&&ok| ok)
        .count();

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader { active_tab: ShopHubTab::Seller }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-6",
                if !is_authenticated || !has_signer {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                        ShoppingBagIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                        h1 { class: "text-lg font-bold text-foreground", "Sign in to open Seller Studio" }
                        p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                            "Publish NIP-99 listings, product variations, shipping zones, collections, and Event Markets with your Nostr key."
                        }
                    }
                } else {
                    // Studio Header Row
                    div { class: "flex flex-wrap items-center justify-between gap-3",
                        div {
                            h1 { class: "text-xl font-bold text-foreground", "Seller Studio" }
                            p { class: "text-xs text-muted-foreground mt-0.5",
                                "{my_products.len()} products · {my_shipping.len()} shipping zones · {my_collections.len()} collections"
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-2",
                            if !my_npub.is_empty() {
                                Link {
                                    to: Route::ShopStorefront { npub: my_npub.clone() },
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold border border-border bg-card hover:bg-accent transition",
                                    "Public Storefront"
                                    ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                }
                            }
                            Link {
                                to: Route::ShopMerchantOrders {},
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold border border-border bg-card hover:bg-accent transition",
                                "Seller Orders ({all_seller_orders})"
                                if active_orders > 0 {
                                    span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-amber-500/15 text-amber-600 dark:text-amber-300",
                                        "{active_orders} active"
                                    }
                                }
                            }
                            Link {
                                to: Route::ShopProductNew {},
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                PlusIcon { class: "w-3.5 h-3.5" }
                                "List Product"
                            }
                        }
                    }

                    // Merchant Readiness Checklist (shown cleanly until all 4 checks are complete)
                    if readiness_score < 4 {
                        section { class: "rounded-2xl border border-border/80 bg-card p-4 space-y-3",
                            div { class: "flex items-center justify-between gap-2",
                                div { class: "flex items-center gap-2",
                                    AlertTriangleIcon { class: "w-4 h-4 text-amber-500" }
                                    h2 { class: "text-sm font-bold text-foreground",
                                        "Storefront Readiness ({readiness_score}/4)"
                                    }
                                }
                                span { class: "text-xs text-muted-foreground",
                                    "Complete these so buyers can pay and message you reliably"
                                }
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-2.5 text-xs",
                                ReadinessTile {
                                    ok: has_profile_name,
                                    title: "Storefront Profile",
                                    hint: "Display name & avatar",
                                    fix_to: Route::Settings {},
                                    fix_label: "Edit Profile",
                                }
                                ReadinessTile {
                                    ok: has_payout,
                                    title: "Payout Address",
                                    hint: "Lightning lud16 / NIP-A3",
                                    fix_to: Route::SettingsPayments {},
                                    fix_label: "Payments Portal",
                                }
                                ReadinessTile {
                                    ok: has_dm_relays,
                                    title: "Order Inbox (NIP-17)",
                                    hint: "Kind 10050 DM relays",
                                    fix_to: Route::SettingsRelays {},
                                    fix_label: "Relay Settings",
                                }
                                ReadinessTile {
                                    ok: has_shipping,
                                    title: "Shipping Zones",
                                    hint: "Kind 30406 rates",
                                    fix_to: Route::ShopShippingNew {},
                                    fix_label: "Add Zone",
                                }
                            }
                        }
                    }

                    // Studio Sub-Tabs
                    div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none pb-1 border-b border-border/60",
                        for (tab, label, count) in [
                            (StudioTab::Products, "Products", my_products.len()),
                            (StudioTab::Shipping, "Shipping Zones", my_shipping.len()),
                            (StudioTab::Collections, "Collections", my_collections.len()),
                            (StudioTab::Events, "Event Markets", my_events.len()),
                        ] {
                            button {
                                key: "st-{label}",
                                r#type: "button",
                                class: if *active_tab.read() == tab {
                                    "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 cursor-pointer transition"
                                } else {
                                    "px-3.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 cursor-pointer transition"
                                },
                                onclick: move |_| active_tab.set(tab),
                                "{label} ({count})"
                            }
                        }
                    }

                    // Active Tab Workspace
                    match *active_tab.read() {
                        StudioTab::Products => rsx! {
                            if my_products.is_empty() {
                                div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                                    ShoppingBagIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                                    h2 { class: "text-base font-bold text-foreground", "No products listed yet" }
                                    p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                                        "Create your first simple listing or multi-variation product family."
                                    }
                                    Link {
                                        to: Route::ShopProductNew {},
                                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground",
                                        PlusIcon { class: "w-3.5 h-3.5" }
                                        "Create First Product"
                                    }
                                }
                            } else {
                                div { class: "divide-y divide-border/70 rounded-2xl border border-border/80 bg-card overflow-hidden",
                                    for prod in my_products.iter() {
                                        {
                                            let naddr = prod.naddr.clone();
                                            let d_tag = prod.d_tag.clone();
                                            let img = prod.images.first().map(|i| i.url.clone());
                                            rsx! {
                                                div {
                                                    key: "mp-{prod.coordinate}",
                                                    class: "p-3.5 flex items-center justify-between gap-3 hover:bg-accent/25 transition",
                                                    div { class: "flex items-center gap-3 min-w-0 flex-1",
                                                        if let Some(ref url) = img {
                                                            img {
                                                                src: "{url}",
                                                                alt: "{prod.title}",
                                                                class: "w-12 h-12 rounded-xl object-cover shrink-0 bg-muted",
                                                            }
                                                        } else {
                                                            div { class: "w-12 h-12 rounded-xl bg-muted flex items-center justify-center shrink-0",
                                                                ShoppingBagIcon { class: "w-5 h-5 text-muted-foreground" }
                                                            }
                                                        }
                                                        div { class: "min-w-0 flex-1 space-y-0.5",
                                                            Link {
                                                                to: Route::ShopProductDetail { naddr: naddr.clone() },
                                                                class: "text-sm font-semibold text-foreground hover:text-primary truncate block",
                                                                "{prod.title}"
                                                            }
                                                            div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                                                PriceDisplay {
                                                                    price: prod.price.clone(),
                                                                    compact: true,
                                                                    show_secondary: false,
                                                                }
                                                                span { "·" }
                                                                span { class: "capitalize", "{prod.format}" }
                                                                if let Some(s) = prod.stock {
                                                                    span { "· {s} in stock" }
                                                                }
                                                                if prod.is_sold() {
                                                                    span { class: "px-1.5 py-0.2 rounded bg-amber-500/15 text-amber-600 dark:text-amber-300 font-semibold text-[10px]",
                                                                        "Sold"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                    div { class: "flex items-center gap-1.5 shrink-0",
                                                        Link {
                                                            to: Route::ShopProductEdit { naddr: naddr.clone() },
                                                            class: "p-2 rounded-lg border border-border hover:bg-accent text-foreground transition",
                                                            title: "Edit product",
                                                            EditIcon { class: "w-4 h-4" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "p-2 rounded-lg border border-border hover:bg-destructive/15 hover:text-destructive text-muted-foreground transition cursor-pointer",
                                                            title: "Delete product",
                                                            onclick: move |_| {
                                                                pending_delete_product.set(Some((naddr.clone(), d_tag.clone())));
                                                            },
                                                            TrashIcon { class: "w-4 h-4" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        StudioTab::Shipping => rsx! {
                            div { class: "space-y-4",
                                div { class: "flex items-center justify-between gap-2",
                                    p { class: "text-xs text-muted-foreground",
                                        "Manage Kind-30406 shipping zones attached to your physical listings."
                                    }
                                    Link {
                                        to: Route::ShopShippingNew {},
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground",
                                        PlusIcon { class: "w-3.5 h-3.5" }
                                        "New Shipping Zone"
                                    }
                                }
                                if my_shipping.is_empty() {
                                    div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-2",
                                        GlobeIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                                        p { class: "text-sm font-medium text-foreground", "No shipping zones configured" }
                                    }
                                } else {
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                        for opt in my_shipping.iter() {
                                            {
                                                let d_tag = opt.d_tag.clone();
                                                rsx! {
                                                    div {
                                                        key: "ms-{opt.coordinate}",
                                                        class: "rounded-2xl border border-border bg-card p-4 flex items-start justify-between gap-3",
                                                        div { class: "space-y-1 min-w-0",
                                                            div { class: "flex items-center gap-2",
                                                                h3 { class: "text-sm font-bold text-foreground truncate", "{opt.title}" }
                                                                span { class: "text-xs font-bold text-primary shrink-0", "{opt.display_price()}" }
                                                            }
                                                            p { class: "text-xs text-muted-foreground",
                                                                "Service: {opt.service} · Countries: {opt.countries.join(\", \")}"
                                                            }
                                                            if let Some(dur) = opt.display_duration() {
                                                                p { class: "text-[11px] text-muted-foreground", "Delivery: {dur}" }
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "p-2 rounded-lg border border-border hover:bg-destructive/15 hover:text-destructive text-muted-foreground transition cursor-pointer shrink-0",
                                                            title: "Delete shipping zone",
                                                            onclick: move |_| pending_delete_shipping.set(Some(d_tag.clone())),
                                                            TrashIcon { class: "w-4 h-4" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        StudioTab::Collections => rsx! {
                            div { class: "space-y-4",
                                div { class: "flex items-center justify-between gap-2",
                                    p { class: "text-xs text-muted-foreground",
                                        "Curate Kind-30405 lookbooks and product collections for your storefront."
                                    }
                                    Link {
                                        to: Route::ShopCollectionNew {},
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground",
                                        PlusIcon { class: "w-3.5 h-3.5" }
                                        "New Collection"
                                    }
                                }
                                if my_collections.is_empty() {
                                    div { class: "rounded-2xl border border-border bg-card p-10 text-center text-sm text-muted-foreground",
                                        "No collections created yet."
                                    }
                                } else {
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                        for col in my_collections.iter() {
                                            {
                                                let d_tag = col.d_tag.clone();
                                                rsx! {
                                                    div {
                                                        key: "mc-{col.coordinate}",
                                                        class: "rounded-2xl border border-border bg-card p-4 flex items-start justify-between gap-3",
                                                        div { class: "space-y-1 min-w-0",
                                                            Link {
                                                                to: Route::ShopCollection { naddr: col.naddr.clone() },
                                                                class: "text-sm font-bold text-foreground hover:text-primary truncate block",
                                                                "{col.title}"
                                                            }
                                                            p { class: "text-xs text-muted-foreground", "{col.products.len()} products" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "p-2 rounded-lg border border-border hover:bg-destructive/15 hover:text-destructive text-muted-foreground transition cursor-pointer shrink-0",
                                                            title: "Delete collection",
                                                            onclick: move |_| pending_delete_collection.set(Some(d_tag.clone())),
                                                            TrashIcon { class: "w-4 h-4" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        StudioTab::Events => rsx! {
                            div { class: "space-y-4",
                                div { class: "flex items-center justify-between gap-2",
                                    p { class: "text-xs text-muted-foreground",
                                        "Host local pop-up / conference Event Markets or accept merchant invitations (`kind 30409` / `3841` / `30410`)."
                                    }
                                    Link {
                                        to: Route::ShopEvents {},
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground",
                                        CalendarDaysIcon { class: "w-3.5 h-3.5" }
                                        "Open Event Markets"
                                    }
                                }
                                if my_events.is_empty() {
                                    div { class: "rounded-2xl border border-border bg-card p-10 text-center text-sm text-muted-foreground",
                                        "You haven't hosted or been invited to any Event Markets yet."
                                    }
                                } else {
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                        for bundle in my_events.iter() {
                                            Link {
                                                key: "mev-{bundle.roster.coordinate}",
                                                to: Route::ShopEventDetail { naddr: bundle.roster.naddr.clone() },
                                                class: "rounded-2xl border border-border bg-card hover:border-primary/50 p-4 space-y-1.5 transition",
                                                div { class: "flex items-center justify-between gap-2",
                                                    h3 { class: "text-sm font-bold text-foreground truncate", "{bundle.roster.title}" }
                                                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-primary/10 text-primary shrink-0",
                                                        if my_pubkey.as_deref().is_some_and(|pk| pk.eq_ignore_ascii_case(&bundle.roster.organizer_pubkey)) {
                                                            "Organizer"
                                                        } else {
                                                            "Vendor"
                                                        }
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground",
                                                    "{bundle.roster.merchant_pubkeys.len()} merchants · {bundle.occurrences.len()} date(s)"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                    }
                }
            }

            if let Some((naddr, d_tag)) = pending_delete_product.read().clone() {
                ConfirmModal {
                    title: "Delete Listing?".to_string(),
                    message: "This publishes a NIP-09 deletion request for this product.".to_string(),
                    confirm_text: Some("Delete".to_string()),
                    on_cancel: move |_| pending_delete_product.set(None),
                    on_confirm: move |_| {
                        let na = naddr.clone();
                        let dt = d_tag.clone();
                        pending_delete_product.set(None);
                        spawn(async move {
                            let _ = shop_store::delete_product(&na, &dt).await;
                        });
                    },
                }
            }
            if let Some(d_tag) = pending_delete_shipping.read().clone() {
                ConfirmModal {
                    title: "Delete Shipping Zone?".to_string(),
                    message: "This removes this Kind-30406 shipping zone from your storefront.".to_string(),
                    confirm_text: Some("Delete".to_string()),
                    on_cancel: move |_| pending_delete_shipping.set(None),
                    on_confirm: move |_| {
                        let dt = d_tag.clone();
                        pending_delete_shipping.set(None);
                        spawn(async move {
                            let _ = shop_store::delete_shipping_option(&dt).await;
                        });
                    },
                }
            }
            if let Some(d_tag) = pending_delete_collection.read().clone() {
                ConfirmModal {
                    title: "Delete Collection?".to_string(),
                    message: "This publishes a NIP-09 deletion request for this collection.".to_string(),
                    confirm_text: Some("Delete".to_string()),
                    on_cancel: move |_| pending_delete_collection.set(None),
                    on_confirm: move |_| {
                        let dt = d_tag.clone();
                        pending_delete_collection.set(None);
                        spawn(async move {
                            let _ = shop_store::delete_collection(&dt).await;
                        });
                    },
                }
            }
        }
    }
}

#[component]
fn ReadinessTile(
    ok: bool,
    title: &'static str,
    hint: &'static str,
    fix_to: Route,
    fix_label: &'static str,
) -> Element {
    rsx! {
        div {
            class: if ok {
                "p-3 rounded-xl border border-emerald-500/25 bg-emerald-500/5 flex flex-col justify-between gap-2"
            } else {
                "p-3 rounded-xl border border-amber-500/30 bg-amber-500/5 flex flex-col justify-between gap-2"
            },
            div { class: "flex items-start justify-between gap-2",
                div {
                    span { class: "font-semibold text-foreground block", "{title}" }
                    span { class: "text-[11px] text-muted-foreground", "{hint}" }
                }
                if ok {
                    CheckCircleIcon { class: "w-4 h-4 text-emerald-500 shrink-0" }
                }
            }
            if !ok {
                Link {
                    to: fix_to,
                    class: "text-[11px] font-semibold text-primary hover:underline",
                    "{fix_label} →"
                }
            }
        }
    }
}
