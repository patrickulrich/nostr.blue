//! Shop Checkout - Checkout flow with payment
use crate::components::WalletRailPicker;
use crate::routes::Route;
use crate::services::lnurl;
use crate::services::payments::asset::PaymentAsset;
use crate::services::payments::coordinator::{
    self, CoordinatorPayOutcome, PaymentTarget,
};
use crate::stores::auth_store;
use crate::stores::nwc_store::{self, NwcPayOutcome};
use crate::stores::payto_targets_cache;
use crate::stores::profiles;
use crate::stores::shop_store::{
    calculate_fiat_item_total_bch_sats, calculate_item_total_bch_sats, calculate_item_total_grains,
    calculate_item_total_sats, clear_cart, create_bch_shop_order_with_proofs,
    create_pay_later_order, create_scruple_shop_order_with_proofs, create_shop_order_with_proofs,
    fetch_shipping_options, get_cart_count, item_payment_asset, remove_asset_items_from_cart,
    set_cart_item_shipping, CART_ITEMS, CART_TOTAL_BCH_SATS, CART_TOTAL_GRAINS, CART_TOTAL_SATS,
};
use crate::utils::format::{format_sats_with_separator, truncate_pubkey};
use crate::utils::nip99::{CartItem, ShippingOption};
use crate::utils::nips::nipa3::PayToTarget;
use dioxus::prelude::*;
use nostrblue_protocol::bch_tips::format_bch_auto;
use nostrblue_protocol::bch_uri::format_bch_payment_uri;
use nostrblue_protocol::scruple_tips::format_scruple_auto;
use nostrblue_protocol::wallet_keys::rail_ids;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Checkout steps
#[derive(Clone, Copy, PartialEq)]
enum CheckoutStep {
    Review,
    Shipping,
    Payment,
    Complete,
}

/// Payment method
#[derive(Clone, Copy, PartialEq)]
enum PaymentMethod {
    Lightning,
}

/// Per-merchant payment tracking for single- and multi-merchant checkout
/// (`BTC/sats`, `Scruple/grains`, or `BCH/bch-sat`).
#[derive(Clone, PartialEq)]
struct MerchantPayment {
    pubkey: String,
    name: String,
    asset: PaymentAsset,
    lud16: String,
    amount_sats: u64,
    amount_grains: u64,
    amount_bch_sats: u64,
    cashu_mints: Vec<String>,
    cashu_p2pk: Option<String>,
    scruple_federations: Vec<(String, String)>,
    scruple_lock_pubkey: Option<String>,
    scruple_l1_address: Option<String>,
    bch_address: Option<String>,
    items: Vec<CartItem>,
    invoice: Option<String>,
    payment_hash: Option<String>,
    paid: bool,
    preimage: Option<String>,
    payment_medium: Option<String>,
}

/// Compute intersected NIP-61 Cashu mints + P2PK readiness across every merchant
/// in the current BTC checkout batch.
///
/// Returns `(shared_mints, p2pk)` ONLY when **every** merchant has published an
/// explicit NIP-61 `kind:10019` P2PK pubkey and at least one common sat mint.
/// Never falls back to a merchant's Nostr pubkey (which would lock funds to an
/// unspendable key or an unaccepted mint).
fn btc_checkout_cashu_target(payments: &[MerchantPayment]) -> (Vec<String>, Option<String>) {
    if payments.is_empty() {
        return (Vec::new(), None);
    }
    if payments
        .iter()
        .any(|m| m.cashu_p2pk.is_none() || m.cashu_mints.is_empty())
    {
        return (Vec::new(), None);
    }
    let mut common: Vec<String> = payments[0].cashu_mints.clone();
    for m in payments.iter().skip(1) {
        common.retain(|url| {
            let norm = url.trim().trim_end_matches('/');
            m.cashu_mints
                .iter()
                .any(|other| other.trim().trim_end_matches('/').eq_ignore_ascii_case(norm))
        });
    }
    if common.is_empty() {
        (Vec::new(), None)
    } else {
        (common, payments[0].cashu_p2pk.clone())
    }
}

/// Account-scoped persisted Lightning receipt so paid preimages are never lost
/// if checkout is cancelled, order delivery fails, or the app restarts mid-checkout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct PersistedShopReceipt {
    merchant_pubkey: String,
    merchant_name: String,
    amount_sats: u64,
    preimage: String,
    paid_at: u64,
}

fn shop_receipts_storage_key() -> String {
    let pk = auth_store::get_pubkey().unwrap_or_else(|| "anon".to_string());
    format!("shop_payment_receipts/{pk}")
}

fn persist_merchant_receipt(payment: &MerchantPayment) {
    let Some(preimage) = payment.preimage.as_ref().filter(|p| !p.is_empty()) else {
        return;
    };
    let key = shop_receipts_storage_key();
    let mut receipts: Vec<PersistedShopReceipt> =
        crate::platform::storage::get(&key).unwrap_or_default();
    let already_saved = receipts
        .iter()
        .any(|r| r.merchant_pubkey == payment.pubkey && r.preimage == *preimage);
    if !already_saved {
        receipts.push(PersistedShopReceipt {
            merchant_pubkey: payment.pubkey.clone(),
            merchant_name: payment.name.clone(),
            amount_sats: payment.amount_sats,
            preimage: preimage.clone(),
            paid_at: crate::platform::timestamp::now_secs(),
        });
        if let Err(e) = crate::platform::storage::set(&key, &receipts) {
            log::warn!("Failed to persist shop payment receipt: {}", e);
        }
    }
}

fn clear_persisted_receipts_for(payments: &[MerchantPayment]) {
    let key = shop_receipts_storage_key();
    let Ok(mut receipts) = crate::platform::storage::get::<Vec<PersistedShopReceipt>>(&key) else {
        return;
    };
    receipts.retain(|r| {
        !payments.iter().any(|p| {
            p.pubkey == r.merchant_pubkey
                && p.preimage.as_deref() == Some(r.preimage.as_str())
        })
    });
    if receipts.is_empty() {
        let _ = crate::platform::storage::delete(&key);
    } else if let Err(e) = crate::platform::storage::set(&key, &receipts) {
        log::warn!("Failed to update persisted shop payment receipts: {}", e);
    }
}

/// One payment proof per merchant, keyed by merchant pubkey. A preimage is a
/// payment secret: a multi-merchant checkout must hand each merchant only
/// the proof of that merchant's own payment.
fn proofs_by_merchant(payments: &[MerchantPayment]) -> HashMap<String, String> {
    payments
        .iter()
        .filter_map(|p| {
            p.preimage
                .clone()
                .map(|preimage| (p.pubkey.clone(), preimage))
        })
        .collect()
}

/// One `(medium, proof)` pair per merchant for Scruple multi-merchant checkout.
fn scruple_proofs_by_merchant(payments: &[MerchantPayment]) -> HashMap<String, (String, String)> {
    payments
        .iter()
        .filter_map(|p| {
            let proof = p.preimage.clone()?;
            let medium = p.payment_medium.clone().unwrap_or_else(|| {
                if proof.starts_with("scashA") {
                    "scruple_ecash".to_string()
                } else {
                    "scruple_onchain".to_string()
                }
            });
            Some((p.pubkey.clone(), (medium, proof)))
        })
        .collect()
}

/// Group cart items deterministically by merchant for one specific `PaymentAsset`
/// and calculate exact integer subtotals (`sats`, `grains`, or `bch-sat`).
/// Fails closed if any price/shipping option cannot be converted or if a merchant's total is zero.
fn group_items_for_asset(
    items: &[CartItem],
    asset: PaymentAsset,
) -> Result<Vec<(String, Vec<CartItem>, u64)>, String> {
    let mut groups: BTreeMap<String, (Vec<CartItem>, u64)> = BTreeMap::new();
    for item in items {
        if item_payment_asset(item) != asset {
            continue;
        }
        let item_minor = match asset {
            PaymentAsset::BtcSats => calculate_item_total_sats(item)?,
            PaymentAsset::ScrupleGrains => calculate_item_total_grains(item)?,
            PaymentAsset::BchSats => calculate_item_total_bch_sats(item)?,
        };
        let entry = groups
            .entry(item.product.pubkey.clone())
            .or_insert_with(|| (Vec::new(), 0));
        entry.0.push(item.clone());
        entry.1 = entry
            .1
            .checked_add(item_minor)
            .ok_or_else(|| {
                format!(
                    "Merchant subtotal overflow for {}",
                    truncate_pubkey(&item.product.pubkey)
                )
            })?;
    }
    let mut result = Vec::with_capacity(groups.len());
    for (pk, (merchant_items, total)) in groups {
        if total == 0 {
            return Err(format!(
                "Invalid zero total for merchant {}",
                truncate_pubkey(&pk)
            ));
        }
        result.push((pk, merchant_items, total));
    }
    Ok(result)
}

/// Group fiat-priced cart items by merchant and quote them in BCH satoshis using `BCH_PRICES`.
fn group_fiat_items_for_bch(
    items: &[CartItem],
) -> Result<Vec<(String, Vec<CartItem>, u64)>, String> {
    let mut groups: BTreeMap<String, (Vec<CartItem>, u64)> = BTreeMap::new();
    for item in items {
        if item_payment_asset(item) != PaymentAsset::BtcSats {
            continue;
        }
        let item_bch = calculate_fiat_item_total_bch_sats(item)?;
        let entry = groups
            .entry(item.product.pubkey.clone())
            .or_insert_with(|| (Vec::new(), 0));
        entry.0.push(item.clone());
        entry.1 = entry
            .1
            .checked_add(item_bch)
            .ok_or_else(|| {
                format!(
                    "Merchant BCH quote overflow for {}",
                    truncate_pubkey(&item.product.pubkey)
                )
            })?;
    }
    let mut result = Vec::with_capacity(groups.len());
    for (pk, (merchant_items, total)) in groups {
        if total == 0 {
            return Err(format!(
                "Invalid zero BCH quote for merchant {}",
                truncate_pubkey(&pk)
            ));
        }
        result.push((pk, merchant_items, total));
    }
    Ok(result)
}

/// Check a merchant's invoice against the amount the buyer approved before
/// it is paid over NWC or shown as a QR code. Returns the invoice's payment
/// hash hex on success.
fn check_merchant_invoice(invoice: &str, amount_sats: u64) -> Result<String, String> {
    let parsed = crate::utils::bolt11::validate_invoice(
        invoice,
        crate::utils::bolt11::InvoiceExpectation::for_sats(amount_sats)?,
    )?;
    Ok(parsed.payment_hash().to_string())
}

#[allow(clippy::too_many_arguments)]
async fn submit_paid_shop_order(
    asset: PaymentAsset,
    cart_partition_asset: PaymentAsset,
    mut merchant_payments: Signal<Vec<MerchantPayment>>,
    mut lightning_invoice: Signal<Option<String>>,
    mut show_invoice_qr: Signal<bool>,
    mut show_scruple_manual_idx: Signal<Option<usize>>,
    mut show_bch_manual_idx: Signal<Option<usize>>,
    mut payment_processing: Signal<bool>,
    mut order_id: Signal<Option<String>>,
    mut order_warning: Signal<Option<String>>,
    mut pending_order_retry: Signal<bool>,
    mut step: Signal<CheckoutStep>,
    shipping_address: Signal<String>,
) {
    payment_processing.set(true);
    let payments = merchant_payments.peek().clone();
    // Use the immutable item snapshots captured at payment time rather than live CART_ITEMS.
    let items: Vec<CartItem> = payments
        .iter()
        .flat_map(|p| p.items.iter().cloned())
        .collect();
    let address = shipping_address.peek().clone();
    let shipping = if address.trim().is_empty() {
        None
    } else {
        Some(address)
    };
    let all_preimages: Vec<String> = payments
        .iter()
        .filter_map(|p| p.preimage.clone())
        .collect();
    let proof = all_preimages.join(",");

    let submit_result = match asset {
        PaymentAsset::ScrupleGrains => {
            let merchant_proofs = scruple_proofs_by_merchant(&payments);
            let payment_medium = if payments
                .iter()
                .all(|p| p.payment_medium.as_deref() == Some("scruple_ecash"))
            {
                "scruple_ecash"
            } else if payments
                .iter()
                .all(|p| p.payment_medium.as_deref() == Some("scruple_onchain"))
            {
                "scruple_onchain"
            } else {
                "scruple"
            };
            create_scruple_shop_order_with_proofs(
                items,
                shipping,
                None,
                payment_medium,
                &proof,
                merchant_proofs,
            )
            .await
        }
        PaymentAsset::BchSats => {
            let merchant_proofs = proofs_by_merchant(&payments);
            let merchant_amounts: HashMap<String, u64> = payments
                .iter()
                .map(|p| (p.pubkey.clone(), p.amount_bch_sats))
                .collect();
            create_bch_shop_order_with_proofs(
                items,
                shipping,
                None,
                "bch_onchain",
                &proof,
                merchant_proofs,
                merchant_amounts,
            )
            .await
        }
        PaymentAsset::BtcSats => {
            let merchant_proofs = proofs_by_merchant(&payments);
            let payment_medium = if payments
                .iter()
                .any(|p| p.preimage.as_deref().is_some_and(|s| s.starts_with("cashu")))
            {
                "cashu"
            } else {
                "lightning"
            };
            create_shop_order_with_proofs(
                items,
                shipping,
                None,
                payment_medium,
                &proof,
                merchant_proofs,
            )
            .await
        }
    };

    match submit_result {
        Ok(id) => {
            clear_persisted_receipts_for(&payments);
            order_id.set(Some(id));
            order_warning.set(None);
            pending_order_retry.set(false);
            remove_asset_items_from_cart(cart_partition_asset);
            show_invoice_qr.set(false);
            show_scruple_manual_idx.set(None);
            show_bch_manual_idx.set(None);
            lightning_invoice.set(None);
            merchant_payments.set(Vec::new());
            step.set(CheckoutStep::Complete);
        }
        Err(e) => {
            log::error!("Failed to create order after payment: {}", e);
            pending_order_retry.set(true);
            show_invoice_qr.set(false);
            show_scruple_manual_idx.set(None);
            show_bch_manual_idx.set(None);
            lightning_invoice.set(None);
            order_warning.set(Some(format!(
                "All payments succeeded, but sending the order notification failed: {}. Your cart and payment proofs are preserved below — click \"Retry Sending Order\" or copy your proofs to contact the merchant directly.",
                e
            )));
        }
    }
    payment_processing.set(false);
}

