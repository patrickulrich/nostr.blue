//! Checkout Step 3: Multi-Merchant Multi-Asset Payment Execution (`payment.rs`).
//!
//! - Synchronous click-race lock + durable per-order claim lock (`platform::storage`)
//!   with deterministic `order_id_override` (`P1-26`)
//! - Runs settlement & Kind-16 order submission in `spawn_forever_catch_unwind` with
//!   unmount-safe `.try_write()`/`.try_peek()` guards so navigating away mid-payment
//!   never cancels order submission after funds leave (`P1-26`)
//! - Evaluates `WalletRailPicker` across ALL merchants including Cashu mint intersection
//!   AND Scruple federation intersection (`P1-26`)
//! - Supports both `lud16` and `lud06` LNURL endpoints (`P1-166`)
//! - Settles Event Market organizer fees prior to merchant principal settlement, blocks
//!   direct Pay-Later bypass while an organizer fee is active, and attaches verified v2
//!   Event Market tags & organizer fee proofs (`P1-161`, `P1-163`, `P1-165`)
//! - Passes real per-merchant `payment_method_override`, `payment_reference_override`,
//!   and full canonical `30406:` shipping metadata to both paid AND Pay-Later orders
//!   (`P1-26`, `P1-116`)
//! - Enforces Play Store feature isolation (`cashu`, `bch`, `scruple`, `spark`, `external_payment_uris`)

use super::state::{
    btc_checkout_cashu_target, check_merchant_invoice, checkout_batch_fingerprint,
    clear_persisted_receipts_db, persist_merchant_receipt_db, persist_organizer_fee_receipt_db,
    proofs_by_merchant, scruple_checkout_ecash_target, scruple_proofs_by_merchant,
    CheckoutFormState, CheckoutFormStateStoreExt, CheckoutStep, MerchantPayment,
};
use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, ShieldIcon};
#[cfg(feature = "cashu")]
use crate::components::icons::LockIcon;
use crate::components::{CopyButton, LightningInvoicePanel, QrCodeSvg, WalletRailPicker};
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::services::lnurl;
use crate::services::payments::asset::PaymentAsset;
use crate::services::payments::coordinator::{self, CoordinatorPayOutcome, PaymentTarget};
use crate::stores::nwc_store::{self, NwcPayOutcome};
use crate::stores::shop_database::PersistedShopReceipt;
use crate::stores::shop_store::{
    self, create_bch_shop_order_with_proofs, create_pay_later_order_with_meta,
    create_scruple_shop_order_with_proofs, create_shop_order_with_proofs,
};
use crate::utils::format::format_sats_with_separator;
use crate::utils::nip99::CartItem;
use crate::utils::nips::nipa3::PayToTarget;
use dioxus::prelude::*;
use nostrblue_protocol::bch_tips::format_bch_auto;
use nostrblue_protocol::bch_uri::format_bch_payment_uri;
use nostrblue_protocol::scruple_tips::format_scruple_auto;
use nostrblue_protocol::wallet_keys::rail_ids;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Durable per-order checkout claim lock persisted before ANY wallet/LNURL I/O (`P1-26`, `P2-44`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CheckoutClaimLock {
    fingerprint: String,
    order_id: String,
    claimed_at: u64,
    /// Lowercase merchant pubkeys whose encrypted Kind-16/17 orders have already been
    /// delivered & persisted in this batch so partial-delivery retries never duplicate sends.
    #[serde(default)]
    submitted_merchants: Vec<String>,
}

fn claim_lock_storage_key(fingerprint: &str) -> String {
    let scope = crate::stores::nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex().to_ascii_lowercase())
        .unwrap_or_else(|_| "anon".to_string());
    format!("shop_checkout_claim_v1:{scope}:{fingerprint}")
}

fn deterministic_order_id_for_fingerprint(fingerprint: &str) -> String {
    let prefix: String = fingerprint.chars().take(24).collect();
    format!("ord-{prefix}")
}

fn read_claim_lock(fingerprint: &str) -> Option<CheckoutClaimLock> {
    let key = claim_lock_storage_key(fingerprint);
    crate::platform::storage::get::<CheckoutClaimLock>(&key).ok()
}

fn acquire_or_resume_claim_lock(
    fingerprint: &str,
    allow_existing_resume: bool,
) -> Result<CheckoutClaimLock, CheckoutClaimLock> {
    if let Some(existing) = read_claim_lock(fingerprint) {
        if allow_existing_resume {
            return Ok(existing);
        }
        return Err(existing);
    }
    let lock = CheckoutClaimLock {
        fingerprint: fingerprint.to_string(),
        order_id: deterministic_order_id_for_fingerprint(fingerprint),
        claimed_at: crate::platform::timestamp::now_secs(),
        submitted_merchants: Vec::new(),
    };
    let key = claim_lock_storage_key(fingerprint);
    if let Err(e) = crate::platform::storage::set(&key, &lock) {
        log::warn!("Failed to persist checkout claim lock: {e}");
    } else if let Err(e) = crate::platform::storage::flush() {
        log::warn!("Failed to flush checkout claim lock: {e}");
    }
    Ok(lock)
}

fn record_claim_lock_submitted_merchant(fingerprint: &str, merchant_pubkey: &str) {
    let norm = merchant_pubkey.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return;
    }
    let mut lock = read_claim_lock(fingerprint).unwrap_or_else(|| CheckoutClaimLock {
        fingerprint: fingerprint.to_string(),
        order_id: deterministic_order_id_for_fingerprint(fingerprint),
        claimed_at: crate::platform::timestamp::now_secs(),
        submitted_merchants: Vec::new(),
    });
    if !lock.submitted_merchants.contains(&norm) {
        lock.submitted_merchants.push(norm);
        let key = claim_lock_storage_key(fingerprint);
        if let Err(e) = crate::platform::storage::set(&key, &lock) {
            log::warn!("Failed to update checkout claim lock submitted merchants: {e}");
        } else if let Err(e) = crate::platform::storage::flush() {
            log::warn!("Failed to flush checkout claim lock submitted merchants: {e}");
        }
    }
}

fn is_merchant_submitted_in_claim_lock(fingerprint: &str, merchant_pubkey: &str) -> bool {
    let norm = merchant_pubkey.trim().to_ascii_lowercase();
    read_claim_lock(fingerprint)
        .is_some_and(|lock| lock.submitted_merchants.iter().any(|pk| pk == &norm))
}

fn clear_claim_lock(fingerprint: &str) {
    let key = claim_lock_storage_key(fingerprint);
    let _ = crate::platform::storage::delete(&key);
    let _ = crate::platform::storage::flush();
}

/// Unmount-safe `Signal` setter for detached `spawn_forever_catch_unwind` tasks (`P1-26`).
fn try_set<T: 'static>(mut sig: Signal<T>, value: T) {
    if let Ok(mut w) = sig.try_write() {
        *w = value;
    }
}

/// Fetch a BOLT11 invoice from EITHER a `lud16` Lightning Address (`user@domain`)
/// OR a `lud06` bech32 LNURL-pay string (`lnurl1...`) (`P1-166`).
async fn fetch_lnurl_invoice(
    target: &str,
    amount_sats: u64,
    comment: Option<&str>,
) -> Result<String, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("No Lightning address or LNURL configured".to_string());
    }
    if trimmed.to_ascii_lowercase().starts_with("lnurl1") {
        let url = lnurl::decode_lud06(trimmed).map_err(|e| e.to_string())?;
        let pay_info = lnurl::fetch_lnurl_pay_info_simple(&url)
            .await
            .map_err(|e| e.to_string())?;
        let amount_msats = amount_sats
            .checked_mul(1_000)
            .ok_or_else(|| "Invoice amount overflow".to_string())?;
        if amount_msats == 0
            || amount_msats < pay_info.min_sendable
            || amount_msats > pay_info.max_sendable
        {
            return Err(format!(
                "Amount ({amount_sats} sats) is outside recipient LNURL limits ({}..={} sats)",
                pay_info.min_sendable.div_ceil(1_000),
                pay_info.max_sendable / 1_000
            ));
        }
        let resp = lnurl::request_simple_invoice(&pay_info.callback, amount_msats, comment)
            .await
            .map_err(|e| e.to_string())?;
        Ok(resp.pr)
    } else {
        lnurl::get_invoice_from_lud16(trimmed, amount_sats, comment)
            .await
            .map_err(|e| e.to_string())
    }
}

enum Bolt11PayResult {
    Paid { proof: String },
    Ambiguous { reason: String },
    Failed { reason: String },
    ManualQrRequired,
}

#[cfg_attr(not(any(feature = "spark", feature = "cashu")), allow(unused_variables))]
async fn try_pay_bolt11_via_rail(
    rail: &str,
    amount_sats: u64,
    invoice: &str,
    payment_hash: &str,
    recipient_pk: Option<&str>,
) -> Bolt11PayResult {
    #[cfg(feature = "spark")]
    if rail == rail_ids::SPARK {
        let target = PaymentTarget {
            amount_sats,
            bolt11: Some(invoice.to_string()),
            recipient_pubkey: recipient_pk.map(str::to_string),
            ..Default::default()
        };
        return match coordinator::pay_via_rail(rail_ids::SPARK, &target, None).await {
            CoordinatorPayOutcome::Paid { proof, .. } => {
                let rec = if proof.len() == 64 && proof.chars().all(|c| c.is_ascii_hexdigit()) {
                    proof
                } else if payment_hash.len() == 64
                    && payment_hash.chars().all(|c| c.is_ascii_hexdigit())
                {
                    format!("spark_settled:{payment_hash}")
                } else {
                    "manual_payment".to_string()
                };
                Bolt11PayResult::Paid { proof: rec }
            }
            CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                Bolt11PayResult::Ambiguous { reason }
            }
            CoordinatorPayOutcome::Failed { reason, .. } => Bolt11PayResult::Failed { reason },
        };
    }

    #[cfg(feature = "cashu")]
    if rail == rail_ids::CASHU_LIGHTNING {
        let target = PaymentTarget {
            amount_sats,
            bolt11: Some(invoice.to_string()),
            recipient_pubkey: recipient_pk.map(str::to_string),
            ..Default::default()
        };
        return match coordinator::pay_via_rail(rail_ids::CASHU_LIGHTNING, &target, None).await {
            CoordinatorPayOutcome::Paid { proof, .. } => Bolt11PayResult::Paid { proof },
            CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                Bolt11PayResult::Ambiguous { reason }
            }
            CoordinatorPayOutcome::Failed { reason, .. } => Bolt11PayResult::Failed { reason },
        };
    }

    if rail == rail_ids::WEBLN {
        let target = PaymentTarget {
            amount_sats,
            bolt11: Some(invoice.to_string()),
            ..Default::default()
        };
        return match coordinator::pay_via_rail(rail_ids::WEBLN, &target, None).await {
            CoordinatorPayOutcome::Paid { proof, .. } => Bolt11PayResult::Paid { proof },
            CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                Bolt11PayResult::Ambiguous { reason }
            }
            CoordinatorPayOutcome::Failed { reason, .. } => Bolt11PayResult::Failed { reason },
        };
    }

    if rail == rail_ids::NWC && nwc_store::is_connected() {
        return match nwc_store::pay_invoice_verified(invoice.to_string()).await {
            NwcPayOutcome::Paid { preimage, .. } => {
                let rec = preimage
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| format!("nwc_settled:{payment_hash}"));
                Bolt11PayResult::Paid { proof: rec }
            }
            NwcPayOutcome::Ambiguous(reason) => Bolt11PayResult::Ambiguous { reason },
            NwcPayOutcome::Failed(reason) => Bolt11PayResult::Failed { reason },
        };
    }

    Bolt11PayResult::ManualQrRequired
}

