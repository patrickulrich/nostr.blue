//! Seller Studio (`/marketplace/merchant`).
//!
//! Full merchant control center featuring:
//! - 5-Check Merchant Readiness panel (`evaluate_merchant_readiness`)
//! - Pure-SVG Revenue & Order Velocity Analytics (`7d | 30d | 90d | 1y`, asset-segregated)
//! - NIP-77 Negentropy Catalog Sync + Commerce Relay Fanout preference toggle
//! - Direct links to Public Storefront (`/marketplace/store/:npub`) and Seller Orders Triage
//! - Studio Tabs: `Products` (with Atomic Family Delete + Sold toggle), `Shipping`
//!   (Weight-Banded Policy Table + flat Kind-30406 zones), `Collections (30405)`,
//!   and `Event Markets (30409)`

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    AlertTriangleIcon, BarChartIcon, CalendarDaysIcon, CheckCircleIcon, EditIcon,
    ExternalLinkIcon, GlobeIcon, PlusIcon, RadioIcon, RefreshIcon, ShoppingBagIcon, TrashIcon,
};
use crate::components::shop::PriceDisplay;
use crate::components::ConfirmModal;
use crate::hooks::use_stale_guard;
use crate::stores::shop_store::AnalyticsRange;
use crate::stores::{auth_store, nostr_client, profiles, relay, shop_store};
use crate::utils::nip99::{ListingStatus, Product, ProductType};
use dioxus::prelude::*;
use nostr::prelude::{Event, Filter, Kind, PublicKey, ToBech32};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PublishedPayoutRails {
    has_cashu_10019: bool,
    has_bch_10133: bool,
    has_scruple_10022: bool,
    has_other_10133: bool,
}

impl PublishedPayoutRails {
    fn any(self) -> bool {
        self.has_cashu_10019
            || self.has_bch_10133
            || self.has_scruple_10022
            || self.has_other_10133
    }
}