/// Iterative N-merchant payment runner (works uniformly for 1, 2, 3, ... N merchants)
/// across Bitcoin (`BtcSats`), Scruple (`ScrupleGrains`), and Bitcoin Cash (`BchSats`) partitions.
#[allow(clippy::too_many_arguments)]
async fn process_merchant_payments(
    start_idx: usize,
    asset: PaymentAsset,
    cart_partition_asset: PaymentAsset,
    chosen_rail: String,
    mut merchant_payments: Signal<Vec<MerchantPayment>>,
    mut current_merchant_idx: Signal<usize>,
    mut lightning_invoice: Signal<Option<String>>,
    mut show_invoice_qr: Signal<bool>,
    mut show_scruple_manual_idx: Signal<Option<usize>>,
    mut show_bch_manual_idx: Signal<Option<usize>>,
    mut payment_processing: Signal<bool>,
    mut payment_error: Signal<Option<String>>,
    mut ambiguous_payment: Signal<Option<String>>,
    mut order_id: Signal<Option<String>>,
    mut order_warning: Signal<Option<String>>,
    pending_order_retry: Signal<bool>,
    mut step: Signal<CheckoutStep>,
    shipping_address: Signal<String>,
) {
    payment_processing.set(true);
    payment_error.set(None);

    // Pay-Later / Request Invoice works even when a merchant has no lud16, BCH, or Scruple config!
    if chosen_rail == rail_ids::PAY_LATER {
        let items: Vec<CartItem> = CART_ITEMS
            .read()
            .iter()
            .filter(|i| item_payment_asset(i) == cart_partition_asset)
            .cloned()
            .collect();
        let addr = shipping_address.peek().trim().to_string();
        let shipping = (!addr.is_empty()).then_some(addr);
        match create_pay_later_order(items, shipping, None, None).await {
            Ok(id) => {
                order_id.set(Some(id));
                order_warning.set(None);
                remove_asset_items_from_cart(cart_partition_asset);
                step.set(CheckoutStep::Complete);
            }
            Err(e) => payment_error.set(Some(e)),
        }
        payment_processing.set(false);
        return;
    }

    let total_merchants = merchant_payments.peek().len();
    if total_merchants == 0 {
        let missing_msg = match asset {
            PaymentAsset::ScrupleGrains => {
                "No merchants with a published Scruple receiving address or federation. Choose Pay Later / Request Invoice instead."
            }
            PaymentAsset::BtcSats => {
                "No merchants with Lightning addresses. Choose Pay Later / Request Invoice instead."
            }
            PaymentAsset::BchSats => {
                "No merchants with Bitcoin Cash addresses. Choose Pay Later / Request Invoice instead."
            }
        };
        payment_error.set(Some(missing_msg.to_string()));
        payment_processing.set(false);
        return;
    }

    for idx in start_idx..total_merchants {
        let current = {
            let guard = merchant_payments.peek();
            match guard.get(idx) {
                Some(p) => p.clone(),
                None => break,
            }
        };
        if current.paid {
            continue;
        }
        current_merchant_idx.set(idx);

        // Scruple multi-rail settlement (SIP-0002 eCash, L1 On-Chain, or Manual L1 QR/Copy).
        if asset == PaymentAsset::ScrupleGrains {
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
                        ..
                    } => {
                        let mut updated = merchant_payments.peek().clone();
                        if idx < updated.len() {
                            updated[idx].paid = true;
                            updated[idx].preimage = Some(proof);
                            updated[idx].payment_medium = Some(proof_medium);
                            persist_merchant_receipt(&updated[idx]);
                            merchant_payments.set(updated);
                        }
                        continue;
                    }
                    CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                        let msg = format!(
                            "Scruple payment status for {} is uncertain ({}). Check your Scruple wallet before retrying to avoid double payment.",
                            current.name, reason
                        );
                        ambiguous_payment.set(Some(msg.clone()));
                        payment_error.set(Some(msg));
                        payment_processing.set(false);
                        return;
                    }
                    CoordinatorPayOutcome::Failed { reason, .. } => {
                        payment_error.set(Some(format!(
                            "Scruple payment to {} failed: {}",
                            current.name, reason
                        )));
                        payment_processing.set(false);
                        return;
                    }
                }
            }

            // External / NIP-A3 Scruple L1 manual QR/Copy settlement (also works on playstore)
            if current.scruple_l1_address.is_some() {
                show_scruple_manual_idx.set(Some(idx));
                payment_processing.set(false);
                return;
            }
            payment_error.set(Some(format!(
                "{} has not published a Scruple L1 address. Use Pay Later / Request Invoice instead.",
                current.name
            )));
            payment_processing.set(false);
            return;
        }

        // Bitcoin Cash settlement (Built-in /bchwallet L1 or Manual BIP-21 QR/Copy).
        if asset == PaymentAsset::BchSats {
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
                        ..
                    } => {
                        let mut updated = merchant_payments.peek().clone();
                        if idx < updated.len() {
                            updated[idx].paid = true;
                            updated[idx].preimage = Some(proof);
                            updated[idx].payment_medium = Some(proof_medium);
                            persist_merchant_receipt(&updated[idx]);
                            merchant_payments.set(updated);
                        }
                        continue;
                    }
                    CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                        let msg = format!(
                            "Bitcoin Cash payment status for {} is uncertain ({}). Check /bchwallet before retrying to avoid double payment.",
                            current.name, reason
                        );
                        ambiguous_payment.set(Some(msg.clone()));
                        payment_error.set(Some(msg));
                        payment_processing.set(false);
                        return;
                    }
                    CoordinatorPayOutcome::Failed { reason, .. } => {
                        payment_error.set(Some(format!(
                            "Bitcoin Cash payment to {} failed: {}",
                            current.name, reason
                        )));
                        payment_processing.set(false);
                        return;
                    }
                }
            }

            // External / NIP-A3 BCH dynamic BIP-21 QR/Copy settlement (works on all builds incl. playstore)
            if current.bch_address.is_some() {
                show_bch_manual_idx.set(Some(idx));
                payment_processing.set(false);
                return;
            }
            payment_error.set(Some(format!(
                "{} has not published a Bitcoin Cash address. Use Pay Later / Request Invoice instead.",
                current.name
            )));
            payment_processing.set(false);
            return;
        }

        // Direct Cashu ecash (P2PK) path — requires the merchant's verified NIP-61
        // `kind:10019` P2PK pubkey and accepted mint list (never falls back to Nostr pubkey).
        #[cfg(feature = "cashu")]
        if chosen_rail == rail_ids::CASHU_DIRECT {
            let Some(ref p2pk) = current.cashu_p2pk else {
                payment_error.set(Some(format!(
                    "{} has not published a NIP-61 Cashu P2PK receiving key; choose another payment rail.",
                    current.name
                )));
                payment_processing.set(false);
                return;
            };
            if current.cashu_mints.is_empty() {
                payment_error.set(Some(format!(
                    "{} has not published accepted Cashu mints; choose another payment rail.",
                    current.name
                )));
                payment_processing.set(false);
                return;
            }
            let target = PaymentTarget {
                amount_sats: current.amount_sats,
                recipient_pubkey: Some(current.pubkey.clone()),
                recipient_cashu_mints: current.cashu_mints.clone(),
                recipient_cashu_p2pk: Some(p2pk.clone()),
                ..Default::default()
            };
            match coordinator::pay_via_rail(rail_ids::CASHU_DIRECT, &target, None).await {
                CoordinatorPayOutcome::Paid { proof, .. } => {
                    let mut updated = merchant_payments.peek().clone();
                    if idx < updated.len() {
                        updated[idx].paid = true;
                        updated[idx].preimage = Some(proof);
                        persist_merchant_receipt(&updated[idx]);
                        merchant_payments.set(updated);
                    }
                    continue;
                }
                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                    let msg = format!(
                        "Direct Cashu payment status for {} is uncertain ({}). Check your Cashu wallet before retrying.",
                        current.name, reason
                    );
                    ambiguous_payment.set(Some(msg.clone()));
                    payment_error.set(Some(msg));
                    payment_processing.set(false);
                    return;
                }
                CoordinatorPayOutcome::Failed { reason, .. } => {
                    payment_error.set(Some(format!(
                        "Direct Cashu payment to {} failed: {}",
                        current.name, reason
                    )));
                    payment_processing.set(false);
                    return;
                }
            }
        }

        // Reuse an already-fetched invoice only if it still passes full BOLT11 validation
        // (mainnet, unexpired with safety margin, exact sat amount).
        let (invoice, payment_hash) = match current
            .invoice
            .as_deref()
            .and_then(|inv| {
                check_merchant_invoice(inv, current.amount_sats)
                    .ok()
                    .map(|h| (inv.to_string(), h))
            }) {
            Some(valid) => valid,
            None => {
                log::info!(
                    "Requesting invoice for merchant {}/{} ({}) for {} sats",
                    idx + 1,
                    total_merchants,
                    current.name,
                    current.amount_sats
                );
                let inv = match lnurl::get_invoice_from_lud16(
                    &current.lud16,
                    current.amount_sats,
                    Some(&format!("Order: {}", current.name)),
                )
                .await
                {
                    Ok(inv) => inv,
                    Err(e) => {
                        payment_error.set(Some(format!(
                            "Failed to get invoice from {}: {}",
                            current.name, e
                        )));
                        show_invoice_qr.set(false);
                        payment_processing.set(false);
                        return;
                    }
                };
                match check_merchant_invoice(&inv, current.amount_sats) {
                    Ok(hash) => (inv, hash),
                    Err(e) => {
                        payment_error.set(Some(format!(
                            "Refusing to pay invoice from {}: {}",
                            current.name, e
                        )));
                        show_invoice_qr.set(false);
                        payment_processing.set(false);
                        return;
                    }
                }
            }
        };

        {
            let mut updated = merchant_payments.peek().clone();
            if idx < updated.len() {
                updated[idx].invoice = Some(invoice.clone());
                updated[idx].payment_hash = Some(payment_hash.clone());
                merchant_payments.set(updated);
            }
        }
        lightning_invoice.set(Some(invoice.clone()));

        // Dispatch across user's chosen payment rail (Cashu Melt, WebLN, NWC, or QR/External).
        #[cfg(feature = "cashu")]
        if chosen_rail == rail_ids::CASHU_LIGHTNING {
            let target = PaymentTarget {
                amount_sats: current.amount_sats,
                bolt11: Some(invoice.clone()),
                recipient_pubkey: Some(current.pubkey.clone()),
                ..Default::default()
            };
            match coordinator::pay_via_rail(rail_ids::CASHU_LIGHTNING, &target, None).await {
                CoordinatorPayOutcome::Paid { proof, .. } => {
                    let mut updated = merchant_payments.peek().clone();
                    if idx < updated.len() {
                        updated[idx].paid = true;
                        updated[idx].preimage = Some(proof);
                        persist_merchant_receipt(&updated[idx]);
                        merchant_payments.set(updated);
                    }
                    continue;
                }
                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                    let msg = format!(
                        "Cashu melt status for {} is uncertain ({}). Check your Cashu wallet before retrying so you are not charged twice.",
                        current.name, reason
                    );
                    ambiguous_payment.set(Some(msg.clone()));
                    payment_error.set(Some(msg));
                    show_invoice_qr.set(false);
                    payment_processing.set(false);
                    return;
                }
                CoordinatorPayOutcome::Failed { reason, .. } => {
                    payment_error.set(Some(format!(
                        "Cashu melt for {} failed: {}. Showing QR fallback.",
                        current.name, reason
                    )));
                    show_invoice_qr.set(true);
                    payment_processing.set(false);
                    return;
                }
            }
        }

        if chosen_rail == rail_ids::WEBLN {
            let target = PaymentTarget {
                amount_sats: current.amount_sats,
                bolt11: Some(invoice.clone()),
                ..Default::default()
            };
            match coordinator::pay_via_rail(rail_ids::WEBLN, &target, None).await {
                CoordinatorPayOutcome::Paid { proof, .. } => {
                    let mut updated = merchant_payments.peek().clone();
                    if idx < updated.len() {
                        updated[idx].paid = true;
                        updated[idx].preimage = Some(proof);
                        persist_merchant_receipt(&updated[idx]);
                        merchant_payments.set(updated);
                    }
                    continue;
                }
                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                    let msg = format!(
                        "WebLN payment status for {} is uncertain ({}). Check your wallet before retrying so you are not charged twice.",
                        current.name, reason
                    );
                    ambiguous_payment.set(Some(msg.clone()));
                    payment_error.set(Some(msg));
                    show_invoice_qr.set(false);
                    payment_processing.set(false);
                    return;
                }
                CoordinatorPayOutcome::Failed { reason, .. } => {
                    payment_error.set(Some(format!("WebLN declined ({reason}); showing QR fallback.")));
                    show_invoice_qr.set(true);
                    payment_processing.set(false);
                    return;
                }
            }
        }

        if chosen_rail == rail_ids::NWC && nwc_store::is_connected() {
            match nwc_store::pay_invoice_verified(invoice.clone()).await {
                NwcPayOutcome::Paid { preimage, .. } => {
                    log::info!("Paid merchant {}/{} via NWC", idx + 1, total_merchants);
                    let recorded_proof = preimage
                        .filter(|p| !p.is_empty())
                        .unwrap_or_else(|| format!("nwc_settled:{payment_hash}"));
                    let mut updated = merchant_payments.peek().clone();
                    if idx < updated.len() {
                        updated[idx].paid = true;
                        updated[idx].preimage = Some(recorded_proof);
                        persist_merchant_receipt(&updated[idx]);
                        merchant_payments.set(updated);
                    }
                    continue;
                }
                NwcPayOutcome::Ambiguous(msg) => {
                    log::warn!(
                        "Ambiguous NWC payment status for merchant {}/{} ({}): {}",
                        idx + 1,
                        total_merchants,
                        current.name,
                        msg
                    );
                    let msg = format!(
                        "Payment status for {} could not be confirmed ({}). Check your Lightning wallet before retrying so you are not charged twice. Any earlier merchant receipts are preserved below.",
                        current.name, msg
                    );
                    ambiguous_payment.set(Some(msg.clone()));
                    payment_error.set(Some(msg));
                    show_invoice_qr.set(false);
                    payment_processing.set(false);
                    return;
                }
                NwcPayOutcome::Failed(msg) => {
                    log::warn!(
                        "NWC payment declined for merchant {}/{} ({}): {}; showing QR fallback",
                        idx + 1,
                        total_merchants,
                        current.name,
                        msg
                    );
                    show_invoice_qr.set(true);
                    payment_processing.set(false);
                    return;
                }
            }
        }

        // External QR / Copy / Wallet URI handoff
        show_invoice_qr.set(true);
        payment_processing.set(false);
        return;
    }

    let all_paid = {
        let guard = merchant_payments.peek();
        !guard.is_empty() && guard.iter().all(|p| p.paid)
    };
    if all_paid {
        submit_paid_shop_order(
            asset,
            cart_partition_asset,
            merchant_payments,
            lightning_invoice,
            show_invoice_qr,
            show_scruple_manual_idx,
            show_bch_manual_idx,
            payment_processing,
            order_id,
            order_warning,
            pending_order_retry,
            step,
            shipping_address,
        )
        .await;
    } else {
        payment_processing.set(false);
    }
}