/// Format the shipping cost label for a merchant payment row using the actual settlement
/// asset (and native shipping currency when distinct), never hardcoding `"sats"` (`CM-ORD-10`).
fn format_payment_shipping_label(p: &MerchantPayment) -> Option<String> {
    if p.shipping_sats == 0 {
        return None;
    }
    let asset_str = match p.asset {
        PaymentAsset::BtcSats => format!("{} sats", format_sats_with_separator(p.shipping_sats)),
        PaymentAsset::BchSats => format_bch_auto(p.shipping_sats),
        PaymentAsset::ScrupleGrains => format_scruple_auto(p.shipping_sats),
    };
    if let (Some(minor), Some(cur)) = (p.shipping_cost_minor, p.shipping_currency.as_deref()) {
        let norm_cur = nostrblue_protocol::nip99_commerce::normalize_currency_identity(cur);
        let same_unit = match p.asset {
            PaymentAsset::BtcSats => norm_cur == "SATS",
            PaymentAsset::BchSats => norm_cur == "BCH-SAT",
            PaymentAsset::ScrupleGrains => norm_cur == "GRAINS",
        };
        if minor > 0 && !norm_cur.is_empty() && !same_unit {
            let native_str = shop_store::format_minor_amount_for_currency(minor, &norm_cur);
            return Some(format!("(incl. {native_str} / {asset_str} shipping)"));
        }
    }
    Some(format!("(incl. {asset_str} shipping)"))
}

