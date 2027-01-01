//! Modular Multi-Asset, Lane-Partitioned Checkout (`Route::ShopCheckout`).
//!
//! Backed by `Store<CheckoutFormState>` + `PanelErrorBoundary` + Compact Back `ShopHeader`:
//! - `authority.rs`: Live `30402` + `kind 5` + `30405` + `30406` + `0`/`10050`/`10019`/`10022`/`10133` + Event Market pre-flight
//! - `review.rs`: Fulfillment lane & multi-asset partition switcher + actionable price/stock recovery
//! - `shipping.rs`: Encrypted shopper presets (`SHOPPER_PRESETS`) + scoped weight-banded policies & flat options
//! - `payment.rs`: Multi-merchant `BTC`/`BCH`/`Scruple` + organizer fee settlement + durable claim locks + crash receipts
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
use crate::services::btc_price::{BCH_PRICES, BTC_PRICES, RateTableStoreExt};
use crate::services::payments::asset::PaymentAsset;
use crate::stores::payto_targets_cache;
use crate::stores::shop_database::PersistedShopReceipt;
use crate::stores::{profiles, shop_store};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_protocol::nip99_commerce::{
    calculate_organizer_fee_sats_at, convert_shipping_minor_exact, partition_checkout_batches,
    CheckoutBatch, FulfillmentLane, ShippingPricingRates,
};
use state::{
    build_shipping_pricing_rates, cart_items_to_lane_items, checkout_asset_to_payment_asset,
    group_fiat_items_for_bch, group_items_for_asset, items_for_checkout_batch,
    resolve_merchant_shipping, CheckoutFormState, CheckoutFormStateStoreExt, CheckoutStep,
    MerchantPayment, MerchantShippingQuote,
};
use std::collections::BTreeMap;

/// Convert a merchant's authorized **product-plus-shipping** commerce total (`amount`,
/// no fee-on-fee; pickup orders have `shipping == 0`) into satoshis so active Event Market
/// organizer fees (`calculate_organizer_fee_sats_at`) align strictly with the Event Markets v1
/// specification and seller-side sync verification (`W1-P1-17`).
fn commerce_total_to_sats_for_organizer_fee(
    effective_asset: PaymentAsset,
    commerce_total_minor: u64,
    shipping_minor_in_asset: u64,
    m_items: &[crate::utils::nip99::CartItem],
    rates: &ShippingPricingRates,
) -> Result<u64, String> {
    match effective_asset {
        PaymentAsset::BtcSats => Ok(commerce_total_minor),
        PaymentAsset::BchSats => {
            // Convert full BCH-sats commerce total (product + shipping) via exact rational FX
            // so buyer checkout and seller sync compute the exact same satoshi fee base.
            if let Ok(sats) =
                convert_shipping_minor_exact(commerce_total_minor, "BCH-SAT", "SATS", rates)
            {
                return Ok(sats);
            }
            // Only when shipping is 0 (e.g. Event Market pickup), fall back to direct item-to-sats.
            if shipping_minor_in_asset == 0 && !m_items.is_empty() {
                let mut direct_sats = 0u64;
                let mut all_direct = true;
                for item in m_items {
                    match shop_store::calculate_item_total_sats(item) {
                        Ok(s) => {
                            direct_sats = direct_sats
                                .checked_add(s)
                                .ok_or_else(|| "Organizer fee total overflow".to_string())?;
                        }
                        Err(_) => {
                            all_direct = false;
                            break;
                        }
                    }
                }
                if all_direct {
                    return Ok(direct_sats);
                }
            }
            Err("Live BTC/BCH FX rates unavailable to calculate Event Market organizer fee.".to_string())
        }
        PaymentAsset::ScrupleGrains => Err(
            "Active BTC organizer fee cannot be priced for Scruple-denominated Event Market items without a satoshi conversion rate."
                .to_string(),
        ),
    }
}