/// Checkout page
#[component]
pub fn ShopCheckout() -> Element {
    let mut step = use_signal(|| CheckoutStep::Review);
    let payment_method = use_signal(|| PaymentMethod::Lightning);
    let mut active_asset = use_signal(|| PaymentAsset::BtcSats);
    let mut selected_rail = use_signal(|| None::<String>);
    let mut shipping_address = use_signal(String::new);
    let mut payment_processing = use_signal(|| false);
    let mut payment_error = use_signal(|| None::<String>);
    let mut ambiguous_payment = use_signal(|| None::<String>);
    let mut pricing_error = use_signal(|| None::<String>);
    let order_id = use_signal(|| None::<String>);
    let mut order_warning = use_signal(|| None::<String>);
    let mut pending_order_retry = use_signal(|| false);
    let mut lightning_invoice = use_signal(|| None::<String>);
    let mut show_invoice_qr = use_signal(|| false);
    let mut show_scruple_manual_idx = use_signal(|| None::<usize>);
    let mut show_bch_manual_idx = use_signal(|| None::<usize>);
    let mut pay_fiat_in_bch = use_signal(|| false);
    let mut all_merchants_have_lightning = use_signal(|| false);
    let mut merchants_without_lightning = use_signal(Vec::<String>::new);
    let mut merchant_payments = use_signal(Vec::<MerchantPayment>::new);
    let mut current_merchant_idx = use_signal(|| 0usize);
    let mut multi_merchant_mode = use_signal(|| false);
    let mut profile_fetch_stamp = use_signal(|| 0u64);

    // Ensure FX rates are hydrated on Checkout mount so fiat listings convert on every build.
    use_effect(move || {
        spawn(async move {
            crate::services::btc_price::ensure_prices_fresh().await;
        });
    });

    use crate::services::btc_price::RateTableStoreExt;
    let _prices_tick = crate::services::btc_price::BTC_PRICES
        .resolve()
        .data()
        .read()
        .len();
    let _bch_prices_tick = crate::services::btc_price::BCH_PRICES
        .resolve()
        .data()
        .read()
        .len();
    let cart_items = CART_ITEMS.read();
    let total_sats = *CART_TOTAL_SATS.read();
    let total_grains = *CART_TOTAL_GRAINS.read();
    let total_bch_sats = *CART_TOTAL_BCH_SATS.read();
    let has_btc_items = cart_items
        .iter()
        .any(|i| item_payment_asset(i) == PaymentAsset::BtcSats);
    let has_scruple_items = cart_items
        .iter()
        .any(|i| item_payment_asset(i) == PaymentAsset::ScrupleGrains);
    let has_bch_items = cart_items
        .iter()
        .any(|i| item_payment_asset(i) == PaymentAsset::BchSats);
    let asset_count = (has_btc_items as u8) + (has_scruple_items as u8) + (has_bch_items as u8);
    let cart_partition_asset = {
        let req = *active_asset.read();
        match req {
            PaymentAsset::BtcSats if has_btc_items => PaymentAsset::BtcSats,
            PaymentAsset::ScrupleGrains if has_scruple_items => PaymentAsset::ScrupleGrains,
            PaymentAsset::BchSats if has_bch_items => PaymentAsset::BchSats,
            _ if has_btc_items => PaymentAsset::BtcSats,
            _ if has_scruple_items => PaymentAsset::ScrupleGrains,
            _ if has_bch_items => PaymentAsset::BchSats,
            _ => PaymentAsset::BtcSats,
        }
    };
    let active_items: Vec<CartItem> = cart_items
        .iter()
        .filter(|i| item_payment_asset(i) == cart_partition_asset)
        .cloned()
        .collect();
    let all_active_are_fiat = cart_partition_asset == PaymentAsset::BtcSats
        && !active_items.is_empty()
        && active_items.iter().all(|i| i.product.price.is_fiat());
    let fiat_bch_quote_total: Option<u64> = if all_active_are_fiat {
        group_fiat_items_for_bch(&active_items)
            .ok()
            .map(|g| g.iter().map(|(_, _, amt)| *amt).sum())
    } else {
        None
    };
    let use_fiat_bch = all_active_are_fiat && *pay_fiat_in_bch.read() && fiat_bch_quote_total.is_some();
    let effective_asset = if use_fiat_bch {
        PaymentAsset::BchSats
    } else {
        cart_partition_asset
    };
    let item_count: usize = active_items.iter().map(|i| i.quantity as usize).sum();
    let _total_cart_count = get_cart_count();
    let _nwc_connected = nwc_store::is_connected();

    // Reactively recompute merchant subtotals whenever CART_ITEMS, active_asset, or pay_fiat_in_bch changes
    // (including when shipping options are selected in ShippingStep), while
    // never wiping merchant_payments once any merchant has already been paid.
    use_effect(move || {
        let items: Vec<CartItem> = CART_ITEMS.read().clone();
        let requested_asset = *active_asset.read();
        let fiat_bch_pref = *pay_fiat_in_bch.read();
        let _bch_rate_tick = crate::services::btc_price::BCH_PRICES
            .resolve()
            .data()
            .read()
            .len();
        if merchant_payments.peek().iter().any(|p| p.paid) {
            return;
        }
        if items.is_empty() {
            pricing_error.set(None);
            all_merchants_have_lightning.set(false);
            merchants_without_lightning.set(Vec::new());
            merchant_payments.set(Vec::new());
            multi_merchant_mode.set(false);
            return;
        }
        let has_btc = items
            .iter()
            .any(|i| item_payment_asset(i) == PaymentAsset::BtcSats);
        let has_xsl = items
            .iter()
            .any(|i| item_payment_asset(i) == PaymentAsset::ScrupleGrains);
        let has_bch = items
            .iter()
            .any(|i| item_payment_asset(i) == PaymentAsset::BchSats);
        let partition_asset = match requested_asset {
            PaymentAsset::BtcSats if has_btc => PaymentAsset::BtcSats,
            PaymentAsset::ScrupleGrains if has_xsl => PaymentAsset::ScrupleGrains,
            PaymentAsset::BchSats if has_bch => PaymentAsset::BchSats,
            _ if has_btc => PaymentAsset::BtcSats,
            _ if has_xsl => PaymentAsset::ScrupleGrains,
            _ if has_bch => PaymentAsset::BchSats,
            _ => PaymentAsset::BtcSats,
        };
        let is_fiat_bch_mode = partition_asset == PaymentAsset::BtcSats
            && fiat_bch_pref
            && items
                .iter()
                .filter(|i| item_payment_asset(i) == PaymentAsset::BtcSats)
                .all(|i| i.product.price.is_fiat());
        let eff_asset = if is_fiat_bch_mode {
            PaymentAsset::BchSats
        } else {
            partition_asset
        };
        let grouped = match if is_fiat_bch_mode {
            group_fiat_items_for_bch(&items)
        } else {
            group_items_for_asset(&items, eff_asset)
        } {
            Ok(g) => {
                pricing_error.set(None);
                g
            }
            Err(err) => {
                pricing_error.set(Some(err));
                all_merchants_have_lightning.set(false);
                merchant_payments.set(Vec::new());
                multi_merchant_mode.set(false);
                return;
            }
        };
        let is_multi = grouped.len() > 1;
        let next_stamp = profile_fetch_stamp.peek().wrapping_add(1);
        profile_fetch_stamp.set(next_stamp);
        spawn(async move {
            let mut all_have_direct_route = true;
            let mut missing_route: Vec<String> = Vec::new();
            let mut payments: Vec<MerchantPayment> = Vec::new();
            for (pk, merchant_items, amount) in grouped {
                let profile_result = profiles::fetch_profile(pk.clone()).await;
                let name = profile_result
                    .as_ref()
                    .ok()
                    .and_then(|p| p.name.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| truncate_pubkey(&pk));
                match eff_asset {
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

                        let lud16_opt = profile_result
                            .as_ref()
                            .ok()
                            .and_then(|p| p.lud16.clone())
                            .filter(|s| !s.trim().is_empty());
                        let has_cashu = !cashu_mints.is_empty() && cashu_p2pk.is_some();
                        if lud16_opt.is_none() {
                            all_have_direct_route = false;
                            missing_route.push(name.clone());
                        }
                        if lud16_opt.is_some() || has_cashu {
                            payments.push(MerchantPayment {
                                pubkey: pk.clone(),
                                name,
                                asset: PaymentAsset::BtcSats,
                                lud16: lud16_opt.unwrap_or_default(),
                                amount_sats: amount,
                                amount_grains: 0,
                                amount_bch_sats: 0,
                                cashu_mints,
                                cashu_p2pk,
                                scruple_federations: Vec::new(),
                                scruple_lock_pubkey: None,
                                scruple_l1_address: None,
                                bch_address: None,
                                items: merchant_items,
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
                        let (scruple_feds, scruple_lock_pk, tip_l1) =
                            match crate::stores::scruple::fetch_tip_config(&pk, false).await {
                                Ok(Some(cfg)) => {
                                    let feds: Vec<(String, String)> = cfg
                                        .mints
                                        .iter()
                                        .map(|f| (f.fed_id.clone(), f.gateway_url.clone()))
                                        .collect();
                                    let pk_opt = (!cfg.active_sqisign_pk.is_empty())
                                        .then_some(cfg.active_sqisign_pk);
                                    (feds, pk_opt, None::<String>)
                                }
                                _ => (Vec::new(), None, None),
                            };
                        #[cfg(not(feature = "scruple"))]
                        let (scruple_feds, scruple_lock_pk, tip_l1): (
                            Vec<(String, String)>,
                            Option<String>,
                            Option<String>,
                        ) = (Vec::new(), None, None);

                        let l1_addr = tip_l1.or(payto_l1);
                        let has_scruple_route =
                            !scruple_feds.is_empty() || scruple_lock_pk.is_some() || l1_addr.is_some();
                        if has_scruple_route {
                            payments.push(MerchantPayment {
                                pubkey: pk.clone(),
                                name,
                                asset: PaymentAsset::ScrupleGrains,
                                lud16: String::new(),
                                amount_sats: 0,
                                amount_grains: amount,
                                amount_bch_sats: 0,
                                cashu_mints: Vec::new(),
                                cashu_p2pk: None,
                                scruple_federations: scruple_feds,
                                scruple_lock_pubkey: scruple_lock_pk,
                                scruple_l1_address: l1_addr,
                                bch_address: None,
                                items: merchant_items,
                                invoice: None,
                                payment_hash: None,
                                paid: false,
                                preimage: None,
                                payment_medium: None,
                            });
                        } else {
                            all_have_direct_route = false;
                            missing_route.push(name);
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
                        let profile_bch = profile_result
                            .as_ref()
                            .ok()
                            .and_then(|p| p.bch_address.as_deref())
                            .and_then(|raw| {
                                nostrblue_protocol::bch_tips::normalize_cashaddr(raw).ok()
                            });
                        let bch_addr = payto_bch.or(store_bch).or(profile_bch);
                        if bch_addr.is_some() {
                            payments.push(MerchantPayment {
                                pubkey: pk.clone(),
                                name,
                                asset: PaymentAsset::BchSats,
                                lud16: String::new(),
                                amount_sats: 0,
                                amount_grains: 0,
                                amount_bch_sats: amount,
                                cashu_mints: Vec::new(),
                                cashu_p2pk: None,
                                scruple_federations: Vec::new(),
                                scruple_lock_pubkey: None,
                                scruple_l1_address: None,
                                bch_address: bch_addr,
                                items: merchant_items,
                                invoice: None,
                                payment_hash: None,
                                paid: false,
                                preimage: None,
                                payment_medium: None,
                            });
                        } else {
                            all_have_direct_route = false;
                            missing_route.push(name);
                        }
                    }
                }
            }
            if *profile_fetch_stamp.peek() != next_stamp {
                return;
            }
            if merchant_payments.peek().iter().any(|p| p.paid) {
                return;
            }
            all_merchants_have_lightning.set(all_have_direct_route && !payments.is_empty());
            merchants_without_lightning.set(missing_route);
            merchant_payments.set(payments);
            multi_merchant_mode.set(is_multi);
        });
    });

    let has_physical_items = active_items
        .iter()
        .any(|item| item.product.requires_shipping() && item.fulfillment_mode.as_deref() != Some("pickup"));
    let has_disallowed_digital = !cfg!(feature = "direct_digital_payments")
        && active_items.iter().any(|item| item.product.format.is_digital());
    let total_formatted = format_sats_with_separator(total_sats);
    let total_grains_formatted = format_scruple_auto(total_grains);
    let active_bch_total = if use_fiat_bch {
        fiat_bch_quote_total.unwrap_or(0)
    } else {
        total_bch_sats
    };
    let total_bch_formatted = format_bch_auto(active_bch_total);

    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-10 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "flex items-center gap-4 p-4",
                    button {
                        class: "p-2 hover:bg-accent rounded-full transition",
                        onclick: move |_| {
                            let current = *step.read();
                            match current {
                                CheckoutStep::Review => {
                                    let nav = navigator();
                                    nav.go_back();
                                }
                                CheckoutStep::Shipping => step.set(CheckoutStep::Review),
                                CheckoutStep::Payment => {
                                    if has_physical_items {
                                        step.set(CheckoutStep::Shipping);
                                    } else {
                                        step.set(CheckoutStep::Review);
                                    }
                                }
                                CheckoutStep::Complete => {}
                            }
                        },
                        if *step.read() != CheckoutStep::Complete {
                            crate::components::icons::ArrowLeftIcon { class: "w-5 h-5" }
                        }
                    }
                    h1 { class: "text-xl font-bold flex-1", "Checkout" }
                }
                if *step.read() != CheckoutStep::Complete {
                    div { class: "flex justify-center gap-2 pb-4",
                        StepIndicator {
                            label: "Review",
                            active: *step.read() == CheckoutStep::Review,
                            completed: matches!(*step.read(), CheckoutStep::Shipping | CheckoutStep::Payment),
                        }
                        if has_physical_items {
                            StepIndicator {
                                label: "Shipping",
                                active: *step.read() == CheckoutStep::Shipping,
                                completed: *step.read() == CheckoutStep::Payment,
                            }
                        }
                        StepIndicator {
                            label: "Payment",
                            active: *step.read() == CheckoutStep::Payment,
                            completed: false,
                        }
                    }
                }
            }
            div { class: "max-w-2xl mx-auto p-4",
                if cart_items.is_empty() && *step.read() != CheckoutStep::Complete {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "🛒" }
                        h2 { class: "text-xl font-semibold mb-2", "Your cart is empty" }
                        Link {
                            to: Route::ShopHome {},
                            class: "text-blue-500 hover:underline",
                            "Browse products"
                        }
                    }
                } else {
                    match *step.read() {
                        CheckoutStep::Review => rsx! {
                            div { class: "space-y-6",
                                h2 { class: "text-lg font-semibold", "Review Your Order" }
                                if asset_count > 1 {
                                    div { class: "rounded-xl border border-teal-500/30 bg-teal-500/10 p-4 space-y-3",
                                        p { class: "text-xs font-medium text-foreground",
                                            "Your cart contains items in multiple currencies. Assets are never silently converted — choose which currency batch to check out first:"
                                        }
                                        div { class: "flex flex-wrap gap-2",
                                            if has_btc_items {
                                                button {
                                                    r#type: "button",
                                                    class: if cart_partition_asset == PaymentAsset::BtcSats { "flex-1 py-2 px-3 rounded-lg text-xs font-semibold bg-amber-500 text-white cursor-pointer" } else { "flex-1 py-2 px-3 rounded-lg text-xs font-semibold border border-border bg-card text-foreground hover:bg-accent cursor-pointer" },
                                                    onclick: move |_| {
                                                        active_asset.set(PaymentAsset::BtcSats);
                                                        pay_fiat_in_bch.set(false);
                                                        selected_rail.set(None);
                                                    },
                                                    "⚡ Bitcoin ({total_formatted} sats)"
                                                }
                                            }
                                            if has_scruple_items {
                                                button {
                                                    r#type: "button",
                                                    class: if cart_partition_asset == PaymentAsset::ScrupleGrains { "flex-1 py-2 px-3 rounded-lg text-xs font-semibold bg-teal-600 text-white cursor-pointer" } else { "flex-1 py-2 px-3 rounded-lg text-xs font-semibold border border-border bg-card text-foreground hover:bg-accent cursor-pointer" },
                                                    onclick: move |_| {
                                                        active_asset.set(PaymentAsset::ScrupleGrains);
                                                        pay_fiat_in_bch.set(false);
                                                        selected_rail.set(None);
                                                    },
                                                    "℈ Scruple ({total_grains_formatted})"
                                                }
                                            }
                                            if has_bch_items {
                                                button {
                                                    r#type: "button",
                                                    class: if cart_partition_asset == PaymentAsset::BchSats { "flex-1 py-2 px-3 rounded-lg text-xs font-semibold bg-emerald-600 text-white cursor-pointer" } else { "flex-1 py-2 px-3 rounded-lg text-xs font-semibold border border-border bg-card text-foreground hover:bg-accent cursor-pointer" },
                                                    onclick: move |_| {
                                                        active_asset.set(PaymentAsset::BchSats);
                                                        pay_fiat_in_bch.set(false);
                                                        selected_rail.set(None);
                                                    },
                                                    "Bitcoin Cash ({format_bch_auto(total_bch_sats)})"
                                                }
                                            }
                                        }
                                    }
                                }
                                if all_active_are_fiat && fiat_bch_quote_total.is_some() {
                                    label { class: "flex items-center justify-between gap-3 rounded-xl border border-emerald-500/30 bg-emerald-500/5 px-4 py-3 text-xs cursor-pointer",
                                        div { class: "space-y-0.5",
                                            span { class: "font-semibold text-foreground block",
                                                "Pay this fiat-priced order in Bitcoin Cash (BCH)"
                                            }
                                            span { class: "text-muted-foreground",
                                                "Locks a live BCH quote ({format_bch_auto(fiat_bch_quote_total.unwrap_or(0))}) if the merchant accepts BCH."
                                            }
                                        }
                                        input {
                                            r#type: "checkbox",
                                            class: "rounded border-border",
                                            checked: *pay_fiat_in_bch.read(),
                                            onchange: move |evt| {
                                                pay_fiat_in_bch.set(evt.checked());
                                                selected_rail.set(None);
                                            },
                                        }
                                    }
                                }
                                div { class: "bg-card border border-border rounded-lg divide-y divide-border",
                                    for item in active_items.iter() {
                                        div { class: "p-4 flex gap-4",
                                            div { class: "w-16 h-16 bg-muted rounded shrink-0 overflow-hidden",
                                                if let Some(img) = item.product.images.first() {
                                                    img {
                                                        src: "{img.url}",
                                                        class: "w-full h-full object-cover",
                                                    }
                                                } else {
                                                    div { class: "w-full h-full flex items-center justify-center text-2xl",
                                                        "📦"
                                                    }
                                                }
                                            }
                                            div { class: "flex-1 min-w-0",
                                                p { class: "font-medium truncate", "{item.product.title}" }
                                                p { class: "text-sm text-muted-foreground", "Qty: {item.quantity}" }
                                            }
                                            div { class: "text-right",
                                                {
                                                    match effective_asset {
                                                        PaymentAsset::ScrupleGrains => match calculate_item_total_grains(item) {
                                                            Ok(item_grains) => rsx! {
                                                                p { class: "font-medium text-teal-500", "℈ {format_scruple_auto(item_grains)}" }
                                                            },
                                                            Err(_) => rsx! {
                                                                p { class: "text-sm text-destructive", "{item.product.price.display()}" }
                                                            },
                                                        },
                                                        PaymentAsset::BchSats => {
                                                            let bch_res = if use_fiat_bch {
                                                                calculate_fiat_item_total_bch_sats(item)
                                                            } else {
                                                                calculate_item_total_bch_sats(item)
                                                            };
                                                            match bch_res {
                                                                Ok(item_bch) => rsx! {
                                                                    p { class: "font-medium text-emerald-600 dark:text-emerald-400", "{format_bch_auto(item_bch)}" }
                                                                },
                                                                Err(_) => rsx! {
                                                                    p { class: "text-sm text-destructive", "{item.product.price.display()}" }
                                                                },
                                                            }
                                                        }
                                                        PaymentAsset::BtcSats => match calculate_item_total_sats(item) {
                                                            Ok(item_sats) => rsx! {
                                                                p { class: "font-medium text-amber-500", "⚡{format_sats_with_separator(item_sats)}" }
                                                            },
                                                            Err(_) => rsx! {
                                                                p { class: "text-sm text-destructive",
                                                                    "{item.product.price.display()} (rate unavailable)"
                                                                }
                                                            },
                                                        },
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "bg-card border border-border rounded-lg p-4",
                                    div { class: "flex justify-between text-lg font-semibold",
                                        span { "Total ({item_count} items)" }
                                        if effective_asset == PaymentAsset::ScrupleGrains {
                                            span { class: "text-teal-500", "℈ {total_grains_formatted}" }
                                        } else if effective_asset == PaymentAsset::BchSats {
                                            span { class: "text-emerald-600 dark:text-emerald-400", "{total_bch_formatted}" }
                                        } else {
                                            span { class: "text-amber-500", "⚡{total_formatted} sats" }
                                        }
                                    }
                                }
                                button {
                                    class: "w-full py-4 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition",
                                    onclick: move |_| {
                                        if has_physical_items {
                                            step.set(CheckoutStep::Shipping);
                                        } else {
                                            step.set(CheckoutStep::Payment);
                                        }
                                    },
                                    if has_physical_items {
                                        "Continue to Shipping"
                                    } else {
                                        "Continue to Payment"
                                    }
                                }
                            }
                        },
                        CheckoutStep::Shipping => rsx! {
                            ShippingStep {
                                cart_items: active_items.clone(),
                                shipping_address,
                                on_address_change: move |addr: String| shipping_address.set(addr),
                                on_continue: move |_| step.set(CheckoutStep::Payment),
                            }
                        },
                        CheckoutStep::Payment => rsx! {
                            div { class: "space-y-6",
                                if has_disallowed_digital {
                                    div { class: "rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 space-y-2 text-xs text-amber-800 dark:text-amber-300",
                                        p { class: "font-semibold", "Digital items require direct seller coordination on this build" }
                                        p { "Please remove digital items from your cart and use \"Message Seller\" on their listing page, or keep physical items in your cart to check out." }
                                    }
                                }
                                {
                                    let route_available = *all_merchants_have_lightning.read() && pricing_error.read().is_none();
                                    let merchants_missing = merchants_without_lightning.read().clone();
                                    let payments_snap = merchant_payments.read().clone();
                                    let first_merchant = payments_snap.first();
                                    let target = match effective_asset {
                                        PaymentAsset::ScrupleGrains => {
                                            let checkout_grains: u64 = payments_snap
                                                .iter()
                                                .map(|p| p.amount_grains)
                                                .sum::<u64>()
                                                .max(total_grains);
                                            let scruple_payto = first_merchant
                                                .and_then(|m| m.scruple_l1_address.clone())
                                                .map(|addr| {
                                                    vec![PayToTarget {
                                                        payto_type: "scruple".to_string(),
                                                        address: addr,
                                                    }]
                                                })
                                                .unwrap_or_default();
                                            PaymentTarget {
                                                asset: PaymentAsset::ScrupleGrains,
                                                amount_grains: Some(checkout_grains),
                                                recipient_pubkey: first_merchant.map(|m| m.pubkey.clone()),
                                                recipient_scruple_federations: first_merchant
                                                    .map(|m| m.scruple_federations.clone())
                                                    .unwrap_or_default(),
                                                recipient_scruple_lock_pubkey: first_merchant
                                                    .and_then(|m| m.scruple_lock_pubkey.clone()),
                                                recipient_scruple_l1_address: first_merchant
                                                    .and_then(|m| m.scruple_l1_address.clone()),
                                                recipient_payto: scruple_payto,
                                                allow_pay_later: true,
                                                ..Default::default()
                                            }
                                        }
                                        PaymentAsset::BchSats => {
                                            let checkout_bch: u64 = payments_snap
                                                .iter()
                                                .map(|p| p.amount_bch_sats)
                                                .sum::<u64>()
                                                .max(active_bch_total);
                                            let bch_payto = first_merchant
                                                .and_then(|m| m.bch_address.clone())
                                                .map(|addr| {
                                                    vec![PayToTarget {
                                                        payto_type: "bitcoincash".to_string(),
                                                        address: addr,
                                                    }]
                                                })
                                                .unwrap_or_default();
                                            PaymentTarget {
                                                asset: PaymentAsset::BchSats,
                                                amount_bch_sats: Some(checkout_bch),
                                                recipient_pubkey: first_merchant.map(|m| m.pubkey.clone()),
                                                recipient_bch_address: first_merchant
                                                    .and_then(|m| m.bch_address.clone()),
                                                recipient_payto: bch_payto,
                                                allow_pay_later: true,
                                                ..Default::default()
                                            }
                                        }
                                        PaymentAsset::BtcSats => {
                                            let checkout_total: u64 = payments_snap
                                                .iter()
                                                .map(|p| p.amount_sats)
                                                .sum::<u64>()
                                                .max(total_sats);
                                            let (shared_cashu_mints, cashu_p2pk) =
                                                btc_checkout_cashu_target(&payments_snap);
                                            PaymentTarget {
                                                asset: PaymentAsset::BtcSats,
                                                amount_sats: checkout_total,
                                                recipient_pubkey: first_merchant.map(|m| m.pubkey.clone()),
                                                recipient_lud16: route_available
                                                    .then(|| first_merchant.map(|m| m.lud16.clone()))
                                                    .flatten()
                                                    .filter(|s| !s.is_empty()),
                                                recipient_cashu_mints: shared_cashu_mints,
                                                recipient_cashu_p2pk: cashu_p2pk,
                                                allow_pay_later: true,
                                                ..Default::default()
                                            }
                                        }
                                    };
                                    let rail_options = coordinator::evaluate_available_rails(&target);
                                    let active_rail = selected_rail
                                        .read()
                                        .clone()
                                        .filter(|id| rail_options.iter().any(|o| &o.rail_id == id))
                                        .or_else(|| coordinator::default_selected_rail(&rail_options));
                                    rsx! {
                                        div { class: "space-y-3",
                                            WalletRailPicker {
                                                options: rail_options.clone(),
                                                selected_rail: active_rail.clone(),
                                                asset: Some(effective_asset),
                                                on_select: move |rid| selected_rail.set(Some(rid)),
                                            }
                                            if !route_available && !merchants_missing.is_empty() {
                                                p { class: "text-xs text-amber-600 dark:text-amber-400",
                                                    if effective_asset == PaymentAsset::ScrupleGrains {
                                                        "No published Scruple address or federation for: {merchants_missing.join(\", \")}. You can still place a Pay Later / Request Invoice order."
                                                    } else if effective_asset == PaymentAsset::BchSats {
                                                        "No published Bitcoin Cash address for: {merchants_missing.join(\", \")}. You can still place a Pay Later / Request Invoice order."
                                                    } else {
                                                        "Missing Lightning address for: {merchants_missing.join(\", \")}. You can still place a Pay Later / Request Invoice order."
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "bg-muted/50 rounded-lg p-4",
                                    div { class: "flex justify-between mb-2",
                                        span { class: "text-muted-foreground", "Subtotal" }
                                        if effective_asset == PaymentAsset::ScrupleGrains {
                                            span { class: "text-teal-500", "℈ {total_grains_formatted}" }
                                        } else if effective_asset == PaymentAsset::BchSats {
                                            span { class: "text-emerald-600 dark:text-emerald-400", "{total_bch_formatted}" }
                                        } else {
                                            span { "⚡{total_formatted} sats" }
                                        }
                                    }
                                    div { class: "flex justify-between font-semibold text-lg pt-2 border-t border-border",
                                        span { "Total" }
                                        if effective_asset == PaymentAsset::ScrupleGrains {
                                            span { class: "text-teal-500", "℈ {total_grains_formatted}" }
                                        } else if effective_asset == PaymentAsset::BchSats {
                                            span { class: "text-emerald-600 dark:text-emerald-400", "{total_bch_formatted}" }
                                        } else {
                                            span { class: "text-amber-500", "⚡{total_formatted} sats" }
                                        }
                                    }
                                }
                                {
                                    let is_multi = *multi_merchant_mode.read();
                                    let method = *payment_method.read();
                                    let payments = merchant_payments.read().clone();
                                    if is_multi && method == PaymentMethod::Lightning && !payments.is_empty() {
                                        rsx! {
                                            div { class: "bg-amber-500/10 border border-amber-500/30 rounded-lg p-4",
                                                div { class: "flex items-center gap-2 mb-3",
                                                    span { class: if effective_asset == PaymentAsset::ScrupleGrains { "text-teal-500" } else { "text-amber-500" },
                                                        if effective_asset == PaymentAsset::ScrupleGrains { "℈" } else { "⚡" }
                                                    }
                                                    p { class: "font-medium text-sm", "Multiple Merchants" }
                                                }
                                                p { class: "text-xs text-muted-foreground mb-3",
                                                    "You'll pay each merchant separately:"
                                                }
                                                div { class: "space-y-2",
                                                    for payment in payments.iter() {
                                                        div {
                                                            key: "{payment.pubkey}",
                                                            class: "flex justify-between text-sm",
                                                            span { class: "text-muted-foreground",
                                                                if payment.paid {
                                                                    "✓ {payment.name}"
                                                                } else {
                                                                    "{payment.name}"
                                                                }
                                                            }
                                                            if payment.asset == PaymentAsset::ScrupleGrains {
                                                                span { class: "text-teal-500", "℈ {format_scruple_auto(payment.amount_grains)}" }
                                                            } else if payment.asset == PaymentAsset::BchSats {
                                                                span { class: "text-emerald-600 dark:text-emerald-400", "{format_bch_auto(payment.amount_bch_sats)}" }
                                                            } else {
                                                                span { class: "text-amber-500", "⚡{format_sats_with_separator(payment.amount_sats)}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                                if let Some(err) = pricing_error.read().as_ref() {
                                    div { class: "bg-destructive/10 border border-destructive/50 text-destructive rounded-lg p-4 text-sm",
                                        "{err}"
                                    }
                                }
                                if let Some(ambig) = ambiguous_payment.read().as_ref() {
                                    div { class: "bg-amber-500/10 border border-amber-500/50 text-amber-700 dark:text-amber-300 rounded-lg p-4 text-sm space-y-2",
                                        p { class: "font-semibold", "Payment Retry Locked — Verify Wallet First" }
                                        p { "{ambig}" }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 rounded-lg text-xs font-semibold border border-amber-500/50 hover:bg-amber-500/20 transition cursor-pointer",
                                            onclick: move |_| {
                                                ambiguous_payment.set(None);
                                                payment_error.set(None);
                                            },
                                            "I've Checked My Wallet — Unlock Retry"
                                        }
                                    }
                                } else if let Some(err) = payment_error.read().as_ref() {
                                    div { class: "bg-destructive/10 border border-destructive/50 text-destructive rounded-lg p-4 text-sm",
                                        "{err}"
                                    }
                                }
                                if let Some(warn) = order_warning.read().as_ref() {
                                    div { class: "bg-amber-500/10 border border-amber-500/50 text-amber-600 dark:text-amber-400 rounded-lg p-4 text-sm",
                                        "{warn}"
                                    }
                                }
                                if let Some(manual_idx) = *show_scruple_manual_idx.read() {
                                    {
                                        let payments = merchant_payments.read().clone();
                                        if let Some(m) = payments.get(manual_idx)
                                            && let Some(ref l1_addr) = m.scruple_l1_address
                                        {
                                            rsx! {
                                                ScrupleManualPaymentDisplay {
                                                    merchant_name: m.name.clone(),
                                                    address: l1_addr.clone(),
                                                    amount_grains: m.amount_grains,
                                                    on_paid: move |proof: String| {
                                                        let mut updated = merchant_payments.peek().clone();
                                                        if manual_idx < updated.len() {
                                                            updated[manual_idx].paid = true;
                                                            updated[manual_idx].preimage = Some(proof);
                                                            updated[manual_idx].payment_medium = Some("scruple_onchain".to_string());
                                                            persist_merchant_receipt(&updated[manual_idx]);
                                                            merchant_payments.set(updated);
                                                        }
                                                        show_scruple_manual_idx.set(None);
                                                        let rail_for_next = selected_rail
                                                            .peek()
                                                            .clone()
                                                            .unwrap_or_else(|| rail_ids::NIP_A3_PAYTO.to_string());
                                                        spawn(process_merchant_payments(
                                                            manual_idx + 1,
                                                            effective_asset,
                                                            cart_partition_asset,
                                                            rail_for_next,
                                                            merchant_payments,
                                                            current_merchant_idx,
                                                            lightning_invoice,
                                                            show_invoice_qr,
                                                            show_scruple_manual_idx,
                                                            show_bch_manual_idx,
                                                            payment_processing,
                                                            payment_error,
                                                            ambiguous_payment,
                                                            order_id,
                                                            order_warning,
                                                            pending_order_retry,
                                                            step,
                                                            shipping_address,
                                                        ));
                                                    },
                                                    on_cancel: move |_| {
                                                        show_scruple_manual_idx.set(None);
                                                        payment_processing.set(false);
                                                    },
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                }
                                if let Some(bch_manual_idx) = *show_bch_manual_idx.read() {
                                    {
                                        let payments = merchant_payments.read().clone();
                                        if let Some(m) = payments.get(bch_manual_idx)
                                            && let Some(ref bch_addr) = m.bch_address
                                        {
                                            rsx! {
                                                BchManualPaymentDisplay {
                                                    merchant_name: m.name.clone(),
                                                    address: bch_addr.clone(),
                                                    amount_bch_sats: m.amount_bch_sats,
                                                    on_paid: move |proof: String| {
                                                        let mut updated = merchant_payments.peek().clone();
                                                        if bch_manual_idx < updated.len() {
                                                            updated[bch_manual_idx].paid = true;
                                                            updated[bch_manual_idx].preimage = Some(proof);
                                                            updated[bch_manual_idx].payment_medium = Some("bch_onchain".to_string());
                                                            persist_merchant_receipt(&updated[bch_manual_idx]);
                                                            merchant_payments.set(updated);
                                                        }
                                                        show_bch_manual_idx.set(None);
                                                        let rail_for_next = selected_rail
                                                            .peek()
                                                            .clone()
                                                            .unwrap_or_else(|| rail_ids::NIP_A3_PAYTO.to_string());
                                                        spawn(process_merchant_payments(
                                                            bch_manual_idx + 1,
                                                            effective_asset,
                                                            cart_partition_asset,
                                                            rail_for_next,
                                                            merchant_payments,
                                                            current_merchant_idx,
                                                            lightning_invoice,
                                                            show_invoice_qr,
                                                            show_scruple_manual_idx,
                                                            show_bch_manual_idx,
                                                            payment_processing,
                                                            payment_error,
                                                            ambiguous_payment,
                                                            order_id,
                                                            order_warning,
                                                            pending_order_retry,
                                                            step,
                                                            shipping_address,
                                                        ));
                                                    },
                                                    on_cancel: move |_| {
                                                        show_bch_manual_idx.set(None);
                                                        payment_processing.set(false);
                                                    },
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                }
                                if *show_invoice_qr.read() {
                                    {
                                        let is_multi = *multi_merchant_mode.read();
                                        let payments = merchant_payments.read().clone();
                                        let current_idx = *current_merchant_idx.read();
                                        if is_multi && !payments.is_empty() {
                                            rsx! {
                                                MultiMerchantPaymentDisplay {
                                                    payments: payments.clone(),
                                                    current_idx,
                                                    on_payment_confirmed: move |preimage: String| {
                                                        let idx = *current_merchant_idx.read();
                                                        let mut updated = merchant_payments.read().clone();
                                                        if idx < updated.len() {
                                                            updated[idx].paid = true;
                                                            updated[idx].preimage = Some(preimage);
                                                            persist_merchant_receipt(&updated[idx]);
                                                            merchant_payments.set(updated.clone());
                                                        }
                                                        show_invoice_qr.set(false);
                                                        lightning_invoice.set(None);
                                                        let rail_for_next = selected_rail
                                                            .peek()
                                                            .clone()
                                                            .unwrap_or_else(|| rail_ids::NWC.to_string());
                                                        spawn(process_merchant_payments(
                                                            idx + 1,
                                                            effective_asset,
                                                            cart_partition_asset,
                                                            rail_for_next,
                                                            merchant_payments,
                                                            current_merchant_idx,
                                                            lightning_invoice,
                                                            show_invoice_qr,
                                                            show_scruple_manual_idx,
                                                            show_bch_manual_idx,
                                                            payment_processing,
                                                            payment_error,
                                                            ambiguous_payment,
                                                            order_id,
                                                            order_warning,
                                                            pending_order_retry,
                                                            step,
                                                            shipping_address,
                                                        ));
                                                    },
                                                    on_cancel: move |_| {
                                                        show_invoice_qr.set(false);
                                                        lightning_invoice.set(None);
                                                        payment_processing.set(false);
                                                        // Never wipe paid merchant proofs on cancel!
                                                        if !merchant_payments.peek().iter().any(|p| p.paid) {
                                                            current_merchant_idx.set(0);
                                                        }
                                                    },
                                                }
                                            }
                                        } else if let Some(invoice) = lightning_invoice.read().as_ref() {
                                            let amount_for_qr = payments
                                                .first()
                                                .map(|p| p.amount_sats)
                                                .unwrap_or(total_sats);
                                            rsx! {
                                                LightningInvoiceDisplay {
                                                    invoice: invoice.clone(),
                                                    amount_sats: amount_for_qr,
                                                    on_paid: move |preimage: String| {
                                                        let mut updated = merchant_payments.read().clone();
                                                        if let Some(first) = updated.first_mut() {
                                                            first.paid = true;
                                                            first.preimage = Some(preimage);
                                                            persist_merchant_receipt(first);
                                                            merchant_payments.set(updated);
                                                        }
                                                        show_invoice_qr.set(false);
                                                        lightning_invoice.set(None);
                                                        spawn(submit_paid_shop_order(
                                                            effective_asset,
                                                            cart_partition_asset,
                                                            merchant_payments,
                                                            lightning_invoice,
                                                            show_invoice_qr,
                                                            show_scruple_manual_idx,
                                                            show_bch_manual_idx,
                                                            payment_processing,
                                                            order_id,
                                                            order_warning,
                                                            pending_order_retry,
                                                            step,
                                                            shipping_address,
                                                        ));
                                                    },
                                                    on_cancel: move |_| {
                                                        show_invoice_qr.set(false);
                                                        lightning_invoice.set(None);
                                                        payment_processing.set(false);
                                                    },
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                }
                                if !*show_invoice_qr.read()
                                    && show_scruple_manual_idx.read().is_none()
                                    && show_bch_manual_idx.read().is_none()
                                {
                                    {
                                        let payments = merchant_payments.read().clone();
                                        let any_paid = payments.iter().any(|p| p.paid);
                                        let all_paid = !payments.is_empty() && payments.iter().all(|p| p.paid);
                                        let processing = *payment_processing.read()
                                            || ambiguous_payment.read().is_some();
                                        let retry_mode = *pending_order_retry.read() || all_paid;
                                        if any_paid {
                                            let next_unpaid_idx = payments.iter().position(|p| !p.paid).unwrap_or(0);
                                            rsx! {
                                                PaidReceiptsCard {
                                                    payments: payments.clone(),
                                                    all_paid: retry_mode,
                                                    processing,
                                                    on_retry_order: move |_| {
                                                        payment_error.set(None);
                                                        spawn(submit_paid_shop_order(
                                                            effective_asset,
                                                            cart_partition_asset,
                                                            merchant_payments,
                                                            lightning_invoice,
                                                            show_invoice_qr,
                                                            show_scruple_manual_idx,
                                                            show_bch_manual_idx,
                                                            payment_processing,
                                                            order_id,
                                                            order_warning,
                                                            pending_order_retry,
                                                            step,
                                                            shipping_address,
                                                        ));
                                                    },
                                                    on_resume_payments: move |_| {
                                                        payment_error.set(None);
                                                        let rail_for_resume = selected_rail
                                                            .peek()
                                                            .clone()
                                                            .unwrap_or_else(|| rail_ids::NWC.to_string());
                                                        spawn(process_merchant_payments(
                                                            next_unpaid_idx,
                                                            effective_asset,
                                                            cart_partition_asset,
                                                            rail_for_resume,
                                                            merchant_payments,
                                                            current_merchant_idx,
                                                            lightning_invoice,
                                                            show_invoice_qr,
                                                            show_scruple_manual_idx,
                                                            show_bch_manual_idx,
                                                            payment_processing,
                                                            payment_error,
                                                            ambiguous_payment,
                                                            order_id,
                                                            order_warning,
                                                            pending_order_retry,
                                                            step,
                                                            shipping_address,
                                                        ));
                                                    },
                                                    on_dismiss: move |_| {
                                                        let current_payments = merchant_payments.peek().clone();
                                                        clear_persisted_receipts_for(&current_payments);
                                                        clear_cart();
                                                        merchant_payments.set(Vec::new());
                                                        pending_order_retry.set(false);
                                                        order_warning.set(None);
                                                        payment_error.set(None);
                                                        current_merchant_idx.set(0);
                                                    },
                                                }
                                            }
                                        } else {
                                            let _method = *payment_method.read();
                                            let route_ready = *all_merchants_have_lightning.read()
                                                && pricing_error.read().is_none()
                                                && !payments.is_empty();
                                            let first_m = payments.first();
                                            let (display_total, target_eval) = match effective_asset {
                                                PaymentAsset::ScrupleGrains => {
                                                    let g: u64 = payments
                                                        .iter()
                                                        .map(|p| p.amount_grains)
                                                        .sum::<u64>()
                                                        .max(total_grains);
                                                    let payto = first_m
                                                        .and_then(|m| m.scruple_l1_address.clone())
                                                        .map(|addr| {
                                                            vec![PayToTarget {
                                                                payto_type: "scruple".to_string(),
                                                                address: addr,
                                                            }]
                                                        })
                                                        .unwrap_or_default();
                                                    (
                                                        format!("℈ {}", format_scruple_auto(g)),
                                                        PaymentTarget {
                                                            asset: PaymentAsset::ScrupleGrains,
                                                            amount_grains: Some(g),
                                                            recipient_pubkey: first_m.map(|m| m.pubkey.clone()),
                                                            recipient_scruple_federations: first_m
                                                                .map(|m| m.scruple_federations.clone())
                                                                .unwrap_or_default(),
                                                            recipient_scruple_lock_pubkey: first_m
                                                                .and_then(|m| m.scruple_lock_pubkey.clone()),
                                                            recipient_scruple_l1_address: first_m
                                                                .and_then(|m| m.scruple_l1_address.clone()),
                                                            recipient_payto: payto,
                                                            allow_pay_later: true,
                                                            ..Default::default()
                                                        },
                                                    )
                                                }
                                                PaymentAsset::BchSats => {
                                                    let b: u64 = payments
                                                        .iter()
                                                        .map(|p| p.amount_bch_sats)
                                                        .sum::<u64>()
                                                        .max(active_bch_total);
                                                    let payto = first_m
                                                        .and_then(|m| m.bch_address.clone())
                                                        .map(|addr| {
                                                            vec![PayToTarget {
                                                                payto_type: "bitcoincash".to_string(),
                                                                address: addr,
                                                            }]
                                                        })
                                                        .unwrap_or_default();
                                                    (
                                                        format_bch_auto(b),
                                                        PaymentTarget {
                                                            asset: PaymentAsset::BchSats,
                                                            amount_bch_sats: Some(b),
                                                            recipient_pubkey: first_m.map(|m| m.pubkey.clone()),
                                                            recipient_bch_address: first_m
                                                                .and_then(|m| m.bch_address.clone()),
                                                            recipient_payto: payto,
                                                            allow_pay_later: true,
                                                            ..Default::default()
                                                        },
                                                    )
                                                }
                                                PaymentAsset::BtcSats => {
                                                    let checkout_total: u64 =
                                                        payments.iter().map(|p| p.amount_sats).sum();
                                                    let label = if checkout_total > 0 {
                                                        format!(
                                                            "{} sats",
                                                            format_sats_with_separator(checkout_total)
                                                        )
                                                    } else {
                                                        format!("{total_formatted} sats")
                                                    };
                                                    let (shared_cashu_mints, cashu_p2pk) =
                                                        btc_checkout_cashu_target(&payments);
                                                    (
                                                        label,
                                                        PaymentTarget {
                                                            asset: PaymentAsset::BtcSats,
                                                            amount_sats: checkout_total.max(total_sats),
                                                            recipient_lud16: route_ready
                                                                .then(|| first_m.map(|m| m.lud16.clone()))
                                                                .flatten()
                                                                .filter(|s| !s.is_empty()),
                                                            recipient_pubkey: first_m.map(|m| m.pubkey.clone()),
                                                            recipient_cashu_mints: shared_cashu_mints,
                                                            recipient_cashu_p2pk: cashu_p2pk,
                                                            allow_pay_later: true,
                                                            ..Default::default()
                                                        },
                                                    )
                                                }
                                            };
                                            let opts_eval = coordinator::evaluate_available_rails(&target_eval);
                                            let effective_rail = selected_rail
                                                .read()
                                                .clone()
                                                .filter(|id| opts_eval.iter().any(|o| &o.rail_id == id))
                                                .or_else(|| coordinator::default_selected_rail(&opts_eval))
                                                .unwrap_or_else(|| rail_ids::PAY_LATER.to_string());
                                            let is_pay_later = effective_rail == rail_ids::PAY_LATER;
                                            let cashu_direct_ready =
                                                !btc_checkout_cashu_target(&payments).0.is_empty();
                                            let can_pay = !has_disallowed_digital
                                                && ambiguous_payment.read().is_none()
                                                && (is_pay_later
                                                    || route_ready
                                                    || (effective_rail == rail_ids::CASHU_DIRECT
                                                        && cashu_direct_ready));
                                            let rail_label = nostrblue_protocol::wallet_keys::find_rail_spec(&effective_rail)
                                                .map(|s| s.short_label)
                                                .unwrap_or("Pay Later");
                                            let rail_for_click = effective_rail.clone();
                                            rsx! {
                                                button {
                                                    class: "w-full py-4 bg-primary hover:bg-primary/90 text-primary-foreground rounded-xl font-semibold transition disabled:opacity-50 cursor-pointer",
                                                    disabled: !can_pay || processing,
                                                    onclick: move |_| {
                                                        payment_error.set(None);
                                                        order_warning.set(None);
                                                        spawn(process_merchant_payments(
                                                            0,
                                                            effective_asset,
                                                            cart_partition_asset,
                                                            rail_for_click.clone(),
                                                            merchant_payments,
                                                            current_merchant_idx,
                                                            lightning_invoice,
                                                            show_invoice_qr,
                                                            show_scruple_manual_idx,
                                                            show_bch_manual_idx,
                                                            payment_processing,
                                                            payment_error,
                                                            ambiguous_payment,
                                                            order_id,
                                                            order_warning,
                                                            pending_order_retry,
                                                            step,
                                                            shipping_address,
                                                        ));
                                                    },
                                                    if processing {
                                                        "Processing..."
                                                    } else if is_pay_later {
                                                        "Place Pay-Later Order ({display_total})"
                                                    } else {
                                                        "Pay {display_total} via {rail_label}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        CheckoutStep::Complete => rsx! {
                            div { class: "text-center py-12",
                                div { class: "text-6xl mb-4",
                                    if order_warning.read().is_some() {
                                        "⚠️"
                                    } else {
                                        "✅"
                                    }
                                }
                                h2 { class: "text-2xl font-bold mb-2",
                                    if order_warning.read().is_some() {
                                        "Payment Sent"
                                    } else {
                                        "Order Placed!"
                                    }
                                }
                                p { class: "text-muted-foreground mb-6", "Your payment has been sent to the merchant." }
                                if let Some(warning) = order_warning.read().as_ref() {
                                    div { class: "bg-amber-500/10 border border-amber-500/50 text-amber-600 dark:text-amber-400 rounded-lg p-4 mb-6 text-left text-sm",
                                        "{warning}"
                                    }
                                }
                                if let Some(id) = order_id.read().as_ref() {
                                    p { class: "text-sm text-muted-foreground mb-6", "Order ID: {id}" }
                                }
                                div { class: "space-y-3",
                                    Link {
                                        to: Route::ShopOrders {},
                                        class: "block w-full py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition",
                                        "View My Orders"
                                    }
                                    Link {
                                        to: Route::ShopHome {},
                                        class: "block w-full py-3 border border-border hover:bg-accent rounded-lg font-medium transition",
                                        "Continue Shopping"
                                    }
                                }
                            }
                        },
                    }
                }
            }
        }
    }
}

/// Preserved receipts card shown whenever at least one merchant has been paid
/// and checkout is paused, cancelled, or retrying order delivery.
#[component]
fn PaidReceiptsCard(
    payments: Vec<MerchantPayment>,
    all_paid: bool,
    processing: bool,
    on_retry_order: EventHandler<()>,
    on_resume_payments: EventHandler<()>,
    on_dismiss: EventHandler<()>,
) -> Element {
    let mut copied_pubkey = use_signal(|| None::<String>);
    let paid_payments: Vec<MerchantPayment> = payments.into_iter().filter(|p| p.paid).collect();
    rsx! {
        div { class: "bg-card border border-amber-500/40 rounded-lg p-4 space-y-4",
            div {
                h3 { class: "font-semibold text-base", "Saved Payment Receipts" }
                p { class: "text-xs text-muted-foreground mt-1",
                    "These Lightning payments are already settled. Keep or copy your payment proofs below."
                }
            }
            div { class: "space-y-2",
                for payment in paid_payments.iter() {
                    {
                        let pk_for_copy = payment.pubkey.clone();
                        let proof = payment.preimage.clone().unwrap_or_default();
                        let proof_for_copy = proof.clone();
                        let is_copied = copied_pubkey.read().as_deref() == Some(payment.pubkey.as_str());
                        rsx! {
                            div {
                                key: "{payment.pubkey}-receipt",
                                class: "p-3 bg-muted/50 rounded-lg space-y-1",
                                div { class: "flex items-center justify-between text-sm",
                                    span { class: "font-medium",
                                        "{payment.name} ({truncate_pubkey(&payment.pubkey)})"
                                    }
                                    if payment.asset == PaymentAsset::ScrupleGrains {
                                        span { class: "text-teal-500 font-medium",
                                            "℈ {format_scruple_auto(payment.amount_grains)}"
                                        }
                                    } else if payment.asset == PaymentAsset::BchSats {
                                        span { class: "text-emerald-600 dark:text-emerald-400 font-medium",
                                            "{format_bch_auto(payment.amount_bch_sats)}"
                                        }
                                    } else {
                                        span { class: "text-amber-500 font-medium",
                                            "⚡{format_sats_with_separator(payment.amount_sats)} sats"
                                        }
                                    }
                                }
                                if !proof.is_empty() {
                                    div { class: "flex items-center gap-2",
                                        code { class: "text-xs font-mono break-all flex-1 text-muted-foreground",
                                            "{proof}"
                                        }
                                        button {
                                            class: "px-2 py-1 text-xs border border-border rounded hover:bg-accent shrink-0",
                                            onclick: move |_| {
                                                let p = proof_for_copy.clone();
                                                let pk = pk_for_copy.clone();
                                                spawn(async move {
                                                    if crate::platform::clipboard::copy_to_clipboard(&p).await.is_ok() {
                                                        copied_pubkey.set(Some(pk));
                                                        crate::platform::timer::sleep_ms(2000).await;
                                                        copied_pubkey.set(None);
                                                    }
                                                });
                                            },
                                            if is_copied { "Copied" } else { "Copy Proof" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "space-y-2",
                if all_paid {
                    button {
                        class: "w-full py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition disabled:opacity-50",
                        disabled: processing,
                        onclick: move |_| on_retry_order.call(()),
                        if processing {
                            "Sending Order..."
                        } else {
                            "Retry Sending Order"
                        }
                    }
                } else {
                    button {
                        class: "w-full py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition disabled:opacity-50",
                        disabled: processing,
                        onclick: move |_| on_resume_payments.call(()),
                        if processing {
                            "Processing..."
                        } else {
                            "Resume Remaining Payments"
                        }
                    }
                }
                button {
                    class: "w-full py-2 text-xs text-muted-foreground hover:text-destructive transition",
                    disabled: processing,
                    onclick: move |_| on_dismiss.call(()),
                    "I've saved my proofs — Dismiss & Clear Cart"
                }
            }
        }
    }
}

/// Step indicator component
#[component]
fn StepIndicator(label: &'static str, active: bool, completed: bool) -> Element {
    let class = if completed {
        "flex items-center gap-1 text-sm text-blue-500"
    } else if active {
        "flex items-center gap-1 text-sm font-medium"
    } else {
        "flex items-center gap-1 text-sm text-muted-foreground"
    };
    rsx! {
        div { class: "{class}",
            if completed {
                span { class: "w-5 h-5 rounded-full bg-blue-500 text-white flex items-center justify-center text-xs",
                    "✓"
                }
            } else if active {
                span { class: "w-5 h-5 rounded-full bg-blue-500 text-white flex items-center justify-center text-xs",
                    "●"
                }
            } else {
                span { class: "w-5 h-5 rounded-full border border-muted-foreground flex items-center justify-center text-xs",
                    "○"
                }
            }
            span { "{label}" }
        }
    }
}

/// External / QR Scruple L1 manual settlement display (also powers `playstore` checkout).
#[component]
fn ScrupleManualPaymentDisplay(
    merchant_name: String,
    address: String,
    amount_grains: u64,
    on_paid: EventHandler<String>,
    on_cancel: EventHandler<()>,
) -> Element {
    let mut copied = use_signal(|| false);
    let mut txid_input = use_signal(String::new);
    let mut txid_error = use_signal(|| None::<String>);
    let qr_value = format!("scruple:{address}");
    let amount_label = format_scruple_auto(amount_grains);
    rsx! {
        div { class: "bg-card border border-teal-500/40 rounded-lg p-6 space-y-4",
            div { class: "text-center",
                h3 { class: "text-lg font-semibold mb-1", "Pay {merchant_name} with Scruple (L1)" }
                p { class: "text-muted-foreground text-sm",
                    "Send from any external Scruple wallet, then paste your txid or confirm below."
                }
            }
            div { class: "flex justify-center py-3",
                div { class: "bg-white p-4 rounded-lg",
                    crate::components::QrCodeSvg {
                        value: qr_value.clone(),
                        label: Some("Scruple L1 payment address QR code".to_string()),
                        class: Some("w-48 h-48".to_string()),
                    }
                }
            }
            div { class: "text-center",
                p { class: "text-2xl font-bold text-teal-500", "℈ {amount_label}" }
            }
            div { class: "bg-muted/50 rounded-lg p-3",
                p { class: "text-xs font-mono break-all text-muted-foreground", "{address}" }
            }
            div { class: "flex gap-2",
                {
                    let addr_for_copy = address.clone();
                    rsx! {
                        button {
                            r#type: "button",
                            class: "flex-1 py-2.5 border border-border hover:bg-accent rounded-lg text-sm font-medium transition cursor-pointer",
                            onclick: move |_| {
                                let a = addr_for_copy.clone();
                                spawn(async move {
                                    if crate::platform::clipboard::copy_to_clipboard(&a).await.is_ok() {
                                        copied.set(true);
                                        crate::platform::timer::sleep_ms(2000).await;
                                        copied.set(false);
                                    }
                                });
                            },
                            if *copied.read() { "✓ Copied Address" } else { "Copy Address" }
                        }
                    }
                }
                {
                    #[cfg(feature = "external_payment_uris")]
                    {
                        rsx! {
                            a {
                                href: "{qr_value}",
                                class: "px-4 py-2.5 border border-teal-500/40 bg-teal-500/10 text-teal-600 dark:text-teal-300 hover:bg-teal-500/20 rounded-lg text-sm font-medium transition",
                                "Open Wallet"
                            }
                        }
                    }
                    #[cfg(not(feature = "external_payment_uris"))]
                    {
                        rsx! {}
                    }
                }
            }
            div { class: "space-y-1.5",
                label { class: "block text-xs font-medium text-muted-foreground",
                    "Transaction ID (optional 64-hex txid for instant Electrum verification)"
                }
                input {
                    r#type: "text",
                    class: "w-full px-3 py-2 bg-background border border-border rounded-lg text-xs font-mono",
                    placeholder: "64-character hex txid (or leave blank for manual confirmation)",
                    value: "{txid_input}",
                    oninput: move |e| {
                        txid_input.set(e.value());
                        txid_error.set(None);
                    },
                }
                if let Some(ref err) = *txid_error.read() {
                    p { class: "text-xs text-destructive", "{err}" }
                }
            }
            button {
                r#type: "button",
                class: "w-full py-3 bg-teal-600 hover:bg-teal-700 text-white rounded-lg font-medium transition cursor-pointer",
                onclick: move |_| {
                    let raw = txid_input.read().trim().to_string();
                    if !raw.is_empty() && (raw.len() != 64 || !raw.chars().all(|c| c.is_ascii_hexdigit())) {
                        txid_error.set(Some("Txid must be exactly 64 hexadecimal characters.".to_string()));
                        return;
                    }
                    let proof = if raw.is_empty() {
                        "manual_payment".to_string()
                    } else {
                        raw.to_ascii_lowercase()
                    };
                    on_paid.call(proof);
                },
                "I've Paid - Continue"
            }
            button {
                r#type: "button",
                class: "w-full py-2 text-muted-foreground hover:text-foreground text-sm transition cursor-pointer",
                onclick: move |_| on_cancel.call(()),
                "Cancel"
            }
        }
    }
}

/// External / dynamic BIP-21 QR Bitcoin Cash manual settlement display (also powers `playstore` checkout).
#[component]
fn BchManualPaymentDisplay(
    merchant_name: String,
    address: String,
    amount_bch_sats: u64,
    on_paid: EventHandler<String>,
    on_cancel: EventHandler<()>,
) -> Element {
    let mut copied = use_signal(|| false);
    let mut txid_input = use_signal(String::new);
    let mut txid_error = use_signal(|| None::<String>);
    let qr_value = format_bch_payment_uri(
        &address,
        (amount_bch_sats > 0).then_some(amount_bch_sats),
        None,
    )
    .unwrap_or_else(|_| address.clone());
    let amount_label = format_bch_auto(amount_bch_sats);
    rsx! {
        div { class: "bg-card border border-emerald-500/40 rounded-lg p-6 space-y-4",
            div { class: "text-center",
                h3 { class: "text-lg font-semibold mb-1", "Pay {merchant_name} with Bitcoin Cash (BCH)" }
                p { class: "text-muted-foreground text-sm",
                    "Scan the BIP-21 QR code from any external BCH wallet, then paste your txid or confirm below."
                }
            }
            div { class: "flex justify-center py-3",
                div { class: "bg-white p-4 rounded-lg",
                    crate::components::QrCodeSvg {
                        value: qr_value.clone(),
                        label: Some("Bitcoin Cash BIP-21 payment QR code".to_string()),
                        class: Some("w-48 h-48".to_string()),
                    }
                }
            }
            div { class: "text-center",
                p { class: "text-2xl font-bold text-emerald-600 dark:text-emerald-400", "{amount_label}" }
            }
            div { class: "bg-muted/50 rounded-lg p-3",
                p { class: "text-xs font-mono break-all text-muted-foreground", "{address}" }
            }
            div { class: "flex gap-2",
                {
                    let addr_for_copy = address.clone();
                    rsx! {
                        button {
                            r#type: "button",
                            class: "flex-1 py-2.5 border border-border hover:bg-accent rounded-lg text-sm font-medium transition cursor-pointer",
                            onclick: move |_| {
                                let a = addr_for_copy.clone();
                                spawn(async move {
                                    if crate::platform::clipboard::copy_to_clipboard(&a).await.is_ok() {
                                        copied.set(true);
                                        crate::platform::timer::sleep_ms(2000).await;
                                        copied.set(false);
                                    }
                                });
                            },
                            if *copied.read() { "✓ Copied Address" } else { "Copy Address" }
                        }
                    }
                }
                {
                    #[cfg(feature = "external_payment_uris")]
                    {
                        rsx! {
                            a {
                                href: "{qr_value}",
                                class: "px-4 py-2.5 border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/20 rounded-lg text-sm font-medium transition",
                                "Open Wallet"
                            }
                        }
                    }
                    #[cfg(not(feature = "external_payment_uris"))]
                    {
                        rsx! {}
                    }
                }
            }
            div { class: "space-y-1.5",
                label { class: "block text-xs font-medium text-muted-foreground",
                    "Transaction ID (optional 64-hex txid for instant Fulcrum verification)"
                }
                input {
                    r#type: "text",
                    class: "w-full px-3 py-2 bg-background border border-border rounded-lg text-xs font-mono",
                    placeholder: "64-character hex txid (or leave blank for manual confirmation)",
                    value: "{txid_input}",
                    oninput: move |e| {
                        txid_input.set(e.value());
                        txid_error.set(None);
                    },
                }
                if let Some(ref err) = *txid_error.read() {
                    p { class: "text-xs text-destructive", "{err}" }
                }
            }
            button {
                r#type: "button",
                class: "w-full py-3 bg-emerald-600 hover:bg-emerald-700 text-white rounded-lg font-medium transition cursor-pointer",
                onclick: move |_| {
                    let raw = txid_input.read().trim().to_string();
                    if !raw.is_empty() && (raw.len() != 64 || !raw.chars().all(|c| c.is_ascii_hexdigit())) {
                        txid_error.set(Some("Txid must be exactly 64 hexadecimal characters.".to_string()));
                        return;
                    }
                    let proof = if raw.is_empty() {
                        "manual_payment".to_string()
                    } else {
                        raw.to_ascii_lowercase()
                    };
                    on_paid.call(proof);
                },
                "I've Paid - Continue"
            }
            button {
                r#type: "button",
                class: "w-full py-2 text-muted-foreground hover:text-foreground text-sm transition cursor-pointer",
                onclick: move |_| on_cancel.call(()),
                "Cancel"
            }
        }
    }
}

/// Lightning invoice display component with QR code
#[component]
fn LightningInvoiceDisplay(
    invoice: String,
    amount_sats: u64,
    on_paid: EventHandler<String>,
    on_cancel: EventHandler<()>,
) -> Element {
    let mut copied = use_signal(|| false);
    let mut waiting_for_payment = use_signal(|| false);
    let sanitized_invoice = crate::utils::validation::sanitize_lightning_invoice(&invoice);
    let qr_data = sanitized_invoice
        .as_ref()
        .map(|inv| format!("lightning:{}", inv))
        .unwrap_or_default();
    rsx! {
        div { class: "bg-card border border-border rounded-lg p-6 space-y-4",
            div { class: "text-center",
                h3 { class: "text-lg font-semibold mb-2", "Pay Lightning Invoice" }
                p { class: "text-muted-foreground text-sm",
                    "Scan QR code or copy invoice to your Lightning wallet"
                }
            }
            div { class: "flex justify-center py-4",
                div { class: "bg-white p-4 rounded-lg",
                    if !qr_data.is_empty() {
                        crate::components::QrCodeSvg {
                            value: qr_data.clone(),
                            label: Some("Lightning invoice QR code".to_string()),
                            class: Some("w-48 h-48".to_string()),
                        }
                    } else {
                        div { class: "w-48 h-48 flex items-center justify-center border-2 border-dashed border-gray-300 rounded text-xs text-center text-gray-500 p-4",
                            "Invalid Lightning invoice"
                        }
                    }
                }
            }
            div { class: "text-center",
                p { class: "text-2xl font-bold text-amber-500",
                    "⚡{crate::utils::format::format_sats_with_separator(amount_sats)} sats"
                }
            }
            div { class: "bg-muted/50 rounded-lg p-3",
                p { class: "text-xs font-mono break-all text-muted-foreground",
                    "{nostrblue_protocol::format::truncate_mid(&invoice, 30, 20, \"...\")}"
                }
            }
            {
                let invoice_for_copy = invoice.clone();
                rsx! {
                    button {
                        class: "w-full py-3 border border-border hover:bg-accent rounded-lg font-medium transition flex items-center justify-center gap-2",
                        onclick: move |_| {
                            let inv = invoice_for_copy.clone();
                            spawn(async move {
                                if crate::platform::clipboard::copy_to_clipboard(&inv).await.is_ok() {
                                    copied.set(true);
                                    crate::platform::timer::sleep_ms(2000).await;
                                    copied.set(false);
                                }
                            });
                        },
                        if *copied.read() {
                            "✓ Copied!"
                        } else {
                            "📋 Copy Invoice"
                        }
                    }
                }
            }
            if *waiting_for_payment.read() {
                div { class: "text-center py-4",
                    div { class: "flex items-center justify-center gap-2 text-blue-500",
                        div { class: "animate-spin w-5 h-5 border-2 border-blue-500 border-t-transparent rounded-full" }
                        span { "Waiting for payment confirmation..." }
                    }
                    p { class: "text-xs text-muted-foreground mt-2",
                        "If you've completed the payment, click below to continue"
                    }
                }
            }
            button {
                class: "w-full py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition",
                onclick: move |_| {
                    waiting_for_payment.set(true);
                    spawn(async move {
                        crate::platform::timer::sleep_ms(1500).await;
                        on_paid.call("manual_payment".to_string());
                    });
                },
                if *waiting_for_payment.read() {
                    "Completing Order..."
                } else {
                    "I've Paid - Complete Order"
                }
            }
            button {
                class: "w-full py-2 text-muted-foreground hover:text-foreground text-sm transition",
                onclick: move |_| on_cancel.call(()),
                "Cancel"
            }
            div { class: "bg-blue-500/10 border border-blue-500/30 rounded-lg p-3 text-sm",
                div { class: "flex items-start gap-2",
                    span { class: "text-blue-500 shrink-0", "ℹ️" }
                    div {
                        p { class: "text-blue-600 dark:text-blue-400",
                            "After payment, the merchant will receive your order and verify the payment before fulfilling it."
                        }
                    }
                }
            }
        }
    }
}

/// Multi-merchant payment display component
#[component]
fn MultiMerchantPaymentDisplay(
    payments: Vec<MerchantPayment>,
    current_idx: usize,
    on_payment_confirmed: EventHandler<String>,
    on_cancel: EventHandler<()>,
) -> Element {
    let mut copied = use_signal(|| false);
    let current = payments.get(current_idx);
    let paid_count = payments.iter().filter(|p| p.paid).count();
    let total_count = payments.len();
    let has_more_unpaid = payments
        .iter()
        .enumerate()
        .any(|(idx, p)| idx != current_idx && !p.paid);
    rsx! {
        div { class: "bg-card border border-border rounded-lg p-6 space-y-4",
            div { class: "text-center",
                h3 { class: "text-lg font-semibold mb-2", "Pay Merchants ({paid_count}/{total_count})" }
                p { class: "text-muted-foreground text-sm",
                    "Your order includes items from multiple sellers"
                }
            }
            div { class: "flex justify-center gap-2 py-2",
                for (idx , payment) in payments.iter().enumerate() {
                    div {
                        key: "{payment.pubkey}",
                        class: if payment.paid { "w-8 h-8 rounded-full bg-green-500 text-white flex items-center justify-center text-sm" } else if idx == current_idx { "w-8 h-8 rounded-full bg-blue-500 text-white flex items-center justify-center text-sm animate-pulse" } else { "w-8 h-8 rounded-full bg-muted text-muted-foreground flex items-center justify-center text-sm" },
                        if payment.paid {
                            "✓"
                        } else {
                            "{idx + 1}"
                        }
                    }
                }
            }
            div { class: "space-y-2 py-2",
                for (idx , payment) in payments.iter().enumerate() {
                    div {
                        key: "{payment.pubkey}-list",
                        class: if idx == current_idx && !payment.paid { "flex items-center justify-between p-3 bg-blue-500/10 border border-blue-500/30 rounded-lg" } else if payment.paid { "flex items-center justify-between p-3 bg-green-500/10 border border-green-500/30 rounded-lg" } else { "flex items-center justify-between p-3 bg-muted/50 rounded-lg opacity-60" },
                        div { class: "flex items-center gap-2",
                            if payment.paid {
                                span { class: "text-green-500", "✓" }
                            } else if idx == current_idx {
                                span { class: "text-blue-500", "⚡" }
                            } else {
                                span { class: "text-muted-foreground", "○" }
                            }
                            span { class: "font-medium", "{payment.name}" }
                        }
                        span { class: "text-amber-500 font-medium",
                            "⚡{format_sats_with_separator(payment.amount_sats)}"
                        }
                    }
                }
            }
            if let Some(payment) = current {
                if !payment.paid {
                    if let Some(ref invoice) = payment.invoice {
                        {
                            let qr_data = crate::utils::validation::sanitize_lightning_invoice(invoice)
                                .map(|inv| format!("lightning:{inv}"));
                            rsx! {
                                div { class: "flex justify-center py-4",
                                    div { class: "bg-white p-4 rounded-lg",
                                        if let Some(qr_value) = qr_data {
                                            crate::components::QrCodeSvg {
                                                value: qr_value,
                                                label: Some("Lightning invoice QR code".to_string()),
                                                class: Some("w-48 h-48".to_string()),
                                            }
                                        } else {
                                            div { class: "w-48 h-48 flex items-center justify-center border-2 border-dashed border-gray-300 rounded text-xs text-center text-gray-500 p-4",
                                                "Invalid Lightning invoice"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "text-center",
                            p { class: "text-sm text-muted-foreground mb-1", "Paying {payment.name}" }
                            p { class: "text-2xl font-bold text-amber-500",
                                "⚡{format_sats_with_separator(payment.amount_sats)} sats"
                            }
                        }
                        div { class: "bg-muted/50 rounded-lg p-3",
                            p { class: "text-xs font-mono break-all text-muted-foreground",
                                "{nostrblue_protocol::format::truncate_mid(&invoice, 30, 20, \"...\")}"
                            }
                        }
                        {
                            let invoice_for_copy = invoice.clone();
                            rsx! {
                                button {
                                    class: "w-full py-3 border border-border hover:bg-accent rounded-lg font-medium transition flex items-center justify-center gap-2",
                                    onclick: move |_| {
                                        let inv = invoice_for_copy.clone();
                                        spawn(async move {
                                            if crate::platform::clipboard::copy_to_clipboard(&inv).await.is_ok() {
                                                copied.set(true);
                                                crate::platform::timer::sleep_ms(2000).await;
                                                copied.set(false);
                                            }
                                        });
                                    },
                                    if *copied.read() {
                                        "✓ Copied!"
                                    } else {
                                        "📋 Copy Invoice"
                                    }
                                }
                            }
                        }
                        button {
                            class: "w-full py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition",
                            onclick: move |_| {
                                on_payment_confirmed.call("manual_payment".to_string());
                            },
                            if has_more_unpaid {
                                "I've Paid - Next Merchant →"
                            } else {
                                "I've Paid - Complete Order"
                            }
                        }
                    } else {
                        div { class: "text-center py-8",
                            div { class: "animate-spin w-8 h-8 border-2 border-blue-500 border-t-transparent rounded-full mx-auto mb-4" }
                            p { class: "text-muted-foreground",
                                "Getting invoice for {payment.name}..."
                            }
                        }
                    }
                }
            }
            button {
                class: "w-full py-2 text-muted-foreground hover:text-foreground text-sm transition",
                onclick: move |_| on_cancel.call(()),
                "Cancel"
            }
            p { class: "text-xs text-muted-foreground text-center",
                "Each merchant receives payment directly. Manual confirmation trusts your honesty."
            }
        }
    }
}

/// Shipping step component with address and shipping options
#[component]
fn ShippingStep(
    cart_items: Vec<CartItem>,
    shipping_address: String,
    on_address_change: EventHandler<String>,
    on_continue: EventHandler<()>,
) -> Element {
    let physical_items: Vec<CartItem> = cart_items
        .iter()
        .filter(|item| item.product.requires_shipping())
        .cloned()
        .collect();
    let mut shipping_options_map = use_signal(HashMap::<String, Vec<ShippingOption>>::new);
    let mut shipping_loading = use_signal(|| true);
    let items_for_effect = physical_items.clone();
    use_effect(move || {
        let items = items_for_effect.clone();
        spawn(async move {
            shipping_loading.set(true);
            let mut opts_map = HashMap::new();
            for item in items {
                if !item.product.shipping_options.is_empty()
                    && let Ok(opts) = fetch_shipping_options(&item.product.shipping_options).await
                {
                    opts_map.insert(item.product.naddr.clone(), opts);
                }
            }
            shipping_options_map.set(opts_map);
            shipping_loading.set(false);
        });
    });
    let shipping_total: u64 = physical_items
        .iter()
        .filter_map(|item| {
            item.selected_shipping.as_ref().and_then(|selected_naddr| {
                shipping_options_map
                    .read()
                    .get(&item.product.naddr)
                    .and_then(|opts| opts.iter().find(|o| &o.naddr == selected_naddr))
                    .and_then(|opt| opt.to_sats())
            })
        })
        .sum();
    let all_shipping_selected = physical_items.iter().all(|item| {
        let has_options = shipping_options_map
            .read()
            .get(&item.product.naddr)
            .map(|opts| !opts.is_empty())
            .unwrap_or(false);
        !has_options || item.selected_shipping.is_some()
    });
    let can_continue = !shipping_address.trim().is_empty() && all_shipping_selected;
    rsx! {
        div { class: "space-y-6",
            h2 { class: "text-lg font-semibold", "Shipping" }
            if !physical_items.is_empty() {
                div { class: "space-y-4",
                    h3 { class: "text-sm font-medium text-muted-foreground", "Select Shipping Options" }
                    if *shipping_loading.read() {
                        div { class: "text-center py-4",
                            div { class: "animate-spin w-6 h-6 border-2 border-blue-500 border-t-transparent rounded-full mx-auto mb-2" }
                            p { class: "text-sm text-muted-foreground", "Loading shipping options..." }
                        }
                    } else {
                        for item in physical_items.iter() {
                            {
                                let opts = shipping_options_map
                                    .read()
                                    .get(&item.product.naddr)
                                    .cloned()
                                    .unwrap_or_default();
                                let selected = item.selected_shipping.clone();
                                if !opts.is_empty() {
                                    rsx! {
                                        div {
                                            key: "{item.product.naddr}",
                                            class: "bg-card border border-border rounded-lg p-4",
                                            div { class: "flex items-center gap-3 mb-3",
                                                div { class: "w-12 h-12 bg-muted rounded shrink-0 overflow-hidden",
                                                    if let Some(img) = item.product.images.first() {
                                                        img { src: "{img.url}", class: "w-full h-full object-cover" }
                                                    } else {
                                                        div { class: "w-full h-full flex items-center justify-center text-xl",
                                                            "📦"
                                                        }
                                                    }
                                                }
                                                div { class: "flex-1 min-w-0",
                                                    p { class: "font-medium truncate", "{item.product.title}" }
                                                    p { class: "text-sm text-muted-foreground", "Qty: {item.quantity}" }
                                                }
                                            }
                                            div { class: "space-y-2",
                                                for opt in opts.iter() {
                                                    {
                                                        let opt_naddr = opt.naddr.clone();
                                                        let item_naddr = item.product.naddr.clone();
                                                        let is_selected = selected.as_ref() == Some(&opt.naddr);
                                                        rsx! {
                                                            button {
                                                                key: "{opt.naddr}",
                                                                class: if is_selected { "w-full p-3 bg-blue-500/10 border-2 border-blue-500 rounded-lg text-left" } else { "w-full p-3 bg-muted/50 border border-border rounded-lg text-left hover:border-ring transition" },
                                                                onclick: move |_| {
                                                                    set_cart_item_shipping(&item_naddr, Some(opt_naddr.clone()));
                                                                },
                                                                div { class: "flex items-center justify-between",
                                                                    div {
                                                                        p { class: "font-medium text-sm", "{opt.title}" }
                                                                        if !opt.countries.is_empty() {
                                                                            p { class: "text-xs text-muted-foreground", "Ships to: {opt.countries.join(\", \")}" }
                                                                        }
                                                                        if let Some(duration) = opt.display_duration() {
                                                                            p { class: "text-xs text-muted-foreground", "Est. delivery: {duration}" }
                                                                        }
                                                                    }
                                                                    div { class: "text-right",
                                                                        span { class: "text-amber-500 font-medium", "{opt.display_price()}" }
                                                                        if is_selected {
                                                                            span { class: "ml-2 text-blue-500", "✓" }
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
                                } else {
                                    rsx! {}
                                }
                            }
                        }
                    }
                }
            }
            div { class: "bg-card border border-border rounded-lg p-4",
                h3 { class: "text-sm font-medium mb-3", "Delivery Address" }
                p { class: "text-xs text-muted-foreground mb-4",
                    "Your address will be encrypted and only visible to the seller."
                }
                textarea {
                    class: "w-full h-32 px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500 resize-none",
                    placeholder: "Enter your full shipping address...\n\nName\nStreet Address\nCity, State/Province, ZIP\nCountry",
                    value: "{shipping_address}",
                    oninput: move |e| on_address_change.call(e.value()),
                }
            }
            if shipping_total > 0 {
                div { class: "bg-muted/50 rounded-lg p-4",
                    div { class: "flex justify-between",
                        span { class: "text-muted-foreground", "Shipping" }
                        span { class: "text-amber-500 font-medium",
                            "⚡{format_sats_with_separator(shipping_total)} sats"
                        }
                    }
                }
            }
            if !all_shipping_selected && !*shipping_loading.read() {
                div { class: "bg-amber-500/10 border border-amber-500/30 rounded-lg p-3 text-sm text-amber-600 dark:text-amber-400",
                    "Please select a shipping option for all items before continuing."
                }
            }
            button {
                class: "w-full py-4 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition disabled:opacity-50",
                disabled: !can_continue,
                onclick: move |_| on_continue.call(()),
                "Continue to Payment"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nip99::{
        Product, ProductFormat, ProductPrice, ProductType, ProductVisibility, ShippingService,
    };

    fn sample_product(pubkey: &str, d_tag: &str, amount: f64, currency: &str) -> Product {
        let coord = format!("30402:{pubkey}:{d_tag}");
        Product {
            event_id: format!("ev-{d_tag}"),
            pubkey: pubkey.to_string(),
            d_tag: d_tag.to_string(),
            naddr: coord.clone(),
            coordinate: coord,
            created_at: 0,
            published_at: None,
            title: format!("Product {d_tag}"),
            summary: None,
            description: None,
            price: ProductPrice {
                amount,
                currency: currency.to_string(),
                frequency: None,
            },
            stock: Some(10),
            images: Vec::new(),
            specs: Vec::new(),
            weight: None,
            dimensions: None,
            shipping_options: Vec::new(),
            categories: Vec::new(),
            location: None,
            geohash: None,
            visibility: ProductVisibility::OnSale,
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            parent_product: None,
            collections: Vec::new(),
            condition: None,
            download_url: None,
            license_key: None,
            content_hash: None,
            file_size: None,
            file_type: None,
            status: None,
        }
    }

    #[test]
    fn group_items_by_merchant_handles_three_plus_merchants_and_btc_and_shipping() {
        let shipping_naddr = "30406:merchant-b:express-test".to_string();
        let shipping = ShippingOption {
            event_id: "ev-ship".to_string(),
            pubkey: "merchant-b".to_string(),
            d_tag: "express-test".to_string(),
            naddr: shipping_naddr.clone(),
            coordinate: shipping_naddr.clone(),
            created_at: 0,
            title: "Express".to_string(),
            description: None,
            base_price: 2_500.0,
            currency: "sats".to_string(),
            countries: vec!["US".to_string()],
            regions: Vec::new(),
            service: ShippingService::Express,
            carrier: None,
            duration_min: None,
            duration_max: None,
            duration_unit: None,
            location: None,
            geohash: None,
            weight_min: None,
            weight_max: None,
            dim_min: None,
            dim_max: None,
            price_per_weight: None,
            price_per_volume: None,
            price_per_distance: None,
        };
        crate::stores::shop_store::cache_shipping(shipping);

        let items = vec![
            CartItem {
                product: sample_product("merchant-a", "item1", 10_000.0, "sats"),
                quantity: 2,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product("merchant-b", "item2", 0.001, "BTC"),
                quantity: 1,
                selected_shipping: Some(shipping_naddr),
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product("merchant-c", "item3", 5_000.0, "sat"),
                quantity: 3,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
        ];

        let grouped = group_items_for_asset(&items, PaymentAsset::BtcSats)
            .expect("all three merchants should price cleanly");
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped[0].0, "merchant-a");
        assert_eq!(grouped[0].2, 20_000);
        assert_eq!(grouped[1].0, "merchant-b");
        assert_eq!(grouped[1].2, 102_500);
        assert_eq!(grouped[2].0, "merchant-c");
        assert_eq!(grouped[2].2, 15_000);
    }

    #[test]
    fn group_items_by_merchant_fails_closed_on_unconvertible_or_zero_price() {
        let zero_item = vec![CartItem {
            product: sample_product("merchant-zero", "free", 0.0, "sats"),
            quantity: 1,
            selected_shipping: None,
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        }];
        assert!(group_items_for_asset(&zero_item, PaymentAsset::BtcSats).is_err());

        let missing_shipping = vec![CartItem {
            product: sample_product("merchant-ship", "p1", 1_000.0, "sats"),
            quantity: 1,
            selected_shipping: Some("30406:merchant-ship:unloaded-shipping".to_string()),
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        }];
        assert!(group_items_for_asset(&missing_shipping, PaymentAsset::BtcSats).is_err());
    }

    #[test]
    fn group_items_for_asset_partitions_btc_and_scruple_without_cross_conversion() {
        let mixed = vec![
            CartItem {
                product: sample_product("merchant-a", "btc-item", 10_000.0, "sats"),
                quantity: 1,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product("merchant-a", "xsl-item", 1.5, "XSL"),
                quantity: 2,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product("merchant-a", "bch-item", 0.05, "BCH"),
                quantity: 3,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
        ];
        let btc = group_items_for_asset(&mixed, PaymentAsset::BtcSats).expect("btc group");
        let xsl = group_items_for_asset(&mixed, PaymentAsset::ScrupleGrains).expect("xsl group");
        let bch = group_items_for_asset(&mixed, PaymentAsset::BchSats).expect("bch group");
        assert_eq!(btc.len(), 1);
        assert_eq!(btc[0].2, 10_000);
        assert_eq!(xsl.len(), 1);
        assert_eq!(xsl[0].2, 300_000_000);
        assert_eq!(bch.len(), 1);
        assert_eq!(bch[0].2, 15_000_000);
    }

    #[test]
    fn proofs_by_merchant_isolates_per_merchant_preimages() {
        let payments = vec![
            MerchantPayment {
                pubkey: "pk-a".to_string(),
                name: "Alice".to_string(),
                asset: PaymentAsset::BtcSats,
                lud16: "alice@example.com".to_string(),
                amount_sats: 1000,
                amount_grains: 0,
                amount_bch_sats: 0,
                cashu_mints: Vec::new(),
                cashu_p2pk: None,
                scruple_federations: Vec::new(),
                scruple_lock_pubkey: None,
                scruple_l1_address: None,
                bch_address: None,
                items: Vec::new(),
                invoice: None,
                payment_hash: None,
                paid: true,
                preimage: Some("preimage-a".to_string()),
                payment_medium: Some("lightning".to_string()),
            },
            MerchantPayment {
                pubkey: "pk-b".to_string(),
                name: "Bob".to_string(),
                asset: PaymentAsset::BtcSats,
                lud16: "bob@example.com".to_string(),
                amount_sats: 2000,
                amount_grains: 0,
                amount_bch_sats: 0,
                cashu_mints: Vec::new(),
                cashu_p2pk: None,
                scruple_federations: Vec::new(),
                scruple_lock_pubkey: None,
                scruple_l1_address: None,
                bch_address: None,
                items: Vec::new(),
                invoice: None,
                payment_hash: None,
                paid: false,
                preimage: None,
                payment_medium: None,
            },
            MerchantPayment {
                pubkey: "pk-c".to_string(),
                name: "Carol".to_string(),
                asset: PaymentAsset::BtcSats,
                lud16: "carol@example.com".to_string(),
                amount_sats: 3000,
                amount_grains: 0,
                amount_bch_sats: 0,
                cashu_mints: Vec::new(),
                cashu_p2pk: None,
                scruple_federations: Vec::new(),
                scruple_lock_pubkey: None,
                scruple_l1_address: None,
                bch_address: None,
                items: Vec::new(),
                invoice: None,
                payment_hash: None,
                paid: true,
                preimage: Some("preimage-c".to_string()),
                payment_medium: Some("lightning".to_string()),
            },
        ];
        let proofs = proofs_by_merchant(&payments);
        assert_eq!(proofs.len(), 2);
        assert_eq!(proofs.get("pk-a").map(String::as_str), Some("preimage-a"));
        assert!(!proofs.contains_key("pk-b"));
        assert_eq!(proofs.get("pk-c").map(String::as_str), Some("preimage-c"));
    }
}