/// Build complete per-merchant `MerchantCheckoutMeta` carrying canonical `30406:` shipping
/// coordinates, quote snapshot, buyer contact (`email`/`phone`), real payment method &
/// reference overrides, organizer fee proof, verified v2 Event Market tags, and deterministic
/// `order_id_override` (`P1-26`, `P1-116`, `P1-161`, `P1-163`, `P1-165`, `MKT-06`).
fn build_merchant_meta(
    asset: PaymentAsset,
    payments: &[MerchantPayment],
    claimed_order_id: Option<&str>,
    buyer_email: Option<&str>,
    buyer_phone: Option<&str>,
    is_pay_later: bool,
) -> HashMap<(String, PaymentAsset), shop_store::MerchantCheckoutMeta> {
    let clean_email = buyer_email
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_phone = buyer_phone
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    payments
        .iter()
        .map(|p| {
            let total_minor = match asset {
                PaymentAsset::BtcSats => Some(p.amount_sats),
                PaymentAsset::ScrupleGrains => Some(p.amount_grains),
                PaymentAsset::BchSats => Some(p.amount_bch_sats),
            };
            let canonical_ship_opt = p
                .shipping_option
                .as_deref()
                .and_then(shop_store::canonicalize_shipping_coord)
                .or_else(|| p.shipping_option.clone());
            let real_reference = if is_pay_later {
                None
            } else {
                p.payment_reference
                    .clone()
                    .or_else(|| p.invoice.clone())
                    .or_else(|| p.bch_address.clone())
                    .or_else(|| p.scruple_l1_address.clone())
                    .or_else(|| p.cashu_mints.first().cloned())
                    .or_else(|| {
                        p.scruple_federations.first().map(|(fid, url)| {
                            if !url.is_empty() {
                                url.clone()
                            } else {
                                fid.clone()
                            }
                        })
                    })
            };
            let per_merchant_oid = claimed_order_id.map(|oid| {
                shop_store::derive_merchant_order_id(Some(oid), oid, &p.pubkey, payments.len(), None)
            });
            #[allow(clippy::needless_update)]
            let meta = shop_store::MerchantCheckoutMeta {
                settlement_asset: Some(asset),
                total_minor,
                shipping_option: canonical_ship_opt,
                shipping_cost_minor: p.shipping_cost_minor,
                shipping_currency: p.shipping_currency.clone(),
                shipping_quote_json: p
                    .policy_quote
                    .as_ref()
                    .and_then(|q| serde_json::to_string(q).ok()),
                buyer_email: clean_email.clone(),
                buyer_phone: clean_phone.clone(),
                payment_method_override: if is_pay_later {
                    None
                } else {
                    p.payment_medium.clone()
                },
                payment_reference_override: real_reference,
                organizer_fee_sats: (p.organizer_fee_sats > 0).then_some(p.organizer_fee_sats),
                organizer_fee_proof: p.organizer_fee_proof.clone(),
                event_order_tags: p.event_order_tags.clone(),
                order_id_override: per_merchant_oid,
                already_submitted: p.order_submitted,
                ..Default::default()
            };
            ((p.pubkey.clone(), asset), meta)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn submit_paid_shop_order_detached(
    asset: PaymentAsset,
    batch_items: Vec<CartItem>,
    payments: Vec<MerchantPayment>,
    shipping_address: Option<String>,
    buyer_email: Option<String>,
    buyer_phone: Option<String>,
    claim_fingerprint: String,
    claimed_order_id: Option<String>,
    merchant_payments: Signal<Vec<MerchantPayment>>,
    lightning_invoice: Signal<Option<String>>,
    show_invoice_qr: Signal<bool>,
    paying_organizer_fee: Signal<bool>,
    show_scruple_manual_idx: Signal<Option<usize>>,
    show_bch_manual_idx: Signal<Option<usize>>,
    payment_processing: Signal<bool>,
    order_id: Signal<Option<String>>,
    order_warning: Signal<Option<String>>,
    pending_order_retry: Signal<bool>,
    form: Store<CheckoutFormState>,
) {
    let mut payments_work = payments;
    let items: Vec<CartItem> = if payments_work.is_empty() {
        batch_items
    } else {
        payments_work
            .iter()
            .flat_map(|p| p.items.iter().cloned())
            .collect()
    };

    // Build deterministic per-merchant metadata across the full batch UP FRONT so
    // multi-merchant checkouts assign unique, collision-free per-merchant `order_id_override`
    // values even when submitted incrementally one merchant at a time (`P2-44`).
    let full_merchant_meta = build_merchant_meta(
        asset,
        &payments_work,
        claimed_order_id.as_deref(),
        buyer_email.as_deref(),
        buyer_phone.as_deref(),
        false,
    );

    let mut primary_submitted_id: Option<String> = None;
    let mut submit_err: Option<String> = None;

    for idx in 0..payments_work.len() {
        let pk = payments_work[idx].pubkey.clone();
        let meta_entry = full_merchant_meta
            .get(&(pk.clone(), asset))
            .cloned()
            .unwrap_or_default();
        if let Some(ref oid) = meta_entry.order_id_override
            && primary_submitted_id.is_none()
        {
            primary_submitted_id = Some(oid.clone());
        }
        if payments_work[idx].order_submitted
            || is_merchant_submitted_in_claim_lock(&claim_fingerprint, &pk)
        {
            payments_work[idx].order_submitted = true;
            try_set(merchant_payments, payments_work.clone());
            continue;
        }

        let single_slice = std::slice::from_ref(&payments_work[idx]);
        let single_items = payments_work[idx].items.clone();
        let single_proof = payments_work[idx].preimage.clone().unwrap_or_default();
        let single_shipping_opt = payments_work[idx]
            .shipping_option
            .as_deref()
            .and_then(shop_store::canonicalize_shipping_coord)
            .or_else(|| payments_work[idx].shipping_option.clone());
        let mut single_meta = HashMap::new();
        single_meta.insert(pk.clone(), meta_entry);

        let per_merchant_result = match asset {
            PaymentAsset::ScrupleGrains => {
                let merchant_proofs = scruple_proofs_by_merchant(single_slice);
                let payment_medium = match payments_work[idx].payment_medium.as_deref() {
                    Some("scruple_ecash") => "scruple_ecash",
                    Some("scruple_onchain") => "scruple_onchain",
                    _ => "scruple",
                };
                create_scruple_shop_order_with_proofs(
                    single_items,
                    shipping_address.clone(),
                    single_shipping_opt,
                    payment_medium,
                    &single_proof,
                    merchant_proofs,
                    single_meta,
                )
                .await
            }
            PaymentAsset::BchSats => {
                let merchant_proofs = proofs_by_merchant(single_slice);
                let mut merchant_amounts = HashMap::new();
                merchant_amounts.insert(pk.clone(), payments_work[idx].amount_bch_sats);
                create_bch_shop_order_with_proofs(
                    single_items,
                    shipping_address.clone(),
                    single_shipping_opt,
                    "bch_onchain",
                    &single_proof,
                    merchant_proofs,
                    merchant_amounts,
                    single_meta,
                )
                .await
            }
            PaymentAsset::BtcSats => {
                let merchant_proofs = proofs_by_merchant(single_slice);
                let payment_medium = match payments_work[idx].payment_medium.as_deref() {
                    Some("cashu") => "cashu",
                    Some("lightning") => "lightning",
                    _ if single_proof.starts_with("cashu") => "cashu",
                    _ => "lightning",
                };
                create_shop_order_with_proofs(
                    single_items,
                    shipping_address.clone(),
                    single_shipping_opt,
                    payment_medium,
                    &single_proof,
                    merchant_proofs,
                    single_meta,
                )
                .await
            }
        };

        match per_merchant_result {
            Ok(id) => {
                if primary_submitted_id.is_none() {
                    primary_submitted_id = Some(id);
                }
                payments_work[idx].order_submitted = true;
                record_claim_lock_submitted_merchant(&claim_fingerprint, &pk);
                clear_persisted_receipts_db(std::slice::from_ref(&payments_work[idx])).await;
                try_set(merchant_payments, payments_work.clone());
            }
            Err(e) => {
                submit_err = Some(format!("{}: {e}", payments_work[idx].name));
                break;
            }
        }
    }

    let submit_result: Result<String, String> = match submit_err {
        None => Ok(primary_submitted_id
            .or(claimed_order_id)
            .unwrap_or_else(crate::utils::format::generate_unique_id)),
        Some(e) => Err(e),
    };

    match submit_result {
        Ok(id) => {
            clear_persisted_receipts_db(&payments_work).await;
            clear_claim_lock(&claim_fingerprint);
            shop_store::remove_cart_items_for_batch(&items);
            try_set(order_id, Some(id));
            try_set(order_warning, None);
            try_set(pending_order_retry, false);
            try_set(show_invoice_qr, false);
            try_set(paying_organizer_fee, false);
            try_set(show_scruple_manual_idx, None);
            try_set(show_bch_manual_idx, None);
            try_set(lightning_invoice, None);
            try_set(merchant_payments, Vec::new());
            let mut step_store = form.step();
            if let Ok(mut w) = step_store.try_write() {
                *w = CheckoutStep::Complete;
            }
        }
        Err(e) => {
            log::error!("Failed to send order after payment: {e}");
            // Keep claim lock AND unsubmitted receipts intact so retrying sends ONLY remaining merchants!
            try_set(merchant_payments, payments_work);
            try_set(pending_order_retry, true);
            try_set(show_invoice_qr, false);
            try_set(paying_organizer_fee, false);
            try_set(show_scruple_manual_idx, None);
            try_set(show_bch_manual_idx, None);
            try_set(lightning_invoice, None);
            try_set(
                order_warning,
                Some(format!(
                    "Payments succeeded, but sending the encrypted Kind-16 order failed: {e}. Already-delivered merchants were saved; remaining receipts are preserved securely below — click \"Retry Sending Order\" or copy proofs to contact the seller."
                )),
            );
        }
    }
    try_set(payment_processing, false);
}

#[allow(clippy::too_many_arguments)]
async fn process_merchant_payments_detached(
    start_idx: usize,
    is_resume: bool,
    asset: PaymentAsset,
    batch_items: Vec<CartItem>,
    mut payments_state: Vec<MerchantPayment>,
    shipping_address: Option<String>,
    buyer_email: Option<String>,
    buyer_phone: Option<String>,
    buyer_note: Option<String>,
    chosen_rail: String,
    #[cfg(feature = "cashu")]
    cashu_escrow_lock_days: Option<u64>,
    merchant_payments: Signal<Vec<MerchantPayment>>,
    current_merchant_idx: Signal<usize>,
    lightning_invoice: Signal<Option<String>>,
    show_invoice_qr: Signal<bool>,
    paying_organizer_fee: Signal<bool>,
    show_scruple_manual_idx: Signal<Option<usize>>,
    show_bch_manual_idx: Signal<Option<usize>>,
    payment_processing: Signal<bool>,
    payment_error: Signal<Option<String>>,
    ambiguous_payment: Signal<Option<String>>,
    claim_lock_warning: Signal<Option<String>>,
    order_id: Signal<Option<String>>,
    order_warning: Signal<Option<String>>,
    pending_order_retry: Signal<bool>,
    form: Store<CheckoutFormState>,
) {
    try_set(payment_error, None);

    let has_active_organizer_fee = payments_state.iter().any(|p| p.organizer_fee_sats > 0);
    if chosen_rail == rail_ids::PAY_LATER && has_active_organizer_fee {
        try_set(
            payment_error,
            Some(
                "Pay Later cannot be used while an Event Market organizer fee is active. Please settle with an instant or QR payment method."
                    .to_string(),
            ),
        );
        try_set(payment_processing, false);
        return;
    }

    let fingerprint = checkout_batch_fingerprint(asset, &payments_state, shipping_address.as_deref());
    let any_paid_in_session =
        is_resume || payments_state.iter().any(|p| p.paid || p.organizer_fee_paid);
    let claim = match acquire_or_resume_claim_lock(&fingerprint, any_paid_in_session) {
        Ok(lock) => {
            try_set(claim_lock_warning, None);
            lock
        }
        Err(existing) => {
            try_set(
                claim_lock_warning,
                Some(format!(
                    "An active or previously attempted payment claim exists for this exact cart (order {}). Verify your wallet and Orders history before unlocking retry.",
                    existing.order_id
                )),
            );
            try_set(payment_processing, false);
            return;
        }
    };

    let release_lock_if_nothing_paid = |state: &[MerchantPayment]| {
        if !state.iter().any(|p| p.paid || p.organizer_fee_paid) {
            clear_claim_lock(&fingerprint);
        }
    };

    if chosen_rail == rail_ids::PAY_LATER {
        let items: Vec<CartItem> = if payments_state.is_empty() {
            batch_items
        } else {
            payments_state
                .iter()
                .flat_map(|p| p.items.iter().cloned())
                .collect()
        };
        let merchant_meta = build_merchant_meta(
            asset,
            &payments_state,
            Some(&claim.order_id),
            buyer_email.as_deref(),
            buyer_phone.as_deref(),
            true,
        );
        let single_shipping_opt = if payments_state.len() == 1 {
            payments_state[0]
                .shipping_option
                .as_deref()
                .and_then(shop_store::canonicalize_shipping_coord)
                .or_else(|| payments_state[0].shipping_option.clone())
        } else {
            None
        };
        match create_pay_later_order_with_meta(
            items.clone(),
            shipping_address,
            single_shipping_opt,
            buyer_note,
            merchant_meta,
        )
        .await
        {
            Ok(id) => {
                clear_claim_lock(&fingerprint);
                shop_store::remove_cart_items_for_batch(&items);
                try_set(order_id, Some(id));
                try_set(order_warning, None);
                try_set(merchant_payments, Vec::new());
                let mut step_store = form.step();
                if let Ok(mut w) = step_store.try_write() {
                    *w = CheckoutStep::Complete;
                }
            }
            Err(e) => {
                clear_claim_lock(&fingerprint);
                try_set(payment_error, Some(e));
            }
        }
        try_set(payment_processing, false);
        return;
    }

    let total_merchants = payments_state.len();
    if total_merchants == 0 {
        clear_claim_lock(&fingerprint);
        try_set(
            payment_error,
            Some(
                "No merchant instant payment address available for this asset. Choose Pay Later / Request Invoice instead."
                    .to_string(),
            ),
        );
        try_set(payment_processing, false);
        return;
    }

    for idx in start_idx..total_merchants {
        if idx >= payments_state.len() {
            break;
        }
        try_set(current_merchant_idx, idx);

        // ── Step A: Event Market Organizer Fee Settlement BEFORE merchant principal (`P1-161`) ──
        if payments_state[idx].organizer_fee_sats > 0 && !payments_state[idx].organizer_fee_paid {
            let org_sats = payments_state[idx].organizer_fee_sats;
            let merch_name = payments_state[idx].name.clone();
            let org_pubkey = payments_state[idx].organizer_pubkey.clone();
            let Some(org_addr) = payments_state[idx]
                .organizer_fee_lightning_address
                .clone()
                .filter(|s| !s.trim().is_empty())
            else {
                release_lock_if_nothing_paid(&payments_state);
                try_set(
                    payment_error,
                    Some(format!(
                        "Event Market organizer fee for {merch_name} is missing a Lightning payout address."
                    )),
                );
                try_set(payment_processing, false);
                return;
            };

            let (org_inv, org_hash) = match payments_state[idx]
                .organizer_fee_invoice
                .as_deref()
                .and_then(|inv| {
                    check_merchant_invoice(inv, org_sats)
                        .ok()
                        .map(|h| (inv.to_string(), h))
                }) {
                Some(valid) => valid,
                None => {
                    let inv = match fetch_lnurl_invoice(
                        &org_addr,
                        org_sats,
                        Some(&format!("Event Market organizer fee: {merch_name}")),
                    )
                    .await
                    {
                        Ok(inv) => inv,
                        Err(e) => {
                            release_lock_if_nothing_paid(&payments_state);
                            try_set(
                                payment_error,
                                Some(format!(
                                    "Failed to fetch Event Market organizer fee invoice ({org_addr}): {e}"
                                )),
                            );
                            try_set(payment_processing, false);
                            return;
                        }
                    };
                    match check_merchant_invoice(&inv, org_sats) {
                        Ok(hash) => (inv, hash),
                        Err(e) => {
                            release_lock_if_nothing_paid(&payments_state);
                            try_set(
                                payment_error,
                                Some(format!(
                                    "Refusing invalid Event Market organizer fee invoice: {e}"
                                )),
                            );
                            try_set(payment_processing, false);
                            return;
                        }
                    }
                }
            };

            payments_state[idx].organizer_fee_invoice = Some(org_inv.clone());
            payments_state[idx].organizer_fee_payment_hash = Some(org_hash.clone());
            try_set(merchant_payments, payments_state.clone());
            try_set(lightning_invoice, Some(org_inv.clone()));

            match try_pay_bolt11_via_rail(
                &chosen_rail,
                org_sats,
                &org_inv,
                &org_hash,
                org_pubkey.as_deref(),
            )
            .await
            {
                Bolt11PayResult::Paid { proof } => {
                    payments_state[idx].organizer_fee_paid = true;
                    payments_state[idx].organizer_fee_proof = Some(proof);
                    persist_organizer_fee_receipt_db(&payments_state[idx]).await;
                    try_set(merchant_payments, payments_state.clone());
                }
                Bolt11PayResult::Ambiguous { reason } => {
                    let msg = format!(
                        "Event Market organizer fee payment status for {merch_name} is uncertain ({reason}). Verify your wallet before retrying."
                    );
                    try_set(ambiguous_payment, Some(msg.clone()));
                    try_set(payment_error, Some(msg));
                    try_set(payment_processing, false);
                    return;
                }
                Bolt11PayResult::Failed { reason } => {
                    try_set(
                        payment_error,
                        Some(format!(
                            "Organizer fee instant payment declined ({reason}); pay the organizer fee invoice QR to continue."
                        )),
                    );
                    try_set(paying_organizer_fee, true);
                    try_set(show_invoice_qr, true);
                    try_set(payment_processing, false);
                    return;
                }
                Bolt11PayResult::ManualQrRequired => {
                    try_set(paying_organizer_fee, true);
                    try_set(show_invoice_qr, true);
                    try_set(payment_processing, false);
                    return;
                }
            }
        }

        // ── Step B: Merchant Principal Settlement ──
        let current = payments_state[idx].clone();
        if current.paid {
            continue;
        }

        // Scruple multi-rail settlement
        if asset == PaymentAsset::ScrupleGrains {
            #[cfg(feature = "scruple")]
            if chosen_rail == rail_ids::SCRUPLE_ECASH || chosen_rail == rail_ids::SCRUPLE_ONCHAIN {
                let target = PaymentTarget {
                    asset: PaymentAsset::ScrupleGrains,
                    amount_grains: Some(current.amount_grains),
                    recipient_pubkey: Some(current.pubkey.clone()),
                    recipient_scruple_federations: current.scruple_federations.clone(),
                    recipient_scruple_lock_pubkey: current.scruple_lock_pubkey.clone(),
                    recipient_scruple_l1_address: current.scruple_l1_address.clone(),
                    ..Default::default()
                };
                match coordinator::pay_via_rail(&chosen_rail, &target, None).await {
                    CoordinatorPayOutcome::Paid {
                        proof_medium,
                        proof,
                        reference,
                        ..
                    } => {
                        let fallback_ref = if proof_medium == "scruple_ecash" {
                            current.scruple_federations.first().map(|(fid, url)| {
                                if !url.is_empty() {
                                    url.clone()
                                } else {
                                    fid.clone()
                                }
                            })
                        } else {
                            current.scruple_l1_address.clone()
                        };
                        payments_state[idx].paid = true;
                        payments_state[idx].preimage = Some(proof);
                        payments_state[idx].payment_medium = Some(proof_medium);
                        payments_state[idx].payment_reference = reference.or(fallback_ref);
                        persist_merchant_receipt_db(&payments_state[idx]).await;
                        try_set(merchant_payments, payments_state.clone());
                        continue;
                    }
                    CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                        let msg = format!(
                            "Scruple payment status for {} is uncertain ({reason}). Verify your Scruple wallet before retrying.",
                            current.name
                        );
                        try_set(ambiguous_payment, Some(msg.clone()));
                        try_set(payment_error, Some(msg));
                        try_set(payment_processing, false);
                        return;
                    }
                    CoordinatorPayOutcome::Failed { reason, .. } => {
                        release_lock_if_nothing_paid(&payments_state);
                        try_set(
                            payment_error,
                            Some(format!("Scruple payment to {} failed: {reason}", current.name)),
                        );
                        try_set(payment_processing, false);
                        return;
                    }
                }
            }
            if current.scruple_l1_address.is_some() {
                try_set(show_scruple_manual_idx, Some(idx));
                try_set(payment_processing, false);
                return;
            }
            release_lock_if_nothing_paid(&payments_state);
            try_set(
                payment_error,
                Some(format!(
                    "{} has no Scruple L1 address published.",
                    current.name
                )),
            );
            try_set(payment_processing, false);
            return;
        }

        // Bitcoin Cash settlement
        if asset == PaymentAsset::BchSats {
            #[cfg(feature = "bch")]
            if chosen_rail == rail_ids::BCH_ONCHAIN {
                let target = PaymentTarget {
                    asset: PaymentAsset::BchSats,
                    amount_bch_sats: Some(current.amount_bch_sats),
                    recipient_pubkey: Some(current.pubkey.clone()),
                    recipient_bch_address: current.bch_address.clone(),
                    ..Default::default()
                };
                match coordinator::pay_via_rail(&chosen_rail, &target, None).await {
                    CoordinatorPayOutcome::Paid {
                        proof_medium,
                        proof,
                        reference,
                        ..
                    } => {
                        payments_state[idx].paid = true;
                        payments_state[idx].preimage = Some(proof);
                        payments_state[idx].payment_medium = Some(proof_medium);
                        payments_state[idx].payment_reference =
                            reference.or_else(|| current.bch_address.clone());
                        persist_merchant_receipt_db(&payments_state[idx]).await;
                        try_set(merchant_payments, payments_state.clone());
                        continue;
                    }
                    CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                        let msg = format!(
                            "Bitcoin Cash payment status for {} is uncertain ({reason}). Check Wallet → Bitcoin Cash before retrying.",
                            current.name
                        );
                        try_set(ambiguous_payment, Some(msg.clone()));
                        try_set(payment_error, Some(msg));
                        try_set(payment_processing, false);
                        return;
                    }
                    CoordinatorPayOutcome::Failed { reason, .. } => {
                        release_lock_if_nothing_paid(&payments_state);
                        try_set(
                            payment_error,
                            Some(format!("BCH payment to {} failed: {reason}", current.name)),
                        );
                        try_set(payment_processing, false);
                        return;
                    }
                }
            }
            if current.bch_address.is_some() {
                try_set(show_bch_manual_idx, Some(idx));
                try_set(payment_processing, false);
                return;
            }
            release_lock_if_nothing_paid(&payments_state);
            try_set(
                payment_error,
                Some(format!(
                    "{} has no Bitcoin Cash address published.",
                    current.name
                )),
            );
            try_set(payment_processing, false);
            return;
        }

        // Direct Cashu P2PK path (optional NUT-11 P2PK timelocked escrow or standard P2PK)
        #[cfg(feature = "cashu")]
        if chosen_rail == rail_ids::CASHU_DIRECT {
            let Some(ref p2pk) = current.cashu_p2pk else {
                release_lock_if_nothing_paid(&payments_state);
                try_set(
                    payment_error,
                    Some(format!(
                        "{} has not published a NIP-61 Cashu P2PK key.",
                        current.name
                    )),
                );
                try_set(payment_processing, false);
                return;
            };
            if let Some(lock_days) = cashu_escrow_lock_days {
                let per_merchant_oid = shop_store::derive_merchant_order_id(
                    Some(&claim.order_id),
                    &claim.order_id,
                    &current.pubkey,
                    payments_state.len(),
                    None,
                );
                match shop_store::create_timelocked_cashu_escrow_payment(
                    &per_merchant_oid,
                    &current.pubkey,
                    Some(p2pk),
                    current.cashu_mints.clone(),
                    current.amount_sats,
                    lock_days,
                )
                .await
                {
                    Ok((token, escrow_rec)) => {
                        payments_state[idx].paid = true;
                        payments_state[idx].preimage = Some(token);
                        payments_state[idx].payment_medium = Some("cashu".to_string());
                        payments_state[idx].payment_reference = Some(escrow_rec.mint_url);
                        persist_merchant_receipt_db(&payments_state[idx]).await;
                        try_set(merchant_payments, payments_state.clone());
                        continue;
                    }
                    Err(reason) => {
                        release_lock_if_nothing_paid(&payments_state);
                        try_set(
                            payment_error,
                            Some(format!(
                                "Timelocked Cashu escrow payment to {} failed: {reason}",
                                current.name
                            )),
                        );
                        try_set(payment_processing, false);
                        return;
                    }
                }
            }
            let target = PaymentTarget {
                amount_sats: current.amount_sats,
                recipient_pubkey: Some(current.pubkey.clone()),
                recipient_cashu_mints: current.cashu_mints.clone(),
                recipient_cashu_p2pk: Some(p2pk.clone()),
                ..Default::default()
            };
            match coordinator::pay_via_rail(rail_ids::CASHU_DIRECT, &target, None).await {
                CoordinatorPayOutcome::Paid {
                    proof, reference, ..
                } => {
                    payments_state[idx].paid = true;
                    payments_state[idx].preimage = Some(proof);
                    payments_state[idx].payment_medium = Some("cashu".to_string());
                    payments_state[idx].payment_reference =
                        reference.or_else(|| current.cashu_mints.first().cloned());
                    persist_merchant_receipt_db(&payments_state[idx]).await;
                    try_set(merchant_payments, payments_state.clone());
                    continue;
                }
                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                    let msg = format!(
                        "Cashu payment status for {} is uncertain ({reason}). Check your Cashu wallet before retrying.",
                        current.name
                    );
                    try_set(ambiguous_payment, Some(msg.clone()));
                    try_set(payment_error, Some(msg));
                    try_set(payment_processing, false);
                    return;
                }
                CoordinatorPayOutcome::Failed { reason, .. } => {
                    release_lock_if_nothing_paid(&payments_state);
                    try_set(
                        payment_error,
                        Some(format!("Cashu payment to {} failed: {reason}", current.name)),
                    );
                    try_set(payment_processing, false);
                    return;
                }
            }
        }

        // Lightning invoice fetch (`lud16` or `lud06`) & strict BOLT11 verification (`P1-166`)
        let ln_target = if !current.lightning_target.trim().is_empty() {
            current.lightning_target.clone()
        } else if !current.lud16.trim().is_empty() {
            current.lud16.clone()
        } else {
            current.lud06.clone().unwrap_or_default()
        };
        let (invoice, payment_hash) = match current.invoice.as_deref().and_then(|inv| {
            check_merchant_invoice(inv, current.amount_sats)
                .ok()
                .map(|h| (inv.to_string(), h))
        }) {
            Some(valid) => valid,
            None => {
                let inv = match fetch_lnurl_invoice(
                    &ln_target,
                    current.amount_sats,
                    Some(&format!("Order: {}", current.name)),
                )
                .await
                {
                    Ok(inv) => inv,
                    Err(e) => {
                        release_lock_if_nothing_paid(&payments_state);
                        try_set(
                            payment_error,
                            Some(format!("Failed to get invoice from {}: {e}", current.name)),
                        );
                        try_set(payment_processing, false);
                        return;
                    }
                };
                match check_merchant_invoice(&inv, current.amount_sats) {
                    Ok(hash) => (inv, hash),
                    Err(e) => {
                        release_lock_if_nothing_paid(&payments_state);
                        try_set(
                            payment_error,
                            Some(format!("Refusing invalid invoice from {}: {e}", current.name)),
                        );
                        try_set(payment_processing, false);
                        return;
                    }
                }
            }
        };

        payments_state[idx].invoice = Some(invoice.clone());
        payments_state[idx].payment_hash = Some(payment_hash.clone());
        payments_state[idx].payment_reference = Some(invoice.clone());
        try_set(merchant_payments, payments_state.clone());
        try_set(lightning_invoice, Some(invoice.clone()));

        match try_pay_bolt11_via_rail(
            &chosen_rail,
            current.amount_sats,
            &invoice,
            &payment_hash,
            Some(&current.pubkey),
        )
        .await
        {
            Bolt11PayResult::Paid { proof } => {
                payments_state[idx].paid = true;
                payments_state[idx].preimage = Some(proof);
                payments_state[idx].payment_medium = Some("lightning".to_string());
                payments_state[idx].payment_reference = Some(invoice);
                persist_merchant_receipt_db(&payments_state[idx]).await;
                try_set(merchant_payments, payments_state.clone());
                continue;
            }
            Bolt11PayResult::Ambiguous { reason } => {
                let msg = format!(
                    "Lightning payment status for {} is uncertain ({reason}). Check your wallet before retrying.",
                    current.name
                );
                try_set(ambiguous_payment, Some(msg.clone()));
                try_set(payment_error, Some(msg));
                try_set(payment_processing, false);
                return;
            }
            Bolt11PayResult::Failed { reason } => {
                try_set(
                    payment_error,
                    Some(format!(
                        "Instant Lightning payment declined ({reason}); showing invoice QR."
                    )),
                );
                try_set(paying_organizer_fee, false);
                try_set(show_invoice_qr, true);
                try_set(payment_processing, false);
                return;
            }
            Bolt11PayResult::ManualQrRequired => {
                try_set(paying_organizer_fee, false);
                try_set(show_invoice_qr, true);
                try_set(payment_processing, false);
                return;
            }
        }
    }

    let all_paid = !payments_state.is_empty()
        && payments_state
            .iter()
            .all(|p| p.paid && (p.organizer_fee_sats == 0 || p.organizer_fee_paid));
    if all_paid {
        submit_paid_shop_order_detached(
            asset,
            batch_items,
            payments_state,
            shipping_address,
            buyer_email,
            buyer_phone,
            fingerprint,
            Some(claim.order_id),
            merchant_payments,
            lightning_invoice,
            show_invoice_qr,
            paying_organizer_fee,
            show_scruple_manual_idx,
            show_bch_manual_idx,
            payment_processing,
            order_id,
            order_warning,
            pending_order_retry,
            form,
        )
        .await;
    } else {
        try_set(payment_processing, false);
    }
}