/// Validate the newest published merchant payout configuration events across
/// Cashu NIP-61 (`10019`), NIP-A3 payment targets (`10133`), and Scruple (`10022`).
fn parse_published_payout_rails(events: &[Event]) -> PublishedPayoutRails {
    let newest_of = |kind_num: u16| -> Option<&Event> {
        events
            .iter()
            .filter(|e| e.kind.as_u16() == kind_num)
            .max_by_key(|e| (e.created_at, e.id))
    };

    let has_cashu_10019 = newest_of(10019).is_some_and(|ev| {
        let has_mint = ev.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("mint")
                && s.get(1).is_some_and(|v| !v.trim().is_empty())
        });
        let has_pubkey = ev.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("pubkey")
                && s.get(1).is_some_and(|v| !v.trim().is_empty())
        });
        has_mint && has_pubkey
    });

    let mut has_bch_10133 = false;
    let mut has_other_10133 = false;
    if let Some(ev_10133) = newest_of(10133) {
        let targets = crate::utils::nips::nipa3::parse_payto_targets(ev_10133);
        has_bch_10133 = targets.iter().any(|t| {
            t.payto_type == "bitcoincash"
                && nostrblue_protocol::nips::bch_tips::is_valid_cashaddr(&t.address)
        });
        has_other_10133 = targets.iter().any(|t| match t.payto_type.as_str() {
            "lightning" => !t.address.trim().is_empty(),
            "spark" => nostrblue_protocol::nips::spark_uri::is_valid_mainnet_spark_address(
                &t.address,
            ),
            "scruple" => nostrblue_protocol::nips::scruple_tips::is_valid_scruple_l1_address(
                &t.address,
            ),
            _ => false,
        });
    }

    let has_scruple_10022 = newest_of(10022)
        .is_some_and(|ev| nostrblue_protocol::nips::scruple_tips::parse_tip_config(ev).is_ok());

    PublishedPayoutRails {
        has_cashu_10019,
        has_bch_10133,
        has_scruple_10022,
        has_other_10133,
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_merchant_has_payout(
    has_lud: bool,
    has_profile_bch: bool,
    has_nwc: bool,
    has_local_cashu: bool,
    has_local_bch: bool,
    has_local_scruple: bool,
    has_local_spark: bool,
    published: PublishedPayoutRails,
) -> bool {
    has_lud
        || has_profile_bch
        || has_nwc
        || has_local_cashu
        || has_local_bch
        || has_local_scruple
        || has_local_spark
        || published.any()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StudioTab {
    Products,
    Shipping,
    Collections,
    Events,
}

#[derive(Clone)]
struct PendingProductDelete {
    product: Product,
    child_variations: Vec<Product>,
}

fn format_sats_compact(sats: u64) -> String {
    if sats >= 1_000_000 {
        format!("{:.2}M", sats as f64 / 1_000_000.0)
    } else if sats >= 1_000 {
        format!("{:.1}k", sats as f64 / 1_000.0)
    } else {
        sats.to_string()
    }
}

#[component]
pub fn ShopMerchant() -> Element {
    let toast = consume_toast();
    let is_authenticated = auth_store::is_authenticated();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let my_pubkey = auth_store::get_pubkey();
    let my_npub = my_pubkey
        .as_deref()
        .and_then(|pk| nostr::key::PublicKey::from_hex(pk).ok())
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_default();

    let mut active_tab = use_signal(|| StudioTab::Products);
    let mut analytics_range = use_signal(|| AnalyticsRange::Days30);
    let mut syncing_catalog = use_signal(|| false);
    let mut toggling_sold = use_signal(|| Option::<String>::None);
    let mut pending_delete_product = use_signal(|| Option::<PendingProductDelete>::None);
    let mut pending_delete_shipping = use_signal(|| Option::<String>::None);
    let mut pending_delete_collection = use_signal(|| Option::<String>::None);
    let mut published_payout_rails = use_signal(PublishedPayoutRails::default);
    let payout_fetch_guard = use_stale_guard();

    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read()
            || !*nostr_client::HAS_SIGNER.read()
            || !*relay::USER_RELAYS_APPLIED.read()
        {
            return;
        }
        let stamp = payout_fetch_guard.bump();
        let my_pk_hex = auth_store::get_pubkey();
        spawn(async move {
            let _ = shop_store::init_shop_store().await;
            spawn(async {
                crate::services::btc_price::ensure_prices_fresh().await;
            });
            let payout_fut = async {
                let Some(pk_hex) = my_pk_hex else {
                    return PublishedPayoutRails::default();
                };
                let Ok(pk) = PublicKey::from_hex(&pk_hex) else {
                    return PublishedPayoutRails::default();
                };
                let filter = Filter::new()
                    .author(pk)
                    .kinds([
                        Kind::Custom(10019),
                        Kind::Custom(10133),
                        Kind::Custom(10022),
                    ])
                    .limit(10);
                match nostr_client::fetch(filter, nostr_client::FetchProfile::Fast).await {
                    Ok(events) => parse_published_payout_rails(&events),
                    Err(_) => PublishedPayoutRails::default(),
                }
            };
            let (_, _, _, _, rails) = futures::join!(
                shop_store::fetch_my_products(),
                shop_store::fetch_my_shipping_options(),
                shop_store::fetch_my_collections(),
                shop_store::fetch_event_markets(),
                payout_fut,
            );
            if !payout_fetch_guard.is_stale(stamp) {
                published_payout_rails.set(rails);
            }
        });
    });

    let my_products = shop_store::MY_PRODUCTS.read().clone();
    let my_shipping = shop_store::MY_SHIPPING_OPTIONS.read().clone();
    let my_collections = shop_store::MY_COLLECTIONS.read().clone();
    let seller_orders = shop_store::SELLER_ORDERS.read().clone();
    let active_orders = shop_store::get_seller_active_order_count();
    let all_seller_orders = seller_orders.len();
    let fanout_enabled = *shop_store::COMMERCE_RELAY_FANOUT.read();

    let policy_option = my_shipping.iter().find(|s| s.policy_table.is_some()).cloned();
    let flat_shipping: Vec<_> = my_shipping
        .iter()
        .filter(|s| s.policy_table.is_none())
        .cloned()
        .collect();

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

    // 5-Check Merchant Readiness
    let profile = my_pubkey
        .as_deref()
        .and_then(profiles::get_profile_tracked);
    let has_profile_name = profile
        .as_ref()
        .and_then(|p| p.display_name.as_deref().or(p.name.as_deref()))
        .is_some_and(|s| !s.trim().is_empty());
    let has_lud = profile
        .as_ref()
        .and_then(|p| p.lud16.as_deref().or(p.lud06.as_deref()))
        .is_some_and(|s| !s.trim().is_empty());
    let has_profile_bch = profile
        .as_ref()
        .and_then(|p| {
            ["bch_address", "bch", "bitcoincash"]
                .iter()
                .find_map(|key| p.custom.get(*key).and_then(|v| v.as_str()))
        })
        .is_some_and(nostrblue_protocol::nips::bch_tips::is_valid_cashaddr);
    let has_nwc = crate::stores::nwc_store::is_connected();
    let (has_local_cashu, has_local_bch, has_local_scruple, has_local_spark) =
        if let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() {
            (
                !port.get_own_cashu_mints().is_empty(),
                port.is_bch_wallet_ready(),
                port.is_scruple_wallet_ready(),
                port.is_spark_wallet_ready(),
            )
        } else {
            (false, false, false, false)
        };
    let published_rails = *published_payout_rails.read();
    let has_payout = compute_merchant_has_payout(
        has_lud,
        has_profile_bch,
        has_nwc,
        has_local_cashu,
        has_local_bch,
        has_local_scruple,
        has_local_spark,
        published_rails,
    );
    let has_dm_relays = !relay::USER_RELAY_METADATA
        .read()
        .as_ref()
        .map(|m| m.dm_relays.clone())
        .unwrap_or_default()
        .is_empty();
    let active_products_count = my_products
        .iter()
        .filter(|p| matches!(p.listing_status(), ListingStatus::Active | ListingStatus::PreOrder))
        .count();
    let all_products_digital = !my_products.is_empty()
        && my_products.iter().all(|p| p.format.is_digital());
    let has_shipping_or_digital_only = !my_shipping.is_empty() || all_products_digital;

    let readiness = shop_store::evaluate_merchant_readiness(
        has_profile_name,
        has_dm_relays,
        has_payout,
        active_products_count,
        has_shipping_or_digital_only,
    );

    // Analytics calculation
    let current_range = *analytics_range.read();
    let now = crate::platform::timestamp::now_secs();
    let analytics = shop_store::compute_seller_analytics(&seller_orders, current_range, now);

    rsx! {
        document::Title { "Seller Studio · Marketplace · nostr.blue" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader { active_tab: ShopHubTab::Seller }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-6",
                if !is_authenticated || !has_signer {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                        ShoppingBagIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                        h1 { class: "text-lg font-bold text-foreground", "Sign in to open Seller Studio" }
                        p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                            "Publish NIP-99 listings, product variations, weight-banded shipping tables, collections, and Event Markets with your Nostr key."
                        }
                    }
                } else {
                    // Studio Header Row
                    div { class: "flex flex-wrap items-center justify-between gap-3",
                        div {
                            h1 { class: "text-xl font-bold text-foreground", "Seller Studio" }
                            p { class: "text-xs text-muted-foreground mt-0.5",
                                "{my_products.len()} products · {my_shipping.len()} shipping policies/zones · {my_collections.len()} collections"
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                disabled: *syncing_catalog.read(),
                                title: "Reconcile catalog across write & commerce relays via NIP-77 Negentropy",
                                class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl text-xs font-semibold border border-border bg-card hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    syncing_catalog.set(true);
                                    let t = toast;
                                    spawn(async move {
                                        let sync_res = shop_store::sync_my_catalog_negentropy().await;
                                        let _ = futures::join!(
                                            shop_store::fetch_my_products(),
                                            shop_store::fetch_my_shipping_options(),
                                            shop_store::fetch_my_collections()
                                        );
                                        syncing_catalog.set(false);
                                        match sync_res {
                                            Ok(n) => t.success(
                                                format!("Catalog synced ({n} delta events reconciled)"),
                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                            ),
                                            Err(e) => t.error(
                                                format!("Catalog sync warning: {e}"),
                                                ToastOptions::new().duration(Duration::from_secs(4)),
                                            ),
                                        }
                                    });
                                },
                                RefreshIcon { class: "w-3.5 h-3.5" }
                                if *syncing_catalog.read() { "Syncing..." } else { "Sync Catalog" }
                            }
                            if !my_npub.is_empty() {
                                Link {
                                    to: crate::route_paths::shop_storefront(&(my_npub.clone())),
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold border border-border bg-card hover:bg-accent transition",
                                    "Public Storefront"
                                    ExternalLinkIcon { class: "w-3.5 h-3.5" }
                                }
                            }
                            Link {
                                to: crate::route_paths::shop_merchant_orders(),
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold border border-border bg-card hover:bg-accent transition",
                                "Seller Orders ({all_seller_orders})"
                                if active_orders > 0 {
                                    span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-amber-500/15 text-amber-600 dark:text-amber-300",
                                        "{active_orders} active"
                                    }
                                }
                            }
                            Link {
                                to: crate::route_paths::shop_product_new(),
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                PlusIcon { class: "w-3.5 h-3.5" }
                                "List Product"
                            }
                        }
                    }

                    // 5-Check Merchant Readiness Panel (shown cleanly until all 5 pass)
                    if !readiness.is_fully_ready() {
                        section { class: "rounded-2xl border border-border/80 bg-card p-4 space-y-3",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex items-center gap-2",
                                    AlertTriangleIcon { class: "w-4 h-4 text-amber-500" }
                                    h2 { class: "text-sm font-bold text-foreground",
                                        "Storefront Readiness ({readiness.ready_count}/{readiness.total_count})"
                                    }
                                }
                                span { class: "text-xs text-muted-foreground",
                                    "Complete all 5 checks so buyers can discover, pay, and message you reliably"
                                }
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-2.5 text-xs",
                                for check in readiness.checks.iter() {
                                    {
                                        let fix_to = match check.id {
                                            "profile" => crate::route_paths::settings(),
                                            "dm_inbox" => crate::route_paths::settings_relays(),
                                            "payment_rail" => crate::route_paths::settings_payments(),
                                            "catalog" => crate::route_paths::shop_product_new(),
                                            _ => crate::route_paths::shop_shipping_policy(),
                                        };
                                        rsx! {
                                            ReadinessTile {
                                                key: "rc-{check.id}",
                                                ok: check.passed,
                                                title: check.label,
                                                hint: check.detail.clone(),
                                                fix_to,
                                                fix_label: check.action_label,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Pure-SVG Revenue & Order Velocity Analytics Card
                    SellerAnalyticsCard {
                        summary: analytics,
                        range: current_range,
                        on_range: move |r| analytics_range.set(r),
                    }

                    // Commerce Relay Fanout Control Strip
                    div { class: "rounded-2xl border border-border/70 bg-card/60 px-4 py-3 flex flex-wrap items-center justify-between gap-3",
                        div { class: "flex items-center gap-2.5 min-w-0",
                            RadioIcon { class: "w-4 h-4 text-primary shrink-0" }
                            div { class: "min-w-0",
                                p { class: "text-xs font-semibold text-foreground",
                                    "Marketplace Discovery Relay Fanout"
                                }
                                p { class: "text-[11px] text-muted-foreground",
                                    if fanout_enabled {
                                        "Public listings, policies, collections, and Event Markets publish to your write relays + discovery relays."
                                    } else {
                                        "Publishing only to your NIP-65 write relays (discovery fanout paused)."
                                    }
                                }
                            }
                        }
                        label { class: "inline-flex items-center gap-2 text-xs font-semibold text-foreground cursor-pointer shrink-0",
                            input {
                                r#type: "checkbox",
                                class: "rounded border-border",
                                checked: fanout_enabled,
                                onchange: move |evt| {
                                    *shop_store::COMMERCE_RELAY_FANOUT.write() = evt.checked();
                                },
                            }
                            span { if fanout_enabled { "Fanout On" } else { "Write Relays Only" } }
                        }
                    }

                    // Studio Sub-Tabs
                    div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-1 border-b border-border/60",
                        for (tab, label, count) in [
                            (StudioTab::Products, "Products", my_products.len()),
                            (StudioTab::Shipping, "Shipping & Policy", my_shipping.len()),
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
                                        to: crate::route_paths::shop_product_new(),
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
                                            let coord = prod.coordinate.clone();
                                            let img = prod.images.first().map(|i| i.url.clone());
                                            let is_sold = prod.is_sold();
                                            let status = prod.listing_status();
                                            let child_vars: Vec<Product> = if prod.product_type == ProductType::Variable {
                                                my_products
                                                    .iter()
                                                    .filter(|c| {
                                                        c.parent_product
                                                            .as_deref()
                                                            .is_some_and(|p| p.eq_ignore_ascii_case(&coord))
                                                    })
                                                    .cloned()
                                                    .collect()
                                            } else {
                                                Vec::new()
                                            };
                                            let child_count = child_vars.len();
                                            let prod_for_toggle = prod.clone();
                                            let prod_for_del = prod.clone();
                                            let is_toggling = toggling_sold.read().as_deref() == Some(coord.as_str());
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
                                                            div { class: "flex items-center gap-2",
                                                                Link {
                                                                    to: crate::route_paths::shop_product_detail(&(naddr.clone())),
                                                                    class: "text-sm font-semibold text-foreground hover:text-primary truncate",
                                                                    "{prod.title}"
                                                                }
                                                                if prod.product_type == ProductType::Variable && child_count > 0 {
                                                                    span { class: "px-1.5 py-0.5 rounded bg-primary/10 text-primary text-[10px] font-semibold shrink-0",
                                                                        "{child_count} variants"
                                                                    }
                                                                } else if prod.product_type == ProductType::Variation {
                                                                    span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px] font-medium shrink-0",
                                                                        "Variant"
                                                                    }
                                                                }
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
                                                                if let Some(lbl) = status.badge_label() {
                                                                    span { class: "px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-600 dark:text-amber-300 font-semibold text-[10px]",
                                                                        "{lbl}"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                    div { class: "flex items-center gap-1.5 shrink-0",
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_toggling,
                                                            class: "px-2.5 py-1.5 rounded-lg border border-border hover:bg-accent text-[11px] font-semibold text-foreground transition cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let p = prod_for_toggle.clone();
                                                                let next_sold = !is_sold;
                                                                toggling_sold.set(Some(p.coordinate.clone()));
                                                                spawn(async move {
                                                                    let _ = shop_store::set_product_sold_status(p, next_sold).await;
                                                                    toggling_sold.set(None);
                                                                });
                                                            },
                                                            if is_toggling {
                                                                "..."
                                                            } else if is_sold {
                                                                "Relist"
                                                            } else {
                                                                "Mark Sold"
                                                            }
                                                        }
                                                        Link {
                                                            to: crate::route_paths::shop_product_edit(&(naddr.clone())),
                                                            class: "p-2 rounded-lg border border-border hover:bg-accent text-foreground transition",
                                                            title: "Edit product",
                                                            EditIcon { class: "w-4 h-4" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "p-2 rounded-lg border border-border hover:bg-destructive/15 hover:text-destructive text-muted-foreground transition cursor-pointer",
                                                            title: if child_count > 0 { "Delete product family" } else { "Delete product" },
                                                            onclick: move |_| {
                                                                pending_delete_product.set(Some(PendingProductDelete {
                                                                    product: prod_for_del.clone(),
                                                                    child_variations: child_vars.clone(),
                                                                }));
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
                            div { class: "space-y-5",
                                // Weight-Banded Shipping Policy Table Card
                                section { class: "rounded-2xl border border-primary/30 bg-primary/5 p-4 flex flex-wrap items-center justify-between gap-4",
                                    div { class: "space-y-1 min-w-0",
                                        div { class: "flex items-center gap-2",
                                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-bold bg-primary/15 text-primary uppercase tracking-wide",
                                                "Open Markets v2"
                                            }
                                            h3 { class: "text-sm font-bold text-foreground",
                                                if let Some(ref po) = policy_option {
                                                    "{po.title}"
                                                } else {
                                                    "Weight-Banded Shipping Policy Table"
                                                }
                                            }
                                        }
                                        if let Some(ref po) = policy_option
                                            && let Some(ref table) = po.policy_table
                                        {
                                            p { class: "text-xs text-muted-foreground",
                                                "Origin: {table.origin_country} · Currency: {table.currency} · {table.advertised_countries().len()} country rule(s) · Automatic checkout weight quoting active"
                                            }
                                        } else {
                                            p { class: "text-xs text-muted-foreground",
                                                "Define domestic & international weight tiers, postal/state overrides, and free-shipping thresholds once for all physical listings."
                                            }
                                        }
                                    }
                                    Link {
                                        to: crate::route_paths::shop_shipping_policy(),
                                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition shrink-0",
                                        EditIcon { class: "w-3.5 h-3.5" }
                                        if policy_option.is_some() { "Edit Policy Table" } else { "Create Policy Table" }
                                    }
                                }

                                // Flat Kind-30406 Shipping Zones
                                div { class: "flex items-center justify-between gap-2",
                                    p { class: "text-xs text-muted-foreground",
                                        "Optional flat Kind-30406 shipping zones attached to individual listings."
                                    }
                                    Link {
                                        to: crate::route_paths::shop_shipping_new(),
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold border border-border bg-card hover:bg-accent transition",
                                        PlusIcon { class: "w-3.5 h-3.5" }
                                        "New Flat Zone"
                                    }
                                }
                                if flat_shipping.is_empty() && policy_option.is_none() {
                                    div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-2",
                                        GlobeIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                                        p { class: "text-sm font-medium text-foreground", "No shipping zones configured yet" }
                                    }
                                } else if !flat_shipping.is_empty() {
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                        for opt in flat_shipping.iter() {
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
                                        to: crate::route_paths::shop_collection_new(),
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
                                                                to: crate::route_paths::shop_collection(&(col.naddr.clone())),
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
                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                    p { class: "text-xs text-muted-foreground",
                                        "Host local pop-up / conference Event Markets or manage vendor invitations (`kind 30409` / `3841` / `30410`)."
                                    }
                                    div { class: "flex items-center gap-2",
                                        Link {
                                            to: crate::route_paths::shop_events(),
                                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold border border-border bg-card hover:bg-accent transition",
                                            CalendarDaysIcon { class: "w-3.5 h-3.5" }
                                            "Browse Events"
                                        }
                                        Link {
                                            to: crate::route_paths::shop_event_new(),
                                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                            PlusIcon { class: "w-3.5 h-3.5" }
                                            "Host Event Market"
                                        }
                                    }
                                }
                                if my_events.is_empty() {
                                    div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-3",
                                        CalendarDaysIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                                        p { class: "text-sm font-medium text-foreground",
                                            "You haven't hosted or been invited to any Event Markets yet."
                                        }
                                        Link {
                                            to: crate::route_paths::shop_event_new(),
                                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground",
                                            PlusIcon { class: "w-3.5 h-3.5" }
                                            "Host Your First Event Market"
                                        }
                                    }
                                } else {
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                        for bundle in my_events.iter() {
                                            {
                                                let title = bundle.display_title();
                                                rsx! {
                                                    Link {
                                                        key: "mev-{bundle.roster.coordinate}",
                                                        to: crate::route_paths::shop_event_detail(&(bundle.roster.naddr.clone())),
                                                        class: "rounded-2xl border border-border bg-card hover:border-primary/50 p-4 space-y-1.5 transition",
                                                        div { class: "flex items-center justify-between gap-2",
                                                            h3 { class: "text-sm font-bold text-foreground truncate", "{title}" }
                                                            span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-primary/10 text-primary shrink-0",
                                                                if my_pubkey.as_deref().is_some_and(|pk| pk.eq_ignore_ascii_case(&bundle.roster.organizer_pubkey)) {
                                                                    "Organizer"
                                                                } else {
                                                                    "Vendor"
                                                                }
                                                            }
                                                        }
                                                        p { class: "text-xs text-muted-foreground",
                                                            "{bundle.authorized_merchants.len()}/{bundle.roster.merchant_pubkeys.len()} authorized · {bundle.occurrences.len()} date(s)"
                                                        }
                                                    }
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

            if let Some(pending) = pending_delete_product.read().clone() {
                {
                    let has_children = !pending.child_variations.is_empty();
                    let title = if has_children {
                        format!("Delete Product Family ({} variants)?", pending.child_variations.len())
                    } else {
                        "Delete Listing?".to_string()
                    };
                    let message = if has_children {
                        format!(
                            "Publishes one atomic NIP-09 deletion event removing '{}' and all {} child variation listings.",
                            pending.product.title,
                            pending.child_variations.len()
                        )
                    } else {
                        format!("Publishes a NIP-09 deletion request for '{}'.", pending.product.title)
                    };
                    rsx! {
                        ConfirmModal {
                            title,
                            message,
                            confirm_text: Some(if has_children { "Delete Family".to_string() } else { "Delete".to_string() }),
                            on_cancel: move |_| pending_delete_product.set(None),
                            on_confirm: move |_| {
                                let target = pending.clone();
                                pending_delete_product.set(None);
                                spawn(async move {
                                    if !target.child_variations.is_empty() {
                                        let _ = shop_store::delete_product_family(
                                            &target.product,
                                            &target.child_variations,
                                        ).await;
                                    } else {
                                        let _ = shop_store::delete_product(
                                            &target.product.naddr,
                                            &target.product.d_tag,
                                        ).await;
                                    }
                                });
                            },
                        }
                    }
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
fn SellerAnalyticsCard(
    summary: shop_store::SellerAnalyticsSummary,
    range: AnalyticsRange,
    on_range: EventHandler<AnalyticsRange>,
) -> Element {
    let bucket_count = summary.buckets.len().max(1);
    let max_orders = summary
        .buckets
        .iter()
        .map(|b| b.order_count)
        .max()
        .unwrap_or(1)
        .max(1);
    let max_sats = summary
        .buckets
        .iter()
        .map(|b| b.sats_revenue)
        .max()
        .unwrap_or(0);
    let use_sats_height = max_sats > 0;
    let stride = range.label_stride().max(1);
    let svg_w: f64 = 560.0;
    let svg_h: f64 = 112.0;
    let plot_h: f64 = 84.0;
    let slot_w = svg_w / bucket_count as f64;
    let bar_w = (slot_w * 0.68).clamp(3.0, 22.0);

    rsx! {
        section { class: "rounded-2xl border border-border/80 bg-card p-4 space-y-4",
            div { class: "flex flex-wrap items-center justify-between gap-3",
                div { class: "flex items-center gap-2",
                    BarChartIcon { class: "w-4 h-4 text-primary" }
                    h2 { class: "text-sm font-bold text-foreground", "Storefront Analytics" }
                    span { class: "text-[11px] text-muted-foreground",
                        "({range.label()})"
                    }
                }
                div { class: "inline-flex items-center gap-1 p-1 rounded-xl bg-muted/60 border border-border/60",
                    for r in AnalyticsRange::all() {
                        button {
                            key: "ar-{r.label()}",
                            r#type: "button",
                            class: if range == r {
                                "px-2.5 py-1 rounded-lg text-[11px] font-bold bg-background text-foreground shadow-xs cursor-pointer"
                            } else {
                                "px-2.5 py-1 rounded-lg text-[11px] font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| on_range.call(r),
                            "{r.label()}"
                        }
                    }
                }
            }

            // Segregated KPI Strip
            div { class: "grid grid-cols-2 sm:grid-cols-4 gap-2.5",
                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3",
                    p { class: "text-[11px] text-muted-foreground", "Orders" }
                    p { class: "text-lg font-bold text-foreground tabular-nums", "{summary.total_orders}" }
                    p { class: "text-[10px] text-muted-foreground",
                        "{summary.paid_orders} paid · {summary.fulfilled_orders} fulfilled"
                    }
                }
                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3",
                    p { class: "text-[11px] text-muted-foreground", "BTC Revenue" }
                    p { class: "text-lg font-bold text-foreground tabular-nums",
                        "{format_sats_compact(summary.total_sats)} sats"
                    }
                    p { class: "text-[10px] text-muted-foreground", "Lightning & Cashu" }
                }
                if cfg!(feature = "bch") || summary.total_bch_sats > 0 {
                    div { class: "rounded-xl bg-muted/40 border border-border/60 p-3",
                        p { class: "text-[11px] text-muted-foreground", "BCH Revenue" }
                        p { class: "text-lg font-bold text-foreground tabular-nums",
                            "{format_sats_compact(summary.total_bch_sats)} bch-sat"
                        }
                        p { class: "text-[10px] text-muted-foreground", "Segregated asset" }
                    }
                }
                if cfg!(feature = "scruple") || summary.total_grains > 0 {
                    div { class: "rounded-xl bg-muted/40 border border-border/60 p-3",
                        p { class: "text-[11px] text-muted-foreground", "Scruple Revenue" }
                        p { class: "text-lg font-bold text-foreground tabular-nums",
                            "{format_sats_compact(summary.total_grains)} grains"
                        }
                        p { class: "text-[10px] text-muted-foreground", "Segregated asset" }
                    }
                }
            }

            // Pure inline SVG Bar Chart (zero third-party JS/chart dependencies)
            div {
                class: "w-full overflow-hidden",
                aria_label: "Seller revenue and order velocity chart",
                svg {
                    view_box: "0 0 560 112",
                    class: "w-full h-28 text-primary",
                    role: "img",
                    line {
                        x1: "0",
                        y1: "86",
                        x2: "560",
                        y2: "86",
                        stroke: "currentColor",
                        stroke_opacity: "0.15",
                        stroke_width: "1",
                    }
                    for (idx, bucket) in summary.buckets.iter().enumerate() {
                        {
                            let ratio = if use_sats_height {
                                bucket.sats_revenue as f64 / max_sats.max(1) as f64
                            } else {
                                bucket.order_count as f64 / max_orders as f64
                            };
                            let h = if bucket.order_count > 0 || bucket.sats_revenue > 0 {
                                (ratio * (plot_h - 6.0)).max(4.0)
                            } else {
                                2.0
                            };
                            let x = idx as f64 * slot_w + (slot_w - bar_w) / 2.0;
                            let y = plot_h - h + 2.0;
                            let opacity = if bucket.order_count > 0 || bucket.sats_revenue > 0 {
                                "0.88"
                            } else {
                                "0.18"
                            };
                            let show_lbl = idx % stride == 0 || idx + 1 == bucket_count;
                            let lbl_x = idx as f64 * slot_w + slot_w / 2.0;
                            rsx! {
                                g { key: "bar-{idx}",
                                    rect {
                                        x: "{x:.1}",
                                        y: "{y:.1}",
                                        width: "{bar_w:.1}",
                                        height: "{h:.1}",
                                        rx: "2.5",
                                        fill: "currentColor",
                                        fill_opacity: "{opacity}",
                                        title { "{bucket.label}: {bucket.order_count} order(s), {bucket.sats_revenue} sats" }
                                    }
                                    if show_lbl && !bucket.label.is_empty() {
                                        text {
                                            x: "{lbl_x:.1}",
                                            y: "{svg_h - 6.0:.1}",
                                            text_anchor: "middle",
                                            font_size: "9",
                                            fill: "currentColor",
                                            fill_opacity: "0.55",
                                            "{bucket.label}"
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

#[component]
fn ReadinessTile(
    ok: bool,
    title: &'static str,
    hint: String,
    fix_to: crate::route_paths::RoutePath,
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

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    #[test]
    fn published_payout_rails_validates_10019_10133_and_10022() {
        let keys = Keys::generate();

        // Incomplete 10019 (missing pubkey) must NOT pass.
        let bad_10019 = EventBuilder::new(Kind::Custom(10019), "")
            .tag(Tag::parse(["mint", "https://mint.example"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(!parse_published_payout_rails(&[bad_10019]).has_cashu_10019);

        // Complete 10019 with mint + pubkey passes.
        let good_10019 = EventBuilder::new(Kind::Custom(10019), "")
            .tag(Tag::parse(["mint", "https://mint.example"]).unwrap())
            .tag(Tag::parse(["pubkey", &"aa".repeat(32)]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(parse_published_payout_rails(&[good_10019]).has_cashu_10019);

        // Valid NIP-A3 10133 bitcoincash CashAddr passes; garbage address fails.
        let bad_10133 = EventBuilder::new(Kind::Custom(10133), "")
            .tag(Tag::parse(["payto", "bitcoincash", "not-a-cashaddr"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(!parse_published_payout_rails(&[bad_10133]).has_bch_10133);

        let good_10133 = EventBuilder::new(Kind::Custom(10133), "")
            .tag(
                Tag::parse([
                    "payto",
                    "bitcoincash",
                    "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a",
                ])
                .unwrap(),
            )
            .finalize(&keys)
            .unwrap();
        assert!(parse_published_payout_rails(&[good_10133]).has_bch_10133);

        // Valid Scruple 10022 (83-byte / 166-hex SQIsign pubkey + mint).
        let sqi_pk = "ab".repeat(83);
        let good_10022 = EventBuilder::new(Kind::Custom(10022), "")
            .tag(Tag::parse(["pubkey", &sqi_pk]).unwrap())
            .tag(
                Tag::parse([
                    "mint",
                    &"11".repeat(32),
                    "https://scruple.grownostr.org",
                ])
                .unwrap(),
            )
            .finalize(&keys)
            .unwrap();
        assert!(parse_published_payout_rails(&[good_10022]).has_scruple_10022);
    }

    #[test]
    fn merchant_has_payout_accepts_every_supported_rail() {
        let none = PublishedPayoutRails::default();
        assert!(!compute_merchant_has_payout(false, false, false, false, false, false, false, none));
        assert!(compute_merchant_has_payout(true, false, false, false, false, false, false, none));
        assert!(compute_merchant_has_payout(false, true, false, false, false, false, false, none));
        assert!(compute_merchant_has_payout(false, false, true, false, false, false, false, none));
        assert!(compute_merchant_has_payout(false, false, false, true, false, false, false, none));
        assert!(compute_merchant_has_payout(false, false, false, false, true, false, false, none));
        assert!(compute_merchant_has_payout(false, false, false, false, false, true, false, none));
        assert!(compute_merchant_has_payout(false, false, false, false, false, false, true, none));
        assert!(compute_merchant_has_payout(
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            PublishedPayoutRails {
                has_scruple_10022: true,
                ..Default::default()
            }
        ));
    }
}
