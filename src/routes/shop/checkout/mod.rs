//! Modular Multi-Asset, Lane-Partitioned Checkout (`Route::ShopCheckout`).
//!
//! Replaces the 3,383-LOC `shop_checkout.rs` monolith with clean, focused steps
//! backed by `Store<CheckoutFormState>` + `PanelErrorBoundary` + Compact Back `ShopHeader`:
//! - `authority.rs`: Live `30402` + `kind 5` + `30406` + indexer `0`/`10050`/`10019`/`10022`/`10133` pre-flight
//! - `review.rs`: Fulfillment lane & multi-asset partition switcher + price drift acceptance
//! - `shipping.rs`: Encrypted shopper presets (`SHOPPER_PRESETS`) + deterministic weight-banded policy quoting
//! - `payment.rs`: Multi-merchant `BTC`/`BCH`/`Scruple` payment execution + `LightningInvoicePanel` + encrypted crash receipts
//! - `complete.rs`: Confirmation + next-lane continuation

pub mod authority;
pub mod complete;
pub mod payment;
pub mod review;
pub mod shipping;
pub mod state;

use crate::components::icons::ShoppingBagIcon;
use crate::components::PanelErrorBoundary;
use crate::hooks::use_stale_guard;
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::routes::Route;
use crate::services::btc_price::{BCH_PRICES, BTC_PRICES, RateTableStoreExt};
use crate::services::payments::asset::PaymentAsset;
use crate::stores::payto_targets_cache;
use crate::stores::shop_database::PersistedShopReceipt;
use crate::stores::{profiles, shop_store};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::{
    partition_checkout_batches, CheckoutBatch, FulfillmentLane,
};
use state::{
    build_shipping_pricing_rates, cart_items_to_lane_items, checkout_asset_to_payment_asset,
    group_fiat_items_for_bch, group_items_for_asset, items_for_checkout_batch,
    quote_merchant_shipping_policy, CheckoutFormState, CheckoutFormStateStoreExt, CheckoutStep,
    MerchantPayment,
};