#[component]
pub fn PaymentStep(
    effective_asset: PaymentAsset,
    active_items: Vec<CartItem>,
    merchant_payments: Signal<Vec<MerchantPayment>>,
    all_merchants_have_route: bool,
    merchants_without_route: Vec<String>,
    pricing_error: Option<String>,
    has_physical_shipping: bool,
    order_id: Signal<Option<String>>,
    crash_receipts: Signal<Vec<PersistedShopReceipt>>,
) -> Element {
    let form = use_context::<Store<CheckoutFormState>>();
    let current_merchant_idx = use_signal(|| 0usize);
    let lightning_invoice = use_signal(|| None::<String>);
    let mut show_invoice_qr = use_signal(|| false);
    let mut paying_organizer_fee = use_signal(|| false);
    let mut show_scruple_manual_idx = use_signal(|| None::<usize>);
    let mut show_bch_manual_idx = use_signal(|| None::<usize>);
    let mut manual_txid = use_signal(String::new);
    let mut payment_processing = use_signal(|| false);
    let mut payment_error = use_signal(|| None::<String>);
    let mut ambiguous_payment = use_signal(|| None::<String>);
    let mut claim_lock_warning = use_signal(|| None::<String>);
    let order_warning = use_signal(|| None::<String>);
    let pending_order_retry = use_signal(|| false);
    #[cfg(feature = "cashu")]
    let mut use_cashu_escrow = use_signal(|| false);
    #[cfg(feature = "cashu")]
    let mut cashu_escrow_days = use_signal(|| shop_store::DEFAULT_CASHU_ESCROW_LOCK_DAYS);

    let payments_snap = merchant_payments.read().clone();
    let total_sats: u64 = payments_snap.iter().map(|p| p.amount_sats).sum();
    let total_bch: u64 = payments_snap.iter().map(|p| p.amount_bch_sats).sum();
    let total_grains: u64 = payments_snap.iter().map(|p| p.amount_grains).sum();
    let total_organizer_fee_sats: u64 = payments_snap.iter().map(|p| p.organizer_fee_sats).sum();
    let has_active_organizer_fee = total_organizer_fee_sats > 0;

    // Multi-merchant coherent rail evaluation (checking EVERY merchant, intersecting Cashu
    // mints AND Scruple federations, supporting `lud06`, blocking Pay-Later bypass on active
    // organizer fees — `P1-26`, `P1-161`, `P1-166`).
    let eval_target = match effective_asset {
        PaymentAsset::BtcSats => {
            let (shared_mints, shared_p2pk) = btc_checkout_cashu_target(&payments_snap);
            let all_ln = !payments_snap.is_empty()
                && payments_snap
                    .iter()
                    .all(|p| !p.lightning_target.trim().is_empty());
            PaymentTarget {
                asset: PaymentAsset::BtcSats,
                amount_sats: total_sats.saturating_add(total_organizer_fee_sats),
                recipient_lud16: all_ln
                    .then(|| payments_snap.first().map(|p| p.lightning_target.clone()))
                    .flatten(),
                recipient_cashu_mints: shared_mints,
                recipient_cashu_p2pk: shared_p2pk,
                allow_pay_later: !has_active_organizer_fee,
                ..Default::default()
            }
        }
        PaymentAsset::BchSats => {
            let all_bch = !payments_snap.is_empty()
                && payments_snap.iter().all(|p| p.bch_address.is_some());
            let first_addr = all_bch
                .then(|| payments_snap.first().and_then(|p| p.bch_address.clone()))
                .flatten();
            PaymentTarget {
                asset: PaymentAsset::BchSats,
                amount_bch_sats: Some(total_bch),
                recipient_bch_address: first_addr.clone(),
                recipient_payto: first_addr
                    .map(|a| {
                        vec![PayToTarget {
                            payto_type: "bitcoincash".into(),
                            address: a,
                        }]
                    })
                    .unwrap_or_default(),
                allow_pay_later: !has_active_organizer_fee,
                ..Default::default()
            }
        }
        PaymentAsset::ScrupleGrains => {
            let all_l1 = !payments_snap.is_empty()
                && payments_snap.iter().all(|p| p.scruple_l1_address.is_some());
            let (shared_feds, shared_lock) = scruple_checkout_ecash_target(&payments_snap);
            let first_l1 = all_l1
                .then(|| payments_snap.first().and_then(|p| p.scruple_l1_address.clone()))
                .flatten();
            PaymentTarget {
                asset: PaymentAsset::ScrupleGrains,
                amount_grains: Some(total_grains),
                recipient_scruple_federations: shared_feds,
                recipient_scruple_lock_pubkey: shared_lock,
                recipient_scruple_l1_address: first_l1.clone(),
                recipient_payto: first_l1
                    .map(|a| {
                        vec![PayToTarget {
                            payto_type: "scruple".into(),
                            address: a,
                        }]
                    })
                    .unwrap_or_default(),
                allow_pay_later: !has_active_organizer_fee,
                ..Default::default()
            }
        }
    };

    let rail_options = coordinator::evaluate_available_rails(&eval_target);
    let active_rail = form
        .selected_rail()
        .read()
        .clone()
        .filter(|r| rail_options.iter().any(|o| &o.rail_id == r))
        .or_else(|| coordinator::default_selected_rail(&rail_options));

    let cur_idx = *current_merchant_idx.read();
    let active_merchant = payments_snap.get(cur_idx).cloned();
    let is_processing = *payment_processing.read();

    rsx! {
        div { class: "space-y-5",
            // Encrypted crash-recovery receipts from ShopDatabase (if any exist)
            if !crash_receipts.read().is_empty() {
                div { class: "rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 space-y-2.5 text-xs",
                    div { class: "flex items-center gap-2 font-bold text-amber-700 dark:text-amber-300",
                        ShieldIcon { class: "w-4 h-4 shrink-0" }
                        span { "Saved Payment Receipts ({crash_receipts.read().len()})" }
                    }
                    p { class: "text-muted-foreground",
                        "These payment proofs are safely stored in your encrypted shop database."
                    }
                    for rec in crash_receipts.read().iter() {
                        {
                            let rec_id = rec.id.clone();
                            rsx! {
                                div {
                                    key: "cr-{rec.id}",
                                    class: "rounded-xl bg-background/80 border border-border px-3 py-2 flex items-center justify-between gap-2",
                                    div { class: "min-w-0",
                                        p { class: "font-semibold text-foreground truncate",
                                            "{rec.merchant_name} · {rec.amount_minor} ({rec.asset})"
                                        }
                                        code { class: "text-[10px] font-mono text-muted-foreground truncate block",
                                            "{nostrblue_protocol::format::truncate_mid(&rec.proof, 18, 12, \"...\")}"
                                        }
                                    }
                                    div { class: "flex items-center gap-1 shrink-0",
                                        CopyButton {
                                            value: rec.proof.clone(),
                                            icon: true,
                                            label: String::new(),
                                            copied_label: String::new(),
                                            title: "Copy proof".to_string(),
                                            class: "p-1.5 hover:bg-accent rounded transition".to_string(),
                                        }
                                        button {
                                            r#type: "button",
                                            class: "text-[11px] text-muted-foreground hover:text-destructive px-1.5 py-1 cursor-pointer",
                                            onclick: move |_| {
                                                let id = rec_id.clone();
                                                spawn(async move {
                                                    let _ = shop_store::remove_crash_receipt(&id).await;
                                                    if let Ok(all) = shop_store::load_crash_receipts().await {
                                                        crash_receipts.set(all);
                                                    }
                                                });
                                            },
                                            "Dismiss"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref err) = pricing_error {
                div { class: "rounded-2xl border border-destructive/40 bg-destructive/10 p-4 text-xs text-destructive",
                    "{err}"
                }
            }

            if !all_merchants_have_route && !merchants_without_route.is_empty() {
                div { class: "rounded-2xl border border-amber-500/35 bg-amber-500/10 p-3.5 text-xs text-amber-800 dark:text-amber-200",
                    if has_active_organizer_fee {
                        "Instant settlement unavailable for: {merchants_without_route.join(\", \")}. This Event Market requires organizer fee settlement; the seller must publish a Lightning or Cashu payout method before checkout."
                    } else {
                        "Instant settlement unavailable for: {merchants_without_route.join(\", \")}. Use Pay Later / Request Invoice to send your order."
                    }
                }
            }

            // Per-Merchant Payment Breakdown (including Event Market Organizer Fees — `P1-161`)
            div { class: "rounded-2xl border border-border/80 bg-card p-4 space-y-3",
                div { class: "flex items-center justify-between text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                    span { "Payment Breakdown ({payments_snap.len()} merchant(s))" }
                    span { class: "font-mono text-foreground tabular-nums",
                        match effective_asset {
                            PaymentAsset::BtcSats => format!(
                                "{} sats",
                                format_sats_with_separator(total_sats.saturating_add(total_organizer_fee_sats))
                            ),
                            PaymentAsset::BchSats => {
                                if total_organizer_fee_sats > 0 {
                                    format!(
                                        "{} + {} sats fee",
                                        format_bch_auto(total_bch),
                                        format_sats_with_separator(total_organizer_fee_sats)
                                    )
                                } else {
                                    format_bch_auto(total_bch)
                                }
                            }
                            PaymentAsset::ScrupleGrains => format_scruple_auto(total_grains),
                        }
                    }
                }
                for p in payments_snap.iter() {
                    div {
                        key: "mp-{p.pubkey}",
                        class: "space-y-1 py-1.5 border-t border-border/50 text-xs",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2 min-w-0",
                                if p.paid {
                                    CheckCircleIcon { class: "w-4 h-4 text-emerald-500 shrink-0" }
                                }
                                span { class: "font-medium text-foreground truncate", "{p.name}" }
                                if let Some(ship_label) = format_payment_shipping_label(p) {
                                    span { class: "text-[10px] text-muted-foreground",
                                        "{ship_label}"
                                    }
                                }
                            }
                            span { class: "font-mono font-semibold text-foreground tabular-nums shrink-0",
                                match p.asset {
                                    PaymentAsset::BtcSats => format!("{} sats", format_sats_with_separator(p.amount_sats)),
                                    PaymentAsset::BchSats => format_bch_auto(p.amount_bch_sats),
                                    PaymentAsset::ScrupleGrains => format_scruple_auto(p.amount_grains),
                                }
                            }
                        }
                        if p.organizer_fee_sats > 0 {
                            div { class: "flex items-center justify-between gap-2 pl-4 text-[11px] text-muted-foreground",
                                span { class: "inline-flex items-center gap-1.5",
                                    if p.organizer_fee_paid {
                                        CheckCircleIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0" }
                                    }
                                    "Event Market Organizer Fee"
                                }
                                span { class: "font-mono tabular-nums text-foreground",
                                    "{format_sats_with_separator(p.organizer_fee_sats)} sats"
                                }
                            }
                        }
                    }
                }
            }

            // Durable claim-lock duplicate guard banner (`P1-26`)
            if let Some(ref claim_warn) = *claim_lock_warning.read() {
                {
                    let fp_unlock = checkout_batch_fingerprint(
                        effective_asset,
                        &payments_snap,
                        form.peek().formatted_shipping_address().as_deref(),
                    );
                    rsx! {
                        div { class: "rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 space-y-2 text-xs text-amber-800 dark:text-amber-200",
                            div { class: "flex items-center gap-2 font-bold",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0" }
                                span { "Duplicate Payment Guard Active" }
                            }
                            p { "{claim_warn}" }
                            button {
                                r#type: "button",
                                disabled: is_processing,
                                class: "px-3 py-1.5 rounded-lg border border-amber-500/50 font-semibold hover:bg-amber-500/20 disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    clear_claim_lock(&fp_unlock);
                                    claim_lock_warning.set(None);
                                    payment_error.set(None);
                                },
                                "I Verified My Wallet — Unlock Claim Lock"
                            }
                        }
                    }
                }
            }

            // Ambiguous double-spend lock & error banners
            if let Some(ref amb) = *ambiguous_payment.read() {
                div { class: "rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 space-y-2 text-xs text-amber-800 dark:text-amber-200",
                    div { class: "flex items-center gap-2 font-bold",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0" }
                        span { "Payment Retry Locked — Verify Wallet First" }
                    }
                    p { "{amb}" }
                    button {
                        r#type: "button",
                        disabled: is_processing,
                        class: "px-3 py-1.5 rounded-lg border border-amber-500/50 font-semibold hover:bg-amber-500/20 disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            ambiguous_payment.set(None);
                            payment_error.set(None);
                        },
                        "I Verified My Wallet — Unlock Retry"
                    }
                }
            } else if let Some(ref err) = *payment_error.read() {
                div { class: "rounded-2xl border border-destructive/40 bg-destructive/10 p-3.5 text-xs text-destructive",
                    "{err}"
                }
            }

            if let Some(ref warn) = *order_warning.read() {
                div { class: "rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 space-y-2.5 text-xs",
                    p { class: "text-foreground font-medium", "{warn}" }
                    if *pending_order_retry.read() {
                        {
                            let retry_items = active_items.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    disabled: is_processing,
                                    class: "w-full py-2.5 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| {
                                        if *payment_processing.peek() {
                                            return;
                                        }
                                        // Set processing flag synchronously BEFORE spawning (`P1-26`).
                                        payment_processing.set(true);
                                        let items = retry_items.clone();
                                        let payments_now = merchant_payments.peek().clone();
                                        let shipping_addr = form.peek().formatted_shipping_address();
                                        let buyer_email = {
                                            let e = form.peek().email.trim().to_string();
                                            (!e.is_empty()).then_some(e)
                                        };
                                        let buyer_phone = {
                                            let p = form.peek().phone.trim().to_string();
                                            (!p.is_empty()).then_some(p)
                                        };
                                        let fp = checkout_batch_fingerprint(
                                            effective_asset,
                                            &payments_now,
                                            shipping_addr.as_deref(),
                                        );
                                        let claimed_oid = read_claim_lock(&fp)
                                            .map(|l| l.order_id)
                                            .or_else(|| Some(deterministic_order_id_for_fingerprint(&fp)));
                                        spawn_forever_catch_unwind("shop-checkout-order-retry", async move {
                                            submit_paid_shop_order_detached(
                                                effective_asset,
                                                items,
                                                payments_now,
                                                shipping_addr,
                                                buyer_email,
                                                buyer_phone,
                                                fp,
                                                claimed_oid,
                                                merchant_payments,
                                                lightning_invoice,
                                                show_invoice_qr,
                                                paying_organizer_fee,
                                                show_scruple_manual_idx,
                                                show_bch_manual_idx,
                                                payment_processing,
                                                order_id,
                                                order_warning,
                                                pending_order_retry,
                                                form,
                                            )
                                            .await;
                                        });
                                    },
                                    if is_processing { "Retrying..." } else { "Retry Sending Order" }
                                }
                            }
                        }
                    }
                }
            }

            // Shared LightningInvoicePanel fallback for EITHER Event Market organizer fee OR merchant principal
            if *show_invoice_qr.read()
                && let Some(ref inv) = *lightning_invoice.read()
                && let Some(ref merch) = active_merchant
            {
                {
                    let is_org_fee = *paying_organizer_fee.read();
                    let expected_sats = if is_org_fee {
                        merch.organizer_fee_sats
                    } else {
                        merch.amount_sats
                    };
                    let pay_hash = if is_org_fee {
                        merch.organizer_fee_payment_hash.clone().unwrap_or_default()
                    } else {
                        merch.payment_hash.clone().unwrap_or_default()
                    };
                    let inv_snap = inv.clone();
                    let next_items = active_items.clone();
                    let rail_c = active_rail
                        .clone()
                        .unwrap_or_else(|| rail_ids::EXTERNAL_QR.to_string());
                    rsx! {
                        div { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                            p { class: "text-xs font-semibold text-foreground",
                                if is_org_fee {
                                    "Pay Event Market Organizer Fee ({format_sats_with_separator(expected_sats)} sats)"
                                } else {
                                    "Pay {merch.name} ({format_sats_with_separator(expected_sats)} sats)"
                                }
                            }
                            LightningInvoicePanel {
                                invoice: inv.clone(),
                                expected_sats: Some(expected_sats),
                                on_paid: move |_| {
                                    if *payment_processing.peek() {
                                        return;
                                    }
                                    // Set synchronously BEFORE spawning (`P1-26`).
                                    payment_processing.set(true);
                                    let items_c = next_items.clone();
                                    let rail = rail_c.clone();
                                    let ph = pay_hash.clone();
                                    let inv_ref = inv_snap.clone();
                                    let mut updated = merchant_payments.peek().clone();
                                    let shipping_addr = form.peek().formatted_shipping_address();
                                    let buyer_email = {
                                        let e = form.peek().email.trim().to_string();
                                        (!e.is_empty()).then_some(e)
                                    };
                                    let buyer_phone = {
                                        let p = form.peek().phone.trim().to_string();
                                        (!p.is_empty()).then_some(p)
                                    };
                                    let buyer_note = {
                                        let n = form.peek().delivery_notes.trim().to_string();
                                        (!n.is_empty()).then_some(n)
                                    };
                                    show_invoice_qr.set(false);
                                    paying_organizer_fee.set(false);

                                    spawn_forever_catch_unwind("shop-checkout-ln-qr-resume", async move {
                                        let rec = if ph.len() == 64
                                            && ph.chars().all(|c| c.is_ascii_hexdigit())
                                        {
                                            format!("manual_settled:{ph}")
                                        } else {
                                            "manual_payment".to_string()
                                        };
                                        if cur_idx < updated.len() {
                                            if is_org_fee {
                                                updated[cur_idx].organizer_fee_paid = true;
                                                updated[cur_idx].organizer_fee_proof = Some(rec);
                                                updated[cur_idx].organizer_fee_invoice = Some(inv_ref);
                                                persist_organizer_fee_receipt_db(&updated[cur_idx]).await;
                                            } else {
                                                updated[cur_idx].paid = true;
                                                updated[cur_idx].preimage = Some(rec);
                                                updated[cur_idx].payment_medium = Some("lightning".to_string());
                                                updated[cur_idx].payment_reference = Some(inv_ref);
                                                persist_merchant_receipt_db(&updated[cur_idx]).await;
                                            }
                                            try_set(merchant_payments, updated.clone());
                                        }
                                        let resume_idx = if is_org_fee { cur_idx } else { cur_idx + 1 };
                                        #[cfg(feature = "cashu")]
                                        let escrow_lock_days = (*use_cashu_escrow.peek())
                                            .then(|| *cashu_escrow_days.peek());
                                        process_merchant_payments_detached(
                                            resume_idx,
                                            true,
                                            effective_asset,
                                            items_c,
                                            updated,
                                            shipping_addr,
                                            buyer_email,
                                            buyer_phone,
                                            buyer_note,
                                            rail,
                                            #[cfg(feature = "cashu")]
                                            escrow_lock_days,
                                            merchant_payments,
                                            current_merchant_idx,
                                            lightning_invoice,
                                            show_invoice_qr,
                                            paying_organizer_fee,
                                            show_scruple_manual_idx,
                                            show_bch_manual_idx,
                                            payment_processing,
                                            payment_error,
                                            ambiguous_payment,
                                            claim_lock_warning,
                                            order_id,
                                            order_warning,
                                            pending_order_retry,
                                            form,
                                        )
                                        .await;
                                    });
                                },
                            }
                        }
                    }
                }
            } else if let Some(bch_idx) = *show_bch_manual_idx.read()
                && let Some(merch) = payments_snap.get(bch_idx).cloned()
                && let Some(ref bch_addr) = merch.bch_address
            {
                {
                    let bip21 = format_bch_payment_uri(
                        bch_addr,
                        (merch.amount_bch_sats > 0).then_some(merch.amount_bch_sats),
                        None,
                    )
                    .unwrap_or_else(|_| bch_addr.clone());
                    let bch_addr_ref = bch_addr.clone();
                    let next_items = active_items.clone();
                    let rail_c = active_rail
                        .clone()
                        .unwrap_or_else(|| rail_ids::NIP_A3_PAYTO.to_string());
                    rsx! {
                        div { class: "rounded-2xl border border-emerald-500/40 bg-emerald-500/5 p-4 space-y-3 text-xs",
                            p { class: "font-bold text-foreground",
                                "Send {format_bch_auto(merch.amount_bch_sats)} to {merch.name}"
                            }
                            div { class: "flex justify-center",
                                div { class: "bg-white p-3 rounded-xl",
                                    QrCodeSvg {
                                        value: bip21.clone(),
                                        label: Some("Bitcoin Cash BIP-21 QR".to_string()),
                                        class: Some("w-40 h-40".to_string()),
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2",
                                code { class: "flex-1 font-mono text-[11px] break-all bg-background p-2 rounded-lg border border-border",
                                    "{bch_addr}"
                                }
                                CopyButton {
                                    value: bch_addr.clone(),
                                    icon: true,
                                    label: String::new(),
                                    copied_label: String::new(),
                                    title: "Copy BCH address".to_string(),
                                    class: "p-2 hover:bg-accent rounded transition shrink-0".to_string(),
                                }
                            }
                            {
                                #[cfg(feature = "external_payment_uris")]
                                {
                                    rsx! {
                                        a {
                                            href: "{bip21}",
                                            class: "block w-full text-center py-2 rounded-xl font-semibold border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
                                            "Open in External BCH Wallet"
                                        }
                                    }
                                }
                                #[cfg(not(feature = "external_payment_uris"))]
                                {
                                    rsx! {}
                                }
                            }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono text-xs",
                                placeholder: "Optional 64-hex BCH txid",
                                value: "{manual_txid}",
                                oninput: move |e| manual_txid.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                disabled: is_processing,
                                class: "w-full py-2.5 rounded-xl font-semibold bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-50 transition cursor-pointer",
                                onclick: move |_| {
                                    if *payment_processing.peek() {
                                        return;
                                    }
                                    payment_processing.set(true);
                                    let raw = manual_txid.read().trim().to_string();
                                    let proof = if raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
                                        raw.to_ascii_lowercase()
                                    } else {
                                        "manual_payment".to_string()
                                    };
                                    manual_txid.set(String::new());
                                    show_bch_manual_idx.set(None);
                                    let items_c = next_items.clone();
                                    let rail = rail_c.clone();
                                    let addr_ref = bch_addr_ref.clone();
                                    let mut updated = merchant_payments.peek().clone();
                                    let shipping_addr = form.peek().formatted_shipping_address();
                                    let buyer_email = {
                                        let e = form.peek().email.trim().to_string();
                                        (!e.is_empty()).then_some(e)
                                    };
                                    let buyer_phone = {
                                        let p = form.peek().phone.trim().to_string();
                                        (!p.is_empty()).then_some(p)
                                    };
                                    let buyer_note = {
                                        let n = form.peek().delivery_notes.trim().to_string();
                                        (!n.is_empty()).then_some(n)
                                    };
                                    spawn_forever_catch_unwind("shop-checkout-bch-manual-resume", async move {
                                        if bch_idx < updated.len() {
                                            updated[bch_idx].paid = true;
                                            updated[bch_idx].preimage = Some(proof);
                                            updated[bch_idx].payment_medium = Some("bch_onchain".to_string());
                                            updated[bch_idx].payment_reference = Some(addr_ref);
                                            persist_merchant_receipt_db(&updated[bch_idx]).await;
                                            try_set(merchant_payments, updated.clone());
                                        }
                                        process_merchant_payments_detached(
                                            bch_idx + 1,
                                            true,
                                            effective_asset,
                                            items_c,
                                            updated,
                                            shipping_addr,
                                            buyer_email,
                                            buyer_phone,
                                            buyer_note,
                                            rail,
                                            #[cfg(feature = "cashu")]
                                            None,
                                            merchant_payments,
                                            current_merchant_idx,
                                            lightning_invoice,
                                            show_invoice_qr,
                                            paying_organizer_fee,
                                            show_scruple_manual_idx,
                                            show_bch_manual_idx,
                                            payment_processing,
                                            payment_error,
                                            ambiguous_payment,
                                            claim_lock_warning,
                                            order_id,
                                            order_warning,
                                            pending_order_retry,
                                            form,
                                        )
                                        .await;
                                    });
                                },
                                if is_processing { "Submitting..." } else { "I've Sent Bitcoin Cash Payment" }
                            }
                        }
                    }
                }
            } else if let Some(xsl_idx) = *show_scruple_manual_idx.read()
                && let Some(merch) = payments_snap.get(xsl_idx).cloned()
                && let Some(ref l1_addr) = merch.scruple_l1_address
            {
                {
                    let l1_addr_ref = l1_addr.clone();
                    let next_items = active_items.clone();
                    let rail_c = active_rail
                        .clone()
                        .unwrap_or_else(|| rail_ids::NIP_A3_PAYTO.to_string());
                    rsx! {
                        div { class: "rounded-2xl border border-teal-500/40 bg-teal-500/5 p-4 space-y-3 text-xs",
                            p { class: "font-bold text-foreground",
                                "Send {format_scruple_auto(merch.amount_grains)} to {merch.name}"
                            }
                            div { class: "flex justify-center",
                                div { class: "bg-white p-3 rounded-xl",
                                    QrCodeSvg {
                                        value: l1_addr.clone(),
                                        label: Some("Scruple L1 address QR".to_string()),
                                        class: Some("w-40 h-40".to_string()),
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2",
                                code { class: "flex-1 font-mono text-[11px] break-all bg-background p-2 rounded-lg border border-border",
                                    "{l1_addr}"
                                }
                                CopyButton {
                                    value: l1_addr.clone(),
                                    icon: true,
                                    label: String::new(),
                                    copied_label: String::new(),
                                    title: "Copy Scruple address".to_string(),
                                    class: "p-2 hover:bg-accent rounded transition shrink-0".to_string(),
                                }
                            }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background font-mono text-xs",
                                placeholder: "Optional 64-hex Scruple txid",
                                value: "{manual_txid}",
                                oninput: move |e| manual_txid.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                disabled: is_processing,
                                class: "w-full py-2.5 rounded-xl font-semibold bg-teal-600 text-white hover:bg-teal-700 disabled:opacity-50 transition cursor-pointer",
                                onclick: move |_| {
                                    if *payment_processing.peek() {
                                        return;
                                    }
                                    payment_processing.set(true);
                                    let raw = manual_txid.read().trim().to_string();
                                    let proof = if raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
                                        raw.to_ascii_lowercase()
                                    } else {
                                        "manual_payment".to_string()
                                    };
                                    manual_txid.set(String::new());
                                    show_scruple_manual_idx.set(None);
                                    let items_c = next_items.clone();
                                    let rail = rail_c.clone();
                                    let addr_ref = l1_addr_ref.clone();
                                    let mut updated = merchant_payments.peek().clone();
                                    let shipping_addr = form.peek().formatted_shipping_address();
                                    let buyer_email = {
                                        let e = form.peek().email.trim().to_string();
                                        (!e.is_empty()).then_some(e)
                                    };
                                    let buyer_phone = {
                                        let p = form.peek().phone.trim().to_string();
                                        (!p.is_empty()).then_some(p)
                                    };
                                    let buyer_note = {
                                        let n = form.peek().delivery_notes.trim().to_string();
                                        (!n.is_empty()).then_some(n)
                                    };
                                    spawn_forever_catch_unwind("shop-checkout-scruple-manual-resume", async move {
                                        if xsl_idx < updated.len() {
                                            updated[xsl_idx].paid = true;
                                            updated[xsl_idx].preimage = Some(proof);
                                            updated[xsl_idx].payment_medium = Some("scruple_onchain".to_string());
                                            updated[xsl_idx].payment_reference = Some(addr_ref);
                                            persist_merchant_receipt_db(&updated[xsl_idx]).await;
                                            try_set(merchant_payments, updated.clone());
                                        }
                                        process_merchant_payments_detached(
                                            xsl_idx + 1,
                                            true,
                                            effective_asset,
                                            items_c,
                                            updated,
                                            shipping_addr,
                                            buyer_email,
                                            buyer_phone,
                                            buyer_note,
                                            rail,
                                            #[cfg(feature = "cashu")]
                                            None,
                                            merchant_payments,
                                            current_merchant_idx,
                                            lightning_invoice,
                                            show_invoice_qr,
                                            paying_organizer_fee,
                                            show_scruple_manual_idx,
                                            show_bch_manual_idx,
                                            payment_processing,
                                            payment_error,
                                            ambiguous_payment,
                                            claim_lock_warning,
                                            order_id,
                                            order_warning,
                                            pending_order_retry,
                                            form,
                                        )
                                        .await;
                                    });
                                },
                                if is_processing { "Submitting..." } else { "I've Sent Scruple Payment" }
                            }
                        }
                    }
                }
            } else {
                // Rail picker + primary Pay CTA
                div { class: "rounded-2xl border border-border/80 bg-card p-4 space-y-4",
                    h2 { class: "text-sm font-bold text-foreground", "Choose Payment Method" }
                    WalletRailPicker {
                        options: rail_options,
                        selected_rail: active_rail.clone(),
                        asset: Some(effective_asset),
                        on_select: move |r| form.selected_rail().set(Some(r)),
                    }
                    {
                        #[cfg(feature = "cashu")]
                        {
                            if effective_asset == PaymentAsset::BtcSats
                                && active_rail.as_deref() == Some(rail_ids::CASHU_DIRECT)
                            {
                                let escrow_on = *use_cashu_escrow.read();
                                let selected_days = *cashu_escrow_days.read();
                                rsx! {
                                    div { class: "rounded-xl border border-primary/30 bg-primary/5 p-3.5 space-y-2.5 text-xs",
                                        label { class: "flex items-start gap-2.5 cursor-pointer",
                                            input {
                                                r#type: "checkbox",
                                                class: "mt-0.5",
                                                checked: escrow_on,
                                                onchange: move |e| use_cashu_escrow.set(e.checked()),
                                            }
                                            div { class: "space-y-0.5 min-w-0",
                                                div { class: "flex items-center gap-1.5 font-semibold text-foreground",
                                                    LockIcon { class: "w-3.5 h-3.5 text-primary shrink-0" }
                                                    span { "Timelocked Cashu Escrow (NUT-11)" }
                                                }
                                                p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                                    "Locks proofs to the merchant's P2PK key with your buyer refund key after the locktime expires. Verifies mint NUT-10 + NUT-11 support before locking."
                                                }
                                            }
                                        }
                                        if escrow_on {
                                            div { class: "space-y-2 pt-2 border-t border-border/50",
                                                div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                    span { class: "text-[11px] font-semibold text-foreground",
                                                        "Refund Locktime Window"
                                                    }
                                                    div { class: "flex items-center gap-1.5 flex-wrap",
                                                        for days in [3u64, 7, 14, 30] {
                                                            button {
                                                                key: "esc-days-{days}",
                                                                r#type: "button",
                                                                class: if selected_days == days {
                                                                    "px-2.5 py-1 rounded-lg text-[11px] font-semibold bg-primary text-primary-foreground cursor-pointer transition"
                                                                } else {
                                                                    "px-2.5 py-1 rounded-lg text-[11px] font-medium border border-border bg-background text-foreground hover:bg-accent cursor-pointer transition"
                                                                },
                                                                onclick: move |_| cashu_escrow_days.set(days),
                                                                "{days}d"
                                                            }
                                                        }
                                                    }
                                                }
                                                p { class: "text-[11px] text-muted-foreground",
                                                    "Encrypted reclaim metadata is stored locally so you can reclaim expired proofs from your Orders view if unfulfilled after {selected_days} days."
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        #[cfg(not(feature = "cashu"))]
                        {
                            rsx! {}
                        }
                    }
                    {
                        let chosen = active_rail.clone();
                        let run_items = active_items.clone();
                        #[cfg(feature = "cashu")]
                        let escrow_cta_active = chosen.as_deref() == Some(rail_ids::CASHU_DIRECT)
                            && *use_cashu_escrow.read();
                        #[cfg(not(feature = "cashu"))]
                        let escrow_cta_active = false;
                        let pay_disabled = is_processing
                            || ambiguous_payment.read().is_some()
                            || claim_lock_warning.read().is_some()
                            || chosen.is_none()
                            || pricing_error.is_some();
                        rsx! {
                            div { class: "grid grid-cols-3 gap-2.5 pt-2",
                                button {
                                    r#type: "button",
                                    disabled: is_processing,
                                    class: "py-3 rounded-xl text-xs font-semibold border border-border hover:bg-accent disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        if has_physical_shipping {
                                            form.step().set(CheckoutStep::Shipping);
                                        } else {
                                            form.step().set(CheckoutStep::Review);
                                        }
                                    },
                                    "Back"
                                }
                                button {
                                    r#type: "button",
                                    disabled: pay_disabled,
                                    class: "col-span-2 py-3 rounded-xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        if *payment_processing.peek() {
                                            return;
                                        }
                                        let Some(rail) = chosen.clone() else { return; };
                                        // Lock synchronously BEFORE spawning detached payment task (`P1-26`).
                                        payment_processing.set(true);
                                        let items = run_items.clone();
                                        let payments_now = merchant_payments.peek().clone();
                                        let shipping_addr = form.peek().formatted_shipping_address();
                                        let buyer_email = {
                                            let e = form.peek().email.trim().to_string();
                                            (!e.is_empty()).then_some(e)
                                        };
                                        let buyer_phone = {
                                            let p = form.peek().phone.trim().to_string();
                                            (!p.is_empty()).then_some(p)
                                        };
                                        let buyer_note = {
                                            let n = form.peek().delivery_notes.trim().to_string();
                                            (!n.is_empty()).then_some(n)
                                        };
                                        #[cfg(feature = "cashu")]
                                        let escrow_lock_days = (*use_cashu_escrow.peek())
                                            .then(|| *cashu_escrow_days.peek());
                                        spawn_forever_catch_unwind("shop-checkout-payment", async move {
                                            process_merchant_payments_detached(
                                                0,
                                                false,
                                                effective_asset,
                                                items,
                                                payments_now,
                                                shipping_addr,
                                                buyer_email,
                                                buyer_phone,
                                                buyer_note,
                                                rail,
                                                #[cfg(feature = "cashu")]
                                                escrow_lock_days,
                                                merchant_payments,
                                                current_merchant_idx,
                                                lightning_invoice,
                                                show_invoice_qr,
                                                paying_organizer_fee,
                                                show_scruple_manual_idx,
                                                show_bch_manual_idx,
                                                payment_processing,
                                                payment_error,
                                                ambiguous_payment,
                                                claim_lock_warning,
                                                order_id,
                                                order_warning,
                                                pending_order_retry,
                                                form,
                                            )
                                            .await;
                                        });
                                    },
                                    if is_processing {
                                        "Processing Payment..."
                                    } else if chosen.as_deref() == Some(rail_ids::PAY_LATER) {
                                        "Submit Order (Pay Later)"
                                    } else if escrow_cta_active {
                                        "Lock Escrow & Place Order"
                                    } else {
                                        "Pay & Place Order"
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_merchant_payment(pk: &str) -> MerchantPayment {
        MerchantPayment {
            pubkey: pk.to_string(),
            name: "Alice".to_string(),
            asset: PaymentAsset::BtcSats,
            lud16: "alice@example.com".to_string(),
            lud06: None,
            lightning_target: "alice@example.com".to_string(),
            amount_sats: 12_500,
            amount_grains: 0,
            amount_bch_sats: 0,
            shipping_sats: 2_500,
            shipping_option: Some(format!("30406:{pk}:Express-US")),
            shipping_cost_minor: Some(2_500),
            shipping_currency: Some("SATS".to_string()),
            policy_quote: None,
            cashu_mints: Vec::new(),
            cashu_p2pk: None,
            scruple_federations: Vec::new(),
            scruple_lock_pubkey: None,
            scruple_l1_address: None,
            bch_address: None,
            items: Vec::new(),
            invoice: Some("lnbc125u1pexample".to_string()),
            payment_hash: Some("a".repeat(64)),
            paid: true,
            preimage: Some("b".repeat(64)),
            payment_medium: Some("lightning".to_string()),
            payment_reference: Some("lnbc125u1pexample".to_string()),
            organizer_pubkey: Some("c".repeat(64)),
            organizer_fee_sats: 300,
            organizer_fee_lightning_address: Some("org@example.com".to_string()),
            organizer_fee_paid: true,
            organizer_fee_proof: Some("d".repeat(64)),
            organizer_fee_invoice: Some("lnbc3u1porg".to_string()),
            organizer_fee_payment_hash: Some("e".repeat(64)),
            event_order_tags: None,
            order_submitted: false,
        }
    }

    #[test]
    fn build_merchant_meta_carries_canonical_shipping_real_refs_and_organizer_fee() {
        let pk_upper = "A".repeat(64);
        let pk_lower = "a".repeat(64);
        let payment = sample_merchant_payment(&pk_upper);

        let paid_meta = build_merchant_meta(
            PaymentAsset::BtcSats,
            std::slice::from_ref(&payment),
            Some("ord-123456"),
            Some("  buyer@example.com  "),
            Some("  +1-555-0100  "),
            false,
        );
        let entry = paid_meta
            .get(&(pk_upper.clone(), PaymentAsset::BtcSats))
            .expect("merchant meta present");
        assert_eq!(entry.settlement_asset, Some(PaymentAsset::BtcSats));
        assert_eq!(entry.total_minor, Some(12_500));
        assert_eq!(
            entry.shipping_option.as_deref(),
            Some(format!("30406:{pk_lower}:Express-US").as_str())
        );
        assert_eq!(entry.shipping_cost_minor, Some(2_500));
        assert_eq!(entry.shipping_currency.as_deref(), Some("SATS"));
        assert_eq!(entry.buyer_email.as_deref(), Some("buyer@example.com"));
        assert_eq!(entry.buyer_phone.as_deref(), Some("+1-555-0100"));
        assert_eq!(entry.payment_method_override.as_deref(), Some("lightning"));
        assert_eq!(
            entry.payment_reference_override.as_deref(),
            Some("lnbc125u1pexample")
        );
        assert_eq!(entry.organizer_fee_sats, Some(300));
        assert_eq!(entry.organizer_fee_proof.as_deref(), Some("d".repeat(64).as_str()));
        assert_eq!(entry.order_id_override.as_deref(), Some("ord-123456"));

        let pay_later_meta = build_merchant_meta(
            PaymentAsset::BtcSats,
            std::slice::from_ref(&payment),
            Some("ord-123456"),
            Some("buyer@example.com"),
            None,
            true,
        );
        let pl_entry = pay_later_meta
            .get(&(pk_upper.clone(), PaymentAsset::BtcSats))
            .expect("pay later meta");
        assert_eq!(pl_entry.settlement_asset, Some(PaymentAsset::BtcSats));
        assert_eq!(pl_entry.shipping_cost_minor, Some(2_500));
        assert_eq!(pl_entry.buyer_email.as_deref(), Some("buyer@example.com"));
        assert_eq!(pl_entry.buyer_phone, None);
        assert_eq!(pl_entry.payment_method_override, None);
        assert_eq!(pl_entry.payment_reference_override, None);
        assert_eq!(pl_entry.order_id_override.as_deref(), Some("ord-123456"));

        // Fiat-to-BCH Pay Later carries explicit `settlement_asset: Some(BchSats)` and BCH minor units (`P0-18`)
        let mut bch_payment = payment;
        bch_payment.asset = PaymentAsset::BchSats;
        bch_payment.amount_sats = 0;
        bch_payment.amount_bch_sats = 25_000_000;
        let bch_pl_meta = build_merchant_meta(
            PaymentAsset::BchSats,
            &[bch_payment],
            Some("ord-bch-1"),
            None,
            None,
            true,
        );
        let bch_entry = bch_pl_meta
            .get(&(pk_upper, PaymentAsset::BchSats))
            .expect("bch pay later meta");
        assert_eq!(bch_entry.settlement_asset, Some(PaymentAsset::BchSats));
        assert_eq!(bch_entry.total_minor, Some(25_000_000));
    }

    #[test]
    fn format_payment_shipping_label_uses_asset_and_native_currency() {
        let pk = "a".repeat(64);
        let btc = sample_merchant_payment(&pk);
        assert_eq!(
            format_payment_shipping_label(&btc).as_deref(),
            Some("(incl. 2,500 sats shipping)")
        );

        let mut bch = sample_merchant_payment(&pk);
        bch.asset = PaymentAsset::BchSats;
        bch.shipping_sats = 500_000;
        bch.shipping_cost_minor = Some(500_000);
        bch.shipping_currency = Some("BCH-SAT".into());
        let bch_lbl = format_payment_shipping_label(&bch).unwrap();
        assert!(!bch_lbl.contains(" sats "));
        assert!(bch_lbl.contains("BCH"));

        let mut scruple = sample_merchant_payment(&pk);
        scruple.asset = PaymentAsset::ScrupleGrains;
        scruple.shipping_sats = 100_000;
        scruple.shipping_cost_minor = Some(100_000);
        scruple.shipping_currency = Some("GRAINS".into());
        let xsl_lbl = format_payment_shipping_label(&scruple).unwrap();
        assert!(!xsl_lbl.contains("sats"));

        let mut fiat_bch = sample_merchant_payment(&pk);
        fiat_bch.asset = PaymentAsset::BchSats;
        fiat_bch.shipping_sats = 250_000;
        fiat_bch.shipping_cost_minor = Some(1_050);
        fiat_bch.shipping_currency = Some("USD".into());
        let fiat_lbl = format_payment_shipping_label(&fiat_bch).unwrap();
        assert!(fiat_lbl.contains("$10.50 USD"));
        assert!(fiat_lbl.contains("BCH"));
    }

    #[test]
    fn deterministic_order_id_is_stable_and_bounded() {
        let fp = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let id = deterministic_order_id_for_fingerprint(fp);
        assert_eq!(id, "ord-abcdef0123456789abcdef01");
        assert_eq!(id, deterministic_order_id_for_fingerprint(fp));
    }

    #[test]
    fn multi_merchant_build_merchant_meta_disambiguates_order_ids_and_preserves_submitted_flag() {
        let pk_a = "11".repeat(32);
        let pk_b = "22".repeat(32);
        let mut p_a = sample_merchant_payment(&pk_a);
        p_a.order_submitted = true;
        let p_b = sample_merchant_payment(&pk_b);

        let meta = build_merchant_meta(
            PaymentAsset::BtcSats,
            &[p_a, p_b],
            Some("ord-batch99"),
            None,
            None,
            false,
        );
        let oid_a = meta
            .get(&(pk_a.clone(), PaymentAsset::BtcSats))
            .unwrap()
            .order_id_override
            .as_deref()
            .unwrap();
        let oid_b = meta
            .get(&(pk_b.clone(), PaymentAsset::BtcSats))
            .unwrap()
            .order_id_override
            .as_deref()
            .unwrap();
        assert_ne!(oid_a, oid_b);
        assert!(oid_a.starts_with("ord-batch99-"));
        assert!(oid_b.starts_with("ord-batch99-"));
        assert!(meta.get(&(pk_a, PaymentAsset::BtcSats)).unwrap().already_submitted);
        assert!(!meta.get(&(pk_b, PaymentAsset::BtcSats)).unwrap().already_submitted);
    }
}