#[component]
pub fn ShopCheckout() -> Element {
    let form = use_store(CheckoutFormState::default);
    use_context_provider(|| form);
    let mut preflight = use_signal(|| Option::<shop_store::CheckoutPreflightReport>::None);
    let mut preflight_error = use_signal(|| Option::<String>::None);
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

    // Build real FX rates signature (NOT `.len()`!) so quotes recompute whenever FX prices change (`P1-23`).
    let fx_signature = {
        let btc_store = BTC_PRICES.resolve();
        let bch_store = BCH_PRICES.resolve();
        let btc_data = btc_store.data();
        let bch_data = bch_store.data();
        let btc_map = btc_data.read();
        let bch_map = bch_data.read();
        let btc_sorted: BTreeMap<&String, u64> =
            btc_map.iter().map(|(k, v)| (k, v.to_bits())).collect();
        let bch_sorted: BTreeMap<&String, u64> =
            bch_map.iter().map(|(k, v)| (k, v.to_bits())).collect();
        let mut sig = String::with_capacity(256);
        for (k, bits) in btc_sorted {
            sig.push_str("btc:");
            sig.push_str(k);
            sig.push('=');
            sig.push_str(&bits.to_string());
            sig.push(';');
        }
        for (k, bits) in bch_sorted {
            sig.push_str("bch:");
            sig.push_str(k);
            sig.push('=');
            sig.push_str(&bits.to_string());
            sig.push(';');
        }
        sig
    };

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

    // Full cart-item signature covering coords, quantities, prices, selected shipping, and event context (`P1-23`).
    let items_signature: String = active_items
        .iter()
        .map(|item| {
            format!(
                "{}|{}|{}|{}|{}|{}|{}|{}",
                item.product.coordinate,
                item.quantity,
                item.product.price.amount.to_bits(),
                item.product.price.currency,
                item.selected_shipping.as_deref().unwrap_or(""),
                item.event_market_coord.as_deref().unwrap_or(""),
                item.event_occurrence_coord.as_deref().unwrap_or(""),
                item.fulfillment_mode.as_deref().unwrap_or(""),
            )
        })
        .collect::<Vec<_>>()
        .join(";");

    // Trigger live checkout authority pre-flight whenever active items (IDs, qty, price, shipping, event ctx)
    // or manual re-verify nonce change (`P1-23`).
    let preflight_dep = (
        active_batch.as_ref().map(|b| b.batch_key.clone()),
        items_signature.clone(),
        preflight_nonce.track(),
    );
    let active_items_for_preflight = active_items.clone();
    use_effect(use_reactive(&preflight_dep, move |_| {
        let items_now = active_items_for_preflight.clone();
        preflight.set(None);
        preflight_error.set(None);
        if items_now.is_empty() {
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
                    if !preflight_guard.is_stale(stamp) {
                        preflight_error.set(Some(e));
                    }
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

    // Hydrate live merchant payment routes, exclusive shipping quotes, and Event Market organizer fees (`P1-23`, `P1-161`, `P1-166`).
    let prep_dep = (
        active_batch.as_ref().map(|b| b.batch_key.clone()),
        effective_asset,
        form.country().read().clone(),
        form.state_region().read().clone(),
        form.postal_code().read().clone(),
        preflight.read().as_ref().map(|r| r.verified_at),
        items_signature,
        fx_signature,
    );
    let active_items_for_prep = active_items.clone();
    use_effect(use_reactive(&prep_dep, move |_| {
        if merchant_payments
            .peek()
            .iter()
            .any(|p| p.paid || p.organizer_fee_paid)
        {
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
            Ok(g) => g,
            Err(e) => {
                pricing_error.set(Some(e));
                merchant_payments.set(Vec::new());
                all_merchants_have_route.set(false);
                return;
            }
        };

        let stamp = payment_prep_guard.bump();
        let preflight_snap = preflight.peek().clone();
        let dest_snap = form.peek().destination();
        let rates_snap = build_shipping_pricing_rates();

        spawn(async move {
            let now = crate::platform::timestamp::now_secs();
            let mut all_ok = true;
            let mut missing = Vec::new();
            let mut payments = Vec::new();
            let mut prep_blocking_err: Option<String> = None;

            for (pk, m_items, product_subtotal) in grouped {
                let pk_lower = pk.to_ascii_lowercase();
                let auth_opt = preflight_snap
                    .as_ref()
                    .and_then(|r| r.merchant_authorities.get(&pk_lower));

                // Prefer live preflight Kind-0 winner; fall back to `fetch_profile_fresh` (NEVER 24h-stale cache — `P1-166`).
                let fresh_profile = if auth_opt.is_some() {
                    None
                } else {
                    profiles::fetch_profile_fresh(&pk).await.ok()
                };

                let name = auth_opt
                    .and_then(|a| a.live_profile_name.clone())
                    .or_else(|| {
                        fresh_profile
                            .as_ref()
                            .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| {
                        profiles::get_profile(&pk)
                            .and_then(|p| p.display_name.or(p.name))
                            .filter(|s| !s.trim().is_empty())
                    })
                    .unwrap_or_else(|| format_npub_short(&pk));

                // Resolve ONE exclusive merchant-level shipping quote (fail closed — NEVER swallow errors or stack — `P1-23`, `P1-116`, `P1-117`, `P1-143`).
                let mut shipping_sats = 0u64;
                let mut shipping_option: Option<String> = None;
                let mut shipping_cost_minor: Option<u64> = None;
                let mut shipping_currency: Option<String> = None;
                let mut policy_quote = None;
                let amount: u64;

                match resolve_merchant_shipping(
                    &m_items,
                    auth_opt,
                    &dest_snap,
                    &rates_snap,
                    effective_asset,
                ) {
                    MerchantShippingQuote::NotRequired
                    | MerchantShippingQuote::IncludedOrArranged => {
                        amount = product_subtotal;
                    }
                    MerchantShippingQuote::Policy {
                        policy_coord,
                        quote,
                        shipping_minor_in_asset,
                        ..
                    } => {
                        shipping_sats = shipping_minor_in_asset;
                        shipping_option = Some(policy_coord);
                        shipping_cost_minor = Some(quote.amount_minor);
                        shipping_currency = Some(quote.currency.clone());
                        policy_quote = Some(quote);
                        match product_subtotal.checked_add(shipping_minor_in_asset) {
                            Some(sum) => amount = sum,
                            None => {
                                prep_blocking_err = Some(format!(
                                    "{name}: Order total overflow after adding shipping."
                                ));
                                break;
                            }
                        }
                    }
                    MerchantShippingQuote::Flat {
                        option_coord,
                        total_minor_in_asset,
                        currency,
                        ..
                    } => {
                        shipping_sats = total_minor_in_asset;
                        shipping_option = Some(option_coord);
                        shipping_cost_minor = Some(total_minor_in_asset);
                        shipping_currency = Some(currency);
                        match product_subtotal.checked_add(total_minor_in_asset) {
                            Some(sum) => amount = sum,
                            None => {
                                prep_blocking_err = Some(format!(
                                    "{name}: Order total overflow after adding flat shipping."
                                ));
                                break;
                            }
                        }
                    }
                    MerchantShippingQuote::SelectionRequired { reason }
                    | MerchantShippingQuote::Blocked { reason } => {
                        prep_blocking_err = Some(format!("{name}: {reason}"));
                        break;
                    }
                }

                // Resolve Event Market organizer fee & verified v2 evidence (`P1-161`, `P1-163`, `P1-165`, `P1-40`)
                let mut organizer_pubkey: Option<String> = None;
                let mut organizer_fee_sats: u64 = 0;
                let mut organizer_fee_lightning_address: Option<String> = None;
                let mut event_order_tags = None;

                let has_event_market_items = m_items
                    .iter()
                    .any(|i| i.event_market_coord.is_some() || i.event_occurrence_coord.is_some());
                if let Some(em) = auth_opt.and_then(|a| a.event_market.as_ref()) {
                    organizer_pubkey = Some(em.organizer_pubkey.clone());
                    event_order_tags = em.order_tags.clone();
                    if em.roster_created_at > now {
                        prep_blocking_err = Some(format!(
                            "{}: Event Market roster timestamp is in the future; checkout blocked.",
                            em.market_title
                        ));
                        break;
                    }
                    if em.organizer_fee_malformed {
                        prep_blocking_err = Some(format!(
                            "{}: Malformed Event Market organizer fee metadata; checkout blocked.",
                            em.market_title
                        ));
                        break;
                    }
                    if let Some(ref fee) = em.organizer_fee {
                        if let Err(e) = fee.validate() {
                            prep_blocking_err = Some(format!(
                                "{}: Invalid organizer fee terms: {e}",
                                em.market_title
                            ));
                            break;
                        }
                        if fee.is_active() && fee.is_expired_at(now) {
                            prep_blocking_err = Some(format!(
                                "{}: Organizer fee terms have expired; checkout blocked until renewed.",
                                em.market_title
                            ));
                            break;
                        }
                        if fee.is_effective_at(now) {
                            // Canonical Event Markets v1 fee base: product + shipping (no fee-on-fee;
                            // pickup orders have `shipping_sats == 0`, so `amount == product_subtotal`).
                            let commerce_total_sats = match commerce_total_to_sats_for_organizer_fee(
                                effective_asset,
                                amount,
                                shipping_sats,
                                &m_items,
                                &rates_snap,
                            ) {
                                Ok(s) => s,
                                Err(e) => {
                                    prep_blocking_err = Some(format!("{}: {e}", em.market_title));
                                    break;
                                }
                            };
                            let calc = calculate_organizer_fee_sats_at(commerce_total_sats, fee, now);
                            if calc > 0 {
                                let Some(addr) = fee
                                    .lightning_address
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|a| shop_store::feeds::is_valid_lightning_target(a))
                                else {
                                    prep_blocking_err = Some(format!(
                                        "{}: Active organizer fee is missing a valid Lightning address.",
                                        em.market_title
                                    ));
                                    break;
                                };
                                organizer_fee_sats = calc;
                                organizer_fee_lightning_address = Some(addr.to_string());
                            }
                        }
                    }
                } else if has_event_market_items {
                    // Fail CLOSED if live preflight authority disappeared or became `None`
                    // so Event Market items can never silently skip organizer fee or evidence checks (`P1-40`).
                    prep_blocking_err = Some(format!(
                        "{name}: Event Market authority and organizer fee terms must be verified live before checkout."
                    ));
                    break;
                }

                match effective_asset {
                    PaymentAsset::BtcSats => {
                        #[cfg(feature = "cashu")]
                        let (cashu_mints, cashu_p2pk) =
                            match nostrblue_core::lifecycle::shop_wallet_settlement_port() {
                                Some(port) => {
                                    match port.fetch_recipient_nutzap_target(pk.clone()).await {
                                        Some(target) => (target.sat_mints, target.p2pk_pubkey),
                                        None => (Vec::new(), None),
                                    }
                                }
                                None => (Vec::new(), None),
                            };
                        #[cfg(not(feature = "cashu"))]
                        let (cashu_mints, cashu_p2pk): (Vec<String>, Option<String>) =
                            (Vec::new(), None);

                        // Live Kind-0 `lud16` / `lud06` / NIP-A3 `lightning` resolution (`P1-166`).
                        let (lud16_opt, lud06_opt, lightning_target_opt) = if let Some(auth) = auth_opt {
                            (
                                auth.lud16.clone(),
                                auth.lud06.clone(),
                                auth.lightning_target
                                    .clone()
                                    .or_else(|| auth.lud16.clone())
                                    .or_else(|| auth.lud06.clone()),
                            )
                        } else if let Some(ref p) = fresh_profile {
                            let l16 = p
                                .lud16
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| shop_store::feeds::is_valid_lightning_target(s))
                                .map(str::to_string);
                            let l06 = p
                                .lud06
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| shop_store::feeds::is_valid_lightning_target(s))
                                .map(str::to_string);
                            let best = p
                                .lightning_destination()
                                .filter(|s| shop_store::feeds::is_valid_lightning_target(s))
                                .map(str::to_string);
                            (l16, l06, best)
                        } else {
                            (None, None, None)
                        };

                        let has_lightning = lightning_target_opt.is_some();
                        let has_cashu = !cashu_mints.is_empty() && cashu_p2pk.is_some();
                        if !has_lightning && !has_cashu {
                            all_ok = false;
                            missing.push(name.clone());
                        }
                        payments.push(MerchantPayment {
                            pubkey: pk,
                            name,
                            asset: PaymentAsset::BtcSats,
                            lud16: lud16_opt.unwrap_or_default(),
                            lud06: lud06_opt,
                            lightning_target: lightning_target_opt.unwrap_or_default(),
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
                            payment_reference: None,
                            organizer_pubkey,
                            organizer_fee_sats,
                            organizer_fee_lightning_address,
                            organizer_fee_paid: false,
                            organizer_fee_proof: None,
                            organizer_fee_invoice: None,
                            organizer_fee_payment_hash: None,
                            event_order_tags,
                            order_submitted: false,
                        });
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
                            match nostrblue_core::lifecycle::shop_wallet_settlement_port() {
                                Some(port) => {
                                    match port.fetch_recipient_scruple_tip_info(pk.clone()).await {
                                        Some(info) => (info.federations, info.active_sqisign_pk),
                                        None => (Vec::new(), None),
                                    }
                                }
                                None => (Vec::new(), None),
                            };
                        #[cfg(not(feature = "scruple"))]
                        let (scruple_feds, scruple_lock_pk): (
                            Vec<(String, String)>,
                            Option<String>,
                        ) = (Vec::new(), None);
                        let has_scruple =
                            !scruple_feds.is_empty() || scruple_lock_pk.is_some() || payto_l1.is_some();
                        if !has_scruple {
                            all_ok = false;
                            missing.push(name.clone());
                        }
                        payments.push(MerchantPayment {
                            pubkey: pk,
                            name,
                            asset: PaymentAsset::ScrupleGrains,
                            lud16: String::new(),
                            lud06: None,
                            lightning_target: String::new(),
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
                            payment_reference: None,
                            organizer_pubkey,
                            organizer_fee_sats,
                            organizer_fee_lightning_address,
                            organizer_fee_paid: false,
                            organizer_fee_proof: None,
                            organizer_fee_invoice: None,
                            organizer_fee_payment_hash: None,
                            event_order_tags,
                            order_submitted: false,
                        });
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
                        let store_bch = match nostrblue_core::lifecycle::shop_wallet_settlement_port()
                        {
                            Some(port) => port.fetch_recipient_bch_address(pk.clone()).await,
                            None => None,
                        };
                        #[cfg(not(feature = "bch"))]
                        let store_bch: Option<String> = None;
                        let cached_fresh_bch = if fresh_profile.is_none()
                            && auth_opt.is_some_and(|a| a.has_bch_config)
                        {
                            profiles::get_cached_profile(&pk)
                                .and_then(|p| p.bch_address)
                                .and_then(|raw| {
                                    nostrblue_protocol::bch_tips::normalize_cashaddr(&raw).ok()
                                })
                        } else {
                            None
                        };
                        let profile_bch = fresh_profile
                            .as_ref()
                            .and_then(|p| p.bch_address.as_deref())
                            .and_then(|raw| {
                                nostrblue_protocol::bch_tips::normalize_cashaddr(raw).ok()
                            })
                            .or(cached_fresh_bch);
                        let bch_addr = payto_bch.or(store_bch).or(profile_bch);
                        if bch_addr.is_none() {
                            all_ok = false;
                            missing.push(name.clone());
                        }
                        payments.push(MerchantPayment {
                            pubkey: pk,
                            name,
                            asset: PaymentAsset::BchSats,
                            lud16: String::new(),
                            lud06: None,
                            lightning_target: String::new(),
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
                            payment_reference: None,
                            organizer_pubkey,
                            organizer_fee_sats,
                            organizer_fee_lightning_address,
                            organizer_fee_paid: false,
                            organizer_fee_proof: None,
                            organizer_fee_invoice: None,
                            organizer_fee_payment_hash: None,
                            event_order_tags,
                            order_submitted: false,
                        });
                    }
                }
            }

            if payment_prep_guard.is_stale(stamp)
                || merchant_payments
                    .peek()
                    .iter()
                    .any(|p| p.paid || p.organizer_fee_paid)
            {
                return;
            }
            if let Some(err) = prep_blocking_err {
                pricing_error.set(Some(err));
                all_merchants_have_route.set(false);
                merchants_without_route.set(Vec::new());
                merchant_payments.set(Vec::new());
                return;
            }
            pricing_error.set(None);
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
                back_to: Some(crate::route_paths::shop_cart().into()),
                compact_title: Some(tr("marketplace.checkout")),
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
                                to: crate::route_paths::shop_home(),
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
                                    preflight_error: preflight_error.read().clone(),
                                    verifying: *verifying.read(),
                                    on_reverify: move |_| { preflight_nonce.bump(); },
                                }
                            },
                            CheckoutStep::Shipping => rsx! {
                                shipping::ShippingStep {
                                    active_items,
                                    effective_asset,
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

#[cfg(test)]
mod organizer_fee_checkout_tests {
    use super::*;
    use nostrblue_protocol::nip99_commerce::EventMarketOrganizerFee;

    #[test]
    fn organizer_fee_base_uses_product_plus_shipping_across_btc_and_bch_and_fails_closed_without_fx() {
        let rates = ShippingPricingRates {
            btc_usd: Some(100_000.0),
            bch_usd: Some(500.0),
            fiat_usd_rates: BTreeMap::from([("USD".to_string(), 1.0)]),
        };
        let fee = EventMarketOrganizerFee {
            state: "active".into(),
            fee_bps: Some(250), // 2.5%
            min_fee_sats: Some(0),
            lightning_address: Some("host@example.com".into()),
            expires_at: None,
        };

        // Shipped BTC order: 80,000 sats product + 20,000 sats shipping = 100,000 sats -> 2,500 sats fee
        let btc_base = commerce_total_to_sats_for_organizer_fee(
            PaymentAsset::BtcSats,
            100_000,
            20_000,
            &[],
            &rates,
        )
        .unwrap();
        assert_eq!(btc_base, 100_000);
        assert_eq!(calculate_organizer_fee_sats_at(btc_base, &fee, 1_750_000_000), 2_500);

        // Shipped BCH order: 20,000,000 BCH sats ($100 @ $500/BCH, incl. shipping) -> 100,000 BTC sats @ $100k/BTC -> 2,500 sats fee
        let bch_base = commerce_total_to_sats_for_organizer_fee(
            PaymentAsset::BchSats,
            20_000_000,
            4_000_000,
            &[],
            &rates,
        )
        .unwrap();
        assert_eq!(bch_base, 100_000);
        assert_eq!(calculate_organizer_fee_sats_at(bch_base, &fee, 1_750_000_000), 2_500);

        // Missing FX fails closed on BCH & Scruple
        let no_rates = ShippingPricingRates::default();
        assert!(commerce_total_to_sats_for_organizer_fee(
            PaymentAsset::BchSats,
            20_000_000,
            4_000_000,
            &[],
            &no_rates,
        )
        .is_err());
        assert!(commerce_total_to_sats_for_organizer_fee(
            PaymentAsset::ScrupleGrains,
            1_000_000,
            0,
            &[],
            &rates,
        )
        .is_err());
    }
}