#[component]
pub fn ShopCheckout() -> Element {
    let form = use_store(CheckoutFormState::default);
    use_context_provider(|| form);
    let mut preflight = use_signal(|| Option::<shop_store::CheckoutPreflightReport>::None);
    let mut verifying = use_signal(|| false);
    let mut merchant_payments = use_signal(Vec::<MerchantPayment>::new);
    let mut all_merchants_have_route = use_signal(|| false);
    let mut merchants_without_route = use_signal(Vec::<String>::new);
    let mut pricing_error = use_signal(|| Option::<String>::None);
    let order_id = use_signal(|| Option::<String>::None);
    let mut crash_receipts = use_signal(Vec::<PersistedShopReceipt>::new);

    let preflight_guard = use_stale_guard();
    let payment_prep_guard = use_stale_guard();
    let preflight_nonce = use_stale_guard();

    // Hydrate FX rates & encrypted crash-recovery receipts on mount
    use_effect(move || {
        spawn(async move {
            let _ = shop_store::init_shop_store().await;
            spawn(async {
                crate::services::btc_price::ensure_prices_fresh().await;
            });
            if let Ok(recs) = shop_store::load_crash_receipts().await {
                crash_receipts.set(recs);
            }
        });
    });

    // Subscribe to FX ticks so quotes recompute reactively
    let _btc_tick = BTC_PRICES.resolve().data().read().len();
    let _bch_tick = BCH_PRICES.resolve().data().read().len();

    let cart_items = shop_store::CART_ITEMS.read().clone();
    let batches: Vec<CheckoutBatch> =
        partition_checkout_batches(&cart_items_to_lane_items(&cart_items));

    let active_batch: Option<CheckoutBatch> = {
        let sel = form.selected_batch_key().read().clone();
        sel.and_then(|k| batches.iter().find(|b| b.batch_key == k).cloned())
            .or_else(|| batches.first().cloned())
    };
    let active_items = active_batch
        .as_ref()
        .map(|b| items_for_checkout_batch(&cart_items, b))
        .unwrap_or_default();

    // Trigger live checkout authority pre-flight whenever the active batch items or manual nonce change
    let preflight_dep = (
        active_batch.as_ref().map(|b| b.batch_key.clone()),
        active_items.len(),
        preflight_nonce.track(),
    );
    let active_items_for_preflight = active_items.clone();
    use_effect(use_reactive(&preflight_dep, move |_| {
        let items_now = active_items_for_preflight.clone();
        if items_now.is_empty() {
            preflight.set(None);
            verifying.set(false);
            return;
        }
        let stamp = preflight_guard.bump();
        verifying.set(true);
        spawn(async move {
            match shop_store::run_checkout_authority_preflight(&items_now).await {
                Ok(rep) => {
                    if !preflight_guard.is_stale(stamp) {
                        preflight.set(Some(rep));
                    }
                }
                Err(e) => {
                    log::warn!("Checkout authority preflight failed: {e}");
                }
            }
            if !preflight_guard.is_stale(stamp) {
                verifying.set(false);
            }
        });
    }));

    let batch_asset = active_batch
        .as_ref()
        .map(|b| checkout_asset_to_payment_asset(b.asset))
        .unwrap_or(PaymentAsset::BtcSats);
    let all_active_are_fiat = batch_asset == PaymentAsset::BtcSats
        && !active_items.is_empty()
        && active_items.iter().all(|i| i.product.price.is_fiat());
    let fiat_bch_quote_total = if all_active_are_fiat {
        group_fiat_items_for_bch(&active_items)
            .ok()
            .map(|g| g.iter().map(|(_, _, amt)| *amt).sum())
    } else {
        None
    };
    let use_fiat_bch = cfg!(feature = "bch")
        && all_active_are_fiat
        && *form.pay_fiat_in_bch().read()
        && fiat_bch_quote_total.is_some();
    let effective_asset = if use_fiat_bch {
        PaymentAsset::BchSats
    } else {
        batch_asset
    };

    // Hydrate merchant payment routes + weight-banded shipping quotes for active batch
    let prep_dep = (
        active_batch.as_ref().map(|b| b.batch_key.clone()),
        effective_asset,
        form.country().read().clone(),
        form.state_region().read().clone(),
        form.postal_code().read().clone(),
        preflight.read().as_ref().map(|r| r.verified_at),
        active_items.len(),
    );
    let active_items_for_prep = active_items.clone();
    use_effect(use_reactive(&prep_dep, move |_| {
        if merchant_payments.peek().iter().any(|p| p.paid) {
            return;
        }
        let items_now = active_items_for_prep.clone();
        if items_now.is_empty() {
            merchant_payments.set(Vec::new());
            pricing_error.set(None);
            all_merchants_have_route.set(false);
            merchants_without_route.set(Vec::new());
            return;
        }
        let grouped = match if use_fiat_bch {
            group_fiat_items_for_bch(&items_now)
        } else {
            group_items_for_asset(&items_now, effective_asset)
        } {
            Ok(g) => {
                pricing_error.set(None);
                g
            }
            Err(e) => {
                pricing_error.set(Some(e));
                merchant_payments.set(Vec::new());
                return;
            }
        };

        let stamp = payment_prep_guard.bump();
        let preflight_snap = preflight.peek().clone();
        let dest_snap = form.peek().destination();
        let rates_snap = build_shipping_pricing_rates();

        spawn(async move {
            let mut all_ok = true;
            let mut missing = Vec::new();
            let mut payments = Vec::new();

            for (pk, m_items, mut amount) in grouped {
                let profile_res = profiles::fetch_profile(pk.clone()).await;
                let name = profile_res
                    .as_ref()
                    .ok()
                    .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format_npub_short(&pk));

                // Layer weight-banded shipping quote onto merchant subtotal across BTC, BCH, and Scruple
                let mut shipping_sats = 0u64;
                let mut shipping_option = m_items
                    .iter()
                    .find_map(|i| i.selected_shipping.clone());
                let mut shipping_cost_minor: Option<u64> = None;
                let mut shipping_currency: Option<String> = None;
                let merchant_shipping_opt = preflight_snap
                    .as_ref()
                    .and_then(|r| r.merchant_authorities.get(&pk.to_ascii_lowercase()))
                    .and_then(|a| a.shipping_policy.as_ref());
                let policy_quote = merchant_shipping_opt
                    .and_then(|opt| opt.policy_table.as_ref())
                    .and_then(|table| {
                        quote_merchant_shipping_policy(table, &m_items, &dest_snap, &rates_snap).ok()
                    });
                if let Some(ref pq) = policy_quote {
                    if let Some(opt) = merchant_shipping_opt {
                        shipping_option = Some(opt.coordinate.clone());
                    }
                    shipping_cost_minor = Some(pq.amount_minor);
                    shipping_currency = Some(pq.currency.clone());
                    match effective_asset {
                        PaymentAsset::BtcSats => {
                            if let Some(sats) = pq.amount_sats {
                                shipping_sats = sats;
                                amount = amount.saturating_add(sats);
                            }
                        }
                        PaymentAsset::BchSats => {
                            let bch_ship = if pq.amount_minor == 0 {
                                Some(0)
                            } else if pq.currency.eq_ignore_ascii_case("BCH-SAT")
                                || pq.currency.eq_ignore_ascii_case("BCH_SAT")
                                || pq.currency.eq_ignore_ascii_case("BCH")
                            {
                                Some(pq.amount_minor)
                            } else {
                                let digits = nostrblue_protocol::nip99_commerce::currency_fraction_digits(&pq.currency);
                                let major = (pq.amount_minor as f64) / 10_f64.powi(digits as i32);
                                crate::services::btc_price::fiat_to_bch_sats(major, &pq.currency)
                            };
                            if let Some(sats) = bch_ship {
                                shipping_sats = sats;
                                amount = amount.saturating_add(sats);
                            }
                        }
                        PaymentAsset::ScrupleGrains => {
                            if pq.currency.eq_ignore_ascii_case("GRAINS")
                                || pq.currency.eq_ignore_ascii_case("XSL")
                            {
                                shipping_sats = pq.amount_minor;
                                amount = amount.saturating_add(pq.amount_minor);
                            }
                        }
                    }
                } else if let Some(ref ship_ref) = shipping_option
                    && let Some(ship_opt) = shop_store::get_cached_shipping(ship_ref)
                {
                    let flat_minor = match effective_asset {
                        PaymentAsset::BtcSats => ship_opt.to_sats(),
                        PaymentAsset::BchSats => ship_opt.to_bch_sats().or_else(|| {
                            if ship_opt.base_price == 0.0 {
                                Some(0)
                            } else {
                                crate::services::btc_price::fiat_to_bch_sats(
                                    ship_opt.base_price,
                                    &ship_opt.currency,
                                )
                            }
                        }),
                        PaymentAsset::ScrupleGrains => ship_opt.to_grains(),
                    };
                    if let Some(cost) = flat_minor {
                        shipping_sats = cost;
                        shipping_cost_minor = Some(cost);
                        shipping_currency = Some(match effective_asset {
                            PaymentAsset::BtcSats => "SATS".to_string(),
                            PaymentAsset::BchSats => "BCH-SAT".to_string(),
                            PaymentAsset::ScrupleGrains => "GRAINS".to_string(),
                        });
                        amount = amount.saturating_add(cost);
                    }
                }

                match effective_asset {
                    PaymentAsset::BtcSats => {
                        #[cfg(feature = "cashu")]
                        let (cashu_mints, cashu_p2pk) =
                            match crate::stores::cashu::fetch_nutzap_info(&pk).await {
                                Ok(info) => {
                                    let mints: Vec<String> = info
                                        .mints
                                        .into_iter()
                                        .filter(|m| m.unit.eq_ignore_ascii_case("sat"))
                                        .map(|m| m.url)
                                        .collect();
                                    let p2pk = (!mints.is_empty() && !info.p2pk_pubkey.is_empty())
                                        .then_some(info.p2pk_pubkey);
                                    (mints, p2pk)
                                }
                                Err(_) => (Vec::new(), None),
                            };
                        #[cfg(not(feature = "cashu"))]
                        let (cashu_mints, cashu_p2pk): (Vec<String>, Option<String>) =
                            (Vec::new(), None);

                        let lud16_opt = profile_res
                            .as_ref()
                            .ok()
                            .and_then(|p| p.lud16.clone())
                            .filter(|s| !s.trim().is_empty());
                        let has_cashu = !cashu_mints.is_empty() && cashu_p2pk.is_some();
                        if lud16_opt.is_none() && !has_cashu {
                            all_ok = false;
                            missing.push(name.clone());
                        }
                        if lud16_opt.is_some() || has_cashu {
                            payments.push(MerchantPayment {
                                pubkey: pk,
                                name,
                                asset: PaymentAsset::BtcSats,
                                lud16: lud16_opt.unwrap_or_default(),
                                amount_sats: amount,
                                amount_grains: 0,
                                amount_bch_sats: 0,
                                shipping_sats,
                                shipping_option,
                                shipping_cost_minor,
                                shipping_currency,
                                policy_quote,
                                cashu_mints,
                                cashu_p2pk,
                                scruple_federations: Vec::new(),
                                scruple_lock_pubkey: None,
                                scruple_l1_address: None,
                                bch_address: None,
                                items: m_items,
                                invoice: None,
                                payment_hash: None,
                                paid: false,
                                preimage: None,
                                payment_medium: None,
                            });
                        }
                    }
                    PaymentAsset::ScrupleGrains => {
                        payto_targets_cache::fetch_targets(pk.clone()).await;
                        let payto_l1 = payto_targets_cache::peek_targets(&pk)
                            .unwrap_or_default()
                            .into_iter()
                            .find(|t| t.payto_type.eq_ignore_ascii_case("scruple"))
                            .map(|t| t.address);
                        #[cfg(feature = "scruple")]
                        let (scruple_feds, scruple_lock_pk) =
                            match crate::stores::scruple::fetch_tip_config(&pk, false).await {
                                Ok(Some(cfg)) => {
                                    let feds: Vec<(String, String)> = cfg
                                        .mints
                                        .iter()
                                        .map(|f| (f.fed_id.clone(), f.gateway_url.clone()))
                                        .collect();
                                    let pk_opt = (!cfg.active_sqisign_pk.is_empty())
                                        .then_some(cfg.active_sqisign_pk);
                                    (feds, pk_opt)
                                }
                                _ => (Vec::new(), None),
                            };
                        #[cfg(not(feature = "scruple"))]
                        let (scruple_feds, scruple_lock_pk): (
                            Vec<(String, String)>,
                            Option<String>,
                        ) = (Vec::new(), None);
                        if !scruple_feds.is_empty() || scruple_lock_pk.is_some() || payto_l1.is_some() {
                            payments.push(MerchantPayment {
                                pubkey: pk,
                                name,
                                asset: PaymentAsset::ScrupleGrains,
                                lud16: String::new(),
                                amount_sats: 0,
                                amount_grains: amount,
                                amount_bch_sats: 0,
                                shipping_sats,
                                shipping_option,
                                shipping_cost_minor,
                                shipping_currency,
                                policy_quote,
                                cashu_mints: Vec::new(),
                                cashu_p2pk: None,
                                scruple_federations: scruple_feds,
                                scruple_lock_pubkey: scruple_lock_pk,
                                scruple_l1_address: payto_l1,
                                bch_address: None,
                                items: m_items,
                                invoice: None,
                                payment_hash: None,
                                paid: false,
                                preimage: None,
                                payment_medium: None,
                            });
                        } else {
                            all_ok = false;
                            missing.push(name);
                        }
                    }
                    PaymentAsset::BchSats => {
                        payto_targets_cache::fetch_targets(pk.clone()).await;
                        let payto_bch = payto_targets_cache::peek_targets(&pk)
                            .unwrap_or_default()
                            .into_iter()
                            .find(|t| t.payto_type.eq_ignore_ascii_case("bitcoincash"))
                            .and_then(|t| {
                                nostrblue_protocol::bch_tips::normalize_cashaddr(&t.address).ok()
                            });
                        #[cfg(feature = "bch")]
                        let store_bch = crate::stores::bch::fetch_recipient_bch_info(&pk, false)
                            .await
                            .and_then(|info| info.primary_address().map(str::to_string));
                        #[cfg(not(feature = "bch"))]
                        let store_bch: Option<String> = None;
                        let profile_bch = profile_res
                            .as_ref()
                            .ok()
                            .and_then(|p| p.bch_address.as_deref())
                            .and_then(|raw| {
                                nostrblue_protocol::bch_tips::normalize_cashaddr(raw).ok()
                            });
                        let bch_addr = payto_bch.or(store_bch).or(profile_bch);
                        if bch_addr.is_some() {
                            payments.push(MerchantPayment {
                                pubkey: pk,
                                name,
                                asset: PaymentAsset::BchSats,
                                lud16: String::new(),
                                amount_sats: 0,
                                amount_grains: 0,
                                amount_bch_sats: amount,
                                shipping_sats,
                                shipping_option,
                                shipping_cost_minor,
                                shipping_currency,
                                policy_quote,
                                cashu_mints: Vec::new(),
                                cashu_p2pk: None,
                                scruple_federations: Vec::new(),
                                scruple_lock_pubkey: None,
                                scruple_l1_address: None,
                                bch_address: bch_addr,
                                items: m_items,
                                invoice: None,
                                payment_hash: None,
                                paid: false,
                                preimage: None,
                                payment_medium: None,
                            });
                        } else {
                            all_ok = false;
                            missing.push(name);
                        }
                    }
                }
            }

            if payment_prep_guard.is_stale(stamp) || merchant_payments.peek().iter().any(|p| p.paid)
            {
                return;
            }
            all_merchants_have_route.set(all_ok && !payments.is_empty());
            merchants_without_route.set(missing);
            merchant_payments.set(payments);
        });
    }));

    let current_step = *form.step().read();
    let has_physical_shipping = active_batch
        .as_ref()
        .is_some_and(|b| b.primary_lane == FulfillmentLane::Shipping);
    let has_disallowed_digital = !cfg!(feature = "direct_digital_payments")
        && active_items.iter().any(|i| i.product.format.is_digital());

    let active_total_sats: u64 = active_items
        .iter()
        .filter_map(|i| shop_store::calculate_item_total_sats(i).ok())
        .sum();
    let active_total_bch: u64 = if use_fiat_bch {
        fiat_bch_quote_total.unwrap_or(0)
    } else {
        active_items
            .iter()
            .filter_map(|i| shop_store::calculate_item_total_bch_sats(i).ok())
            .sum()
    };
    let active_total_grains: u64 = active_items
        .iter()
        .filter_map(|i| shop_store::calculate_item_total_grains(i).ok())
        .sum();

    rsx! {
        document::Title { "Checkout · Marketplace · nostr.blue" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader {
                active_tab: ShopHubTab::Other,
                back_to: Some(Route::ShopCart {}),
                compact_title: Some("Checkout".to_string()),
            }

            div { class: "max-w-3xl mx-auto px-4 py-5 space-y-5",
                // Step Progress Strip
                if current_step != CheckoutStep::Complete && !cart_items.is_empty() {
                    div { class: "flex items-center justify-center gap-2 text-xs",
                        StepPill { label: "1. Review", active: current_step == CheckoutStep::Review, done: matches!(current_step, CheckoutStep::Shipping | CheckoutStep::Payment) }
                        if has_physical_shipping {
                            span { class: "text-muted-foreground", "·" }
                            StepPill { label: "2. Shipping", active: current_step == CheckoutStep::Shipping, done: current_step == CheckoutStep::Payment }
                            span { class: "text-muted-foreground", "·" }
                            StepPill { label: "3. Payment", active: current_step == CheckoutStep::Payment, done: false }
                        } else {
                            span { class: "text-muted-foreground", "·" }
                            StepPill { label: "2. Payment", active: current_step == CheckoutStep::Payment, done: false }
                        }
                    }
                }

                PanelErrorBoundary { label: "checkout",
                    if current_step == CheckoutStep::Complete {
                        complete::CompleteStep { order_id: order_id.read().clone() }
                    } else if active_batch.is_none() || active_items.is_empty() {
                        div { class: "rounded-3xl border border-border/80 bg-card p-12 text-center space-y-4",
                            ShoppingBagIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                            h2 { class: "text-lg font-bold text-foreground", "Your Cart is Empty" }
                            p { class: "text-xs text-muted-foreground", "Add items from any storefront or Event Market before checking out." }
                            Link {
                                to: Route::ShopHome { query: Default::default() },
                                class: "inline-flex px-5 py-2.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground",
                                "Browse Marketplace"
                            }
                        }
                    } else if let Some(batch) = active_batch {
                        match current_step {
                            CheckoutStep::Review => rsx! {
                                review::ReviewStep {
                                    batches,
                                    active_batch: batch,
                                    active_items,
                                    effective_asset,
                                    active_total_sats,
                                    active_total_bch_sats: active_total_bch,
                                    active_total_grains,
                                    all_active_are_fiat,
                                    fiat_bch_quote_total,
                                    has_physical_shipping,
                                    has_disallowed_digital,
                                    preflight: preflight.read().clone(),
                                    verifying: *verifying.read(),
                                    on_reverify: move |_| { preflight_nonce.bump(); },
                                }
                            },
                            CheckoutStep::Shipping => rsx! {
                                shipping::ShippingStep {
                                    active_items,
                                    preflight: preflight.read().clone(),
                                }
                            },
                            CheckoutStep::Payment => rsx! {
                                payment::PaymentStep {
                                    effective_asset,
                                    active_items,
                                    merchant_payments,
                                    all_merchants_have_route: *all_merchants_have_route.read(),
                                    merchants_without_route: merchants_without_route.read().clone(),
                                    pricing_error: pricing_error.read().clone(),
                                    has_physical_shipping,
                                    order_id,
                                    crash_receipts,
                                }
                            },
                            CheckoutStep::Complete => rsx! {
                                complete::CompleteStep { order_id: order_id.read().clone() }
                            },
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn StepPill(label: &'static str, active: bool, done: bool) -> Element {
    let cls = if active {
        "px-3 py-1 rounded-full font-semibold bg-primary text-primary-foreground"
    } else if done {
        "px-3 py-1 rounded-full font-medium bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
    } else {
        "px-3 py-1 rounded-full font-medium bg-muted/60 text-muted-foreground"
    };
    rsx! {
        span { class: "{cls}", "{label}" }
    }
}
