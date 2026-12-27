//! Checkout Step 3: Multi-Merchant Multi-Asset Payment Execution (`payment.rs`).
//!
//! - Evaluates `WalletRailPicker` across ALL merchants in the batch (fixing the single-merchant bug)
//! - Uses shared `LightningInvoicePanel` for QR/Copy/instant-pay fallback
//! - Persists multi-asset crash-recovery receipts inside encrypted `ShopDatabase`
//! - Enforces Play Store feature isolation (`cashu`, `bch`, `scruple`, `spark`, `external_payment_uris`)

use super::state::{
    btc_checkout_cashu_target, check_merchant_invoice, clear_persisted_receipts_db,
    persist_merchant_receipt_db, proofs_by_merchant, scruple_proofs_by_merchant, CheckoutFormState,
    CheckoutFormStateStoreExt, CheckoutStep, MerchantPayment,
};
use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, ShieldIcon};
use crate::components::{CopyButton, LightningInvoicePanel, QrCodeSvg, WalletRailPicker};
use crate::services::lnurl;
use crate::services::payments::asset::PaymentAsset;
use crate::services::payments::coordinator::{self, CoordinatorPayOutcome, PaymentTarget};
use crate::stores::nwc_store::{self, NwcPayOutcome};
use crate::stores::shop_database::PersistedShopReceipt;
use crate::stores::shop_store::{
    self, create_bch_shop_order_with_proofs, create_pay_later_order,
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
use std::collections::HashMap;

#[allow(clippy::too_many_arguments)]
async fn submit_paid_shop_order(
    asset: PaymentAsset,
    batch_items: Vec<CartItem>,
    mut merchant_payments: Signal<Vec<MerchantPayment>>,
    mut lightning_invoice: Signal<Option<String>>,
    mut show_invoice_qr: Signal<bool>,
    mut show_scruple_manual_idx: Signal<Option<usize>>,
    mut show_bch_manual_idx: Signal<Option<usize>>,
    mut payment_processing: Signal<bool>,
    mut order_id: Signal<Option<String>>,
    mut order_warning: Signal<Option<String>>,
    mut pending_order_retry: Signal<bool>,
    form: Store<CheckoutFormState>,
) {
    payment_processing.set(true);
    let payments = merchant_payments.peek().clone();
    let items: Vec<CartItem> = if payments.is_empty() {
        batch_items
    } else {
        payments
            .iter()
            .flat_map(|p| p.items.iter().cloned())
            .collect()
    };
    let shipping = form.peek().formatted_shipping_address();
    let all_preimages: Vec<String> = payments
        .iter()
        .filter_map(|p| p.preimage.clone())
        .collect();
    let proof = all_preimages.join(",");

    let merchant_meta: HashMap<String, shop_store::MerchantCheckoutMeta> = payments
        .iter()
        .map(|p| {
            let total_minor = match asset {
                PaymentAsset::BtcSats => Some(p.amount_sats),
                PaymentAsset::ScrupleGrains => Some(p.amount_grains),
                PaymentAsset::BchSats => Some(p.amount_bch_sats),
            };
            (
                p.pubkey.clone(),
                shop_store::MerchantCheckoutMeta {
                    total_minor,
                    shipping_option: p.shipping_option.clone(),
                    shipping_cost_minor: p.shipping_cost_minor,
                    shipping_currency: p.shipping_currency.clone(),
                    shipping_quote_json: p
                        .policy_quote
                        .as_ref()
                        .and_then(|q| serde_json::to_string(q).ok()),
                },
            )
        })
        .collect();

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
                items.clone(),
                shipping,
                None,
                payment_medium,
                &proof,
                merchant_proofs,
                merchant_meta,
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
                items.clone(),
                shipping,
                None,
                "bch_onchain",
                &proof,
                merchant_proofs,
                merchant_amounts,
                merchant_meta,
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
                items.clone(),
                shipping,
                None,
                payment_medium,
                &proof,
                merchant_proofs,
                merchant_meta,
            )
            .await
        }
    };

    match submit_result {
        Ok(id) => {
            clear_persisted_receipts_db(&payments).await;
            order_id.set(Some(id));
            order_warning.set(None);
            pending_order_retry.set(false);
            shop_store::remove_cart_items_for_batch(&items);
            show_invoice_qr.set(false);
            show_scruple_manual_idx.set(None);
            show_bch_manual_idx.set(None);
            lightning_invoice.set(None);
            merchant_payments.set(Vec::new());
            form.step().set(CheckoutStep::Complete);
        }
        Err(e) => {
            log::error!("Failed to send order after payment: {e}");
            pending_order_retry.set(true);
            show_invoice_qr.set(false);
            show_scruple_manual_idx.set(None);
            show_bch_manual_idx.set(None);
            lightning_invoice.set(None);
            order_warning.set(Some(format!(
                "Payments succeeded, but sending the encrypted Kind-16 order failed: {e}. Your receipts are preserved securely below — click \"Retry Sending Order\" or copy proofs to contact the seller."
            )));
        }
    }
    payment_processing.set(false);
}

#[allow(clippy::too_many_arguments)]
async fn process_merchant_payments(
    start_idx: usize,
    asset: PaymentAsset,
    batch_items: Vec<CartItem>,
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
    form: Store<CheckoutFormState>,
) {
    payment_processing.set(true);
    payment_error.set(None);

    if chosen_rail == rail_ids::PAY_LATER {
        let shipping = form.peek().formatted_shipping_address();
        let note = {
            let n = form.peek().delivery_notes.trim().to_string();
            (!n.is_empty()).then_some(n)
        };
        match create_pay_later_order(batch_items.clone(), shipping, None, note).await {
            Ok(id) => {
                order_id.set(Some(id));
                order_warning.set(None);
                shop_store::remove_cart_items_for_batch(&batch_items);
                form.step().set(CheckoutStep::Complete);
            }
            Err(e) => payment_error.set(Some(e)),
        }
        payment_processing.set(false);
        return;
    }

    let total_merchants = merchant_payments.peek().len();
    if total_merchants == 0 {
        payment_error.set(Some(
            "No merchant instant payment address available for this asset. Choose Pay Later / Request Invoice instead."
                .to_string(),
        ));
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
                    CoordinatorPayOutcome::Paid { proof_medium, proof, .. } => {
                        let mut updated = merchant_payments.peek().clone();
                        if idx < updated.len() {
                            updated[idx].paid = true;
                            updated[idx].preimage = Some(proof);
                            updated[idx].payment_medium = Some(proof_medium);
                            persist_merchant_receipt_db(&updated[idx]).await;
                            merchant_payments.set(updated);
                        }
                        continue;
                    }
                    CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                        let msg = format!(
                            "Scruple payment status for {} is uncertain ({reason}). Verify your Scruple wallet before retrying.",
                            current.name
                        );
                        ambiguous_payment.set(Some(msg.clone()));
                        payment_error.set(Some(msg));
                        payment_processing.set(false);
                        return;
                    }
                    CoordinatorPayOutcome::Failed { reason, .. } => {
                        payment_error.set(Some(format!("Scruple payment to {} failed: {reason}", current.name)));
                        payment_processing.set(false);
                        return;
                    }
                }
            }
            if current.scruple_l1_address.is_some() {
                show_scruple_manual_idx.set(Some(idx));
                payment_processing.set(false);
                return;
            }
            payment_error.set(Some(format!(
                "{} has no Scruple L1 address published. Use Pay Later instead.",
                current.name
            )));
            payment_processing.set(false);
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
                    CoordinatorPayOutcome::Paid { proof_medium, proof, .. } => {
                        let mut updated = merchant_payments.peek().clone();
                        if idx < updated.len() {
                            updated[idx].paid = true;
                            updated[idx].preimage = Some(proof);
                            updated[idx].payment_medium = Some(proof_medium);
                            persist_merchant_receipt_db(&updated[idx]).await;
                            merchant_payments.set(updated);
                        }
                        continue;
                    }
                    CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                        let msg = format!(
                            "Bitcoin Cash payment status for {} is uncertain ({reason}). Check /bchwallet before retrying.",
                            current.name
                        );
                        ambiguous_payment.set(Some(msg.clone()));
                        payment_error.set(Some(msg));
                        payment_processing.set(false);
                        return;
                    }
                    CoordinatorPayOutcome::Failed { reason, .. } => {
                        payment_error.set(Some(format!("BCH payment to {} failed: {reason}", current.name)));
                        payment_processing.set(false);
                        return;
                    }
                }
            }
            if current.bch_address.is_some() {
                show_bch_manual_idx.set(Some(idx));
                payment_processing.set(false);
                return;
            }
            payment_error.set(Some(format!(
                "{} has no Bitcoin Cash address published. Use Pay Later instead.",
                current.name
            )));
            payment_processing.set(false);
            return;
        }

        // Direct Cashu P2PK path
        #[cfg(feature = "cashu")]
        if chosen_rail == rail_ids::CASHU_DIRECT {
            let Some(ref p2pk) = current.cashu_p2pk else {
                payment_error.set(Some(format!(
                    "{} has not published a NIP-61 Cashu P2PK key.",
                    current.name
                )));
                payment_processing.set(false);
                return;
            };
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
                        updated[idx].payment_medium = Some("cashu".to_string());
                        persist_merchant_receipt_db(&updated[idx]).await;
                        merchant_payments.set(updated);
                    }
                    continue;
                }
                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                    let msg = format!(
                        "Cashu payment status for {} is uncertain ({reason}). Check your Cashu wallet before retrying.",
                        current.name
                    );
                    ambiguous_payment.set(Some(msg.clone()));
                    payment_error.set(Some(msg));
                    payment_processing.set(false);
                    return;
                }
                CoordinatorPayOutcome::Failed { reason, .. } => {
                    payment_error.set(Some(format!("Cashu payment to {} failed: {reason}", current.name)));
                    payment_processing.set(false);
                    return;
                }
            }
        }

        // Lightning invoice fetch & strict BOLT11 verification
        let (invoice, payment_hash) = match current.invoice.as_deref().and_then(|inv| {
            check_merchant_invoice(inv, current.amount_sats)
                .ok()
                .map(|h| (inv.to_string(), h))
        }) {
            Some(valid) => valid,
            None => {
                let inv = match lnurl::get_invoice_from_lud16(
                    &current.lud16,
                    current.amount_sats,
                    Some(&format!("Order: {}", current.name)),
                )
                .await
                {
                    Ok(inv) => inv,
                    Err(e) => {
                        payment_error.set(Some(format!("Failed to get invoice from {}: {e}", current.name)));
                        payment_processing.set(false);
                        return;
                    }
                };
                match check_merchant_invoice(&inv, current.amount_sats) {
                    Ok(hash) => (inv, hash),
                    Err(e) => {
                        payment_error.set(Some(format!("Refusing invalid invoice from {}: {e}", current.name)));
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

        // Spark instant pay
        #[cfg(feature = "spark")]
        if chosen_rail == rail_ids::SPARK {
            let target = PaymentTarget {
                amount_sats: current.amount_sats,
                bolt11: Some(invoice.clone()),
                recipient_pubkey: Some(current.pubkey.clone()),
                ..Default::default()
            };
            match coordinator::pay_via_rail(rail_ids::SPARK, &target, None).await {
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
                    let mut updated = merchant_payments.peek().clone();
                    if idx < updated.len() {
                        updated[idx].paid = true;
                        updated[idx].preimage = Some(rec);
                        persist_merchant_receipt_db(&updated[idx]).await;
                        merchant_payments.set(updated);
                    }
                    continue;
                }
                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                    let msg = format!("Spark payment status for {} is uncertain ({reason}). Check your wallet before retrying.", current.name);
                    ambiguous_payment.set(Some(msg.clone()));
                    payment_error.set(Some(msg));
                    payment_processing.set(false);
                    return;
                }
                CoordinatorPayOutcome::Failed { reason, .. } => {
                    payment_error.set(Some(format!("Spark payment declined ({reason}); showing invoice QR.")));
                    show_invoice_qr.set(true);
                    payment_processing.set(false);
                    return;
                }
            }
        }

        // Cashu Lightning Melt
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
                        persist_merchant_receipt_db(&updated[idx]).await;
                        merchant_payments.set(updated);
                    }
                    continue;
                }
                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                    let msg = format!("Cashu melt status for {} is uncertain ({reason}). Verify wallet before retrying.", current.name);
                    ambiguous_payment.set(Some(msg.clone()));
                    payment_error.set(Some(msg));
                    payment_processing.set(false);
                    return;
                }
                CoordinatorPayOutcome::Failed { reason, .. } => {
                    payment_error.set(Some(format!("Cashu melt failed ({reason}); showing invoice QR.")));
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
                        persist_merchant_receipt_db(&updated[idx]).await;
                        merchant_payments.set(updated);
                    }
                    continue;
                }
                CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                    let msg = format!("WebLN status for {} is uncertain ({reason}). Check wallet before retrying.", current.name);
                    ambiguous_payment.set(Some(msg.clone()));
                    payment_error.set(Some(msg));
                    payment_processing.set(false);
                    return;
                }
                CoordinatorPayOutcome::Failed { reason, .. } => {
                    payment_error.set(Some(format!("WebLN declined ({reason}); showing invoice QR.")));
                    show_invoice_qr.set(true);
                    payment_processing.set(false);
                    return;
                }
            }
        }

        if chosen_rail == rail_ids::NWC && nwc_store::is_connected() {
            match nwc_store::pay_invoice_verified(invoice.clone()).await {
                NwcPayOutcome::Paid { preimage, .. } => {
                    let rec = preimage
                        .filter(|p| !p.is_empty())
                        .unwrap_or_else(|| format!("nwc_settled:{payment_hash}"));
                    let mut updated = merchant_payments.peek().clone();
                    if idx < updated.len() {
                        updated[idx].paid = true;
                        updated[idx].preimage = Some(rec);
                        persist_merchant_receipt_db(&updated[idx]).await;
                        merchant_payments.set(updated);
                    }
                    continue;
                }
                NwcPayOutcome::Ambiguous(msg) => {
                    let warn = format!("NWC status for {} is uncertain ({msg}). Verify wallet before retrying.", current.name);
                    ambiguous_payment.set(Some(warn.clone()));
                    payment_error.set(Some(warn));
                    payment_processing.set(false);
                    return;
                }
                NwcPayOutcome::Failed(msg) => {
                    payment_error.set(Some(format!("NWC declined ({msg}); showing invoice QR.")));
                    show_invoice_qr.set(true);
                    payment_processing.set(false);
                    return;
                }
            }
        }

        // External QR / Copy / Wallet URI handoff via shared LightningInvoicePanel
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
            batch_items,
            merchant_payments,
            lightning_invoice,
            show_invoice_qr,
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
        payment_processing.set(false);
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
    let mut show_scruple_manual_idx = use_signal(|| None::<usize>);
    let mut show_bch_manual_idx = use_signal(|| None::<usize>);
    let mut manual_txid = use_signal(String::new);
    let payment_processing = use_signal(|| false);
    let mut payment_error = use_signal(|| None::<String>);
    let mut ambiguous_payment = use_signal(|| None::<String>);
    let order_warning = use_signal(|| None::<String>);
    let pending_order_retry = use_signal(|| false);

    let payments_snap = merchant_payments.read().clone();
    let total_sats: u64 = payments_snap.iter().map(|p| p.amount_sats).sum();
    let total_bch: u64 = payments_snap.iter().map(|p| p.amount_bch_sats).sum();
    let total_grains: u64 = payments_snap.iter().map(|p| p.amount_grains).sum();

    // Multi-merchant coherent rail evaluation (checking EVERY merchant, never only index 0)
    let eval_target = match effective_asset {
        PaymentAsset::BtcSats => {
            let (shared_mints, shared_p2pk) = btc_checkout_cashu_target(&payments_snap);
            let all_lud16 =
                !payments_snap.is_empty() && payments_snap.iter().all(|p| !p.lud16.is_empty());
            PaymentTarget {
                asset: PaymentAsset::BtcSats,
                amount_sats: total_sats,
                recipient_lud16: all_lud16
                    .then(|| payments_snap.first().map(|p| p.lud16.clone()))
                    .flatten(),
                recipient_cashu_mints: shared_mints,
                recipient_cashu_p2pk: shared_p2pk,
                allow_pay_later: true,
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
                    .map(|a| vec![PayToTarget { payto_type: "bitcoincash".into(), address: a }])
                    .unwrap_or_default(),
                allow_pay_later: true,
                ..Default::default()
            }
        }
        PaymentAsset::ScrupleGrains => {
            let all_l1 = !payments_snap.is_empty()
                && payments_snap.iter().all(|p| p.scruple_l1_address.is_some());
            let all_ecash = !payments_snap.is_empty()
                && payments_snap
                    .iter()
                    .all(|p| !p.scruple_federations.is_empty() && p.scruple_lock_pubkey.is_some());
            let first_l1 = all_l1
                .then(|| payments_snap.first().and_then(|p| p.scruple_l1_address.clone()))
                .flatten();
            PaymentTarget {
                asset: PaymentAsset::ScrupleGrains,
                amount_grains: Some(total_grains),
                recipient_scruple_federations: if all_ecash {
                    payments_snap
                        .first()
                        .map(|p| p.scruple_federations.clone())
                        .unwrap_or_default()
                } else {
                    Vec::new()
                },
                recipient_scruple_lock_pubkey: all_ecash
                    .then(|| payments_snap.first().and_then(|p| p.scruple_lock_pubkey.clone()))
                    .flatten(),
                recipient_scruple_l1_address: first_l1.clone(),
                recipient_payto: first_l1
                    .map(|a| vec![PayToTarget { payto_type: "scruple".into(), address: a }])
                    .unwrap_or_default(),
                allow_pay_later: true,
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
                    "Instant settlement unavailable for: {merchants_without_route.join(\", \")}. Use Pay Later / Request Invoice to send your order."
                }
            }

            // Per-Merchant Payment Breakdown
            div { class: "rounded-2xl border border-border/80 bg-card p-4 space-y-3",
                div { class: "flex items-center justify-between text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                    span { "Payment Breakdown ({payments_snap.len()} merchant(s))" }
                    span { class: "font-mono text-foreground tabular-nums",
                        match effective_asset {
                            PaymentAsset::BtcSats => format!("{} sats", format_sats_with_separator(total_sats)),
                            PaymentAsset::BchSats => format_bch_auto(total_bch),
                            PaymentAsset::ScrupleGrains => format!("℈ {}", format_scruple_auto(total_grains)),
                        }
                    }
                }
                for p in payments_snap.iter() {
                    div {
                        key: "mp-{p.pubkey}",
                        class: "flex items-center justify-between gap-2 text-xs py-1.5 border-t border-border/50",
                        div { class: "flex items-center gap-2 min-w-0",
                            if p.paid {
                                CheckCircleIcon { class: "w-4 h-4 text-emerald-500 shrink-0" }
                            }
                            span { class: "font-medium text-foreground truncate", "{p.name}" }
                            if p.shipping_sats > 0 {
                                span { class: "text-[10px] text-muted-foreground",
                                    "(incl. {p.shipping_sats} sats shipping)"
                                }
                            }
                        }
                        span { class: "font-mono font-semibold text-foreground tabular-nums shrink-0",
                            match p.asset {
                                PaymentAsset::BtcSats => format!("{} sats", format_sats_with_separator(p.amount_sats)),
                                PaymentAsset::BchSats => format_bch_auto(p.amount_bch_sats),
                                PaymentAsset::ScrupleGrains => format!("℈ {}", format_scruple_auto(p.amount_grains)),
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
                        class: "px-3 py-1.5 rounded-lg border border-amber-500/50 font-semibold hover:bg-amber-500/20 cursor-pointer",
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
                                    disabled: *payment_processing.read(),
                                    class: "w-full py-2.5 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| {
                                        let items = retry_items.clone();
                                        spawn(async move {
                                            submit_paid_shop_order(
                                                effective_asset,
                                                items,
                                                merchant_payments,
                                                lightning_invoice,
                                                show_invoice_qr,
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
                                    if *payment_processing.read() { "Retrying..." } else { "Retry Sending Order" }
                                }
                            }
                        }
                    }
                }
            }

            // Shared LightningInvoicePanel fallback when QR/external payment is active
            if *show_invoice_qr.read()
                && let Some(ref inv) = *lightning_invoice.read()
                && let Some(ref merch) = active_merchant
            {
                {
                    let expected_sats = merch.amount_sats;
                    let pay_hash = merch.payment_hash.clone().unwrap_or_default();
                    let next_items = active_items.clone();
                    let rail_c = active_rail.clone().unwrap_or_else(|| rail_ids::EXTERNAL_QR.to_string());
                    rsx! {
                        div { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                            p { class: "text-xs font-semibold text-foreground",
                                "Pay {merch.name} ({format_sats_with_separator(expected_sats)} sats)"
                            }
                            LightningInvoicePanel {
                                invoice: inv.clone(),
                                expected_sats: Some(expected_sats),
                                on_paid: move |_| {
                                    let items_c = next_items.clone();
                                    let rail = rail_c.clone();
                                    let ph = pay_hash.clone();
                                    spawn(async move {
                                        let mut updated = merchant_payments.peek().clone();
                                        if cur_idx < updated.len() {
                                            updated[cur_idx].paid = true;
                                            let rec = if ph.len() == 64
                                                && ph.chars().all(|c| c.is_ascii_hexdigit())
                                            {
                                                format!("manual_settled:{ph}")
                                            } else {
                                                "manual_payment".to_string()
                                            };
                                            updated[cur_idx].preimage = Some(rec);
                                            persist_merchant_receipt_db(&updated[cur_idx]).await;
                                            merchant_payments.set(updated);
                                        }
                                        show_invoice_qr.set(false);
                                        process_merchant_payments(
                                            cur_idx + 1,
                                            effective_asset,
                                            items_c,
                                            rail,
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
                    let next_items = active_items.clone();
                    let rail_c = active_rail.clone().unwrap_or_else(|| rail_ids::NIP_A3_PAYTO.to_string());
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
                                class: "w-full py-2.5 rounded-xl font-semibold bg-emerald-600 text-white hover:bg-emerald-700 transition cursor-pointer",
                                onclick: move |_| {
                                    let raw = manual_txid.read().trim().to_string();
                                    let proof = if raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
                                        raw.to_ascii_lowercase()
                                    } else {
                                        "manual_payment".to_string()
                                    };
                                    manual_txid.set(String::new());
                                    let items_c = next_items.clone();
                                    let rail = rail_c.clone();
                                    spawn(async move {
                                        let mut updated = merchant_payments.peek().clone();
                                        if bch_idx < updated.len() {
                                            updated[bch_idx].paid = true;
                                            updated[bch_idx].preimage = Some(proof);
                                            updated[bch_idx].payment_medium = Some("bch_onchain".to_string());
                                            persist_merchant_receipt_db(&updated[bch_idx]).await;
                                            merchant_payments.set(updated);
                                        }
                                        show_bch_manual_idx.set(None);
                                        process_merchant_payments(
                                            bch_idx + 1,
                                            effective_asset,
                                            items_c,
                                            rail,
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
                                            form,
                                        )
                                        .await;
                                    });
                                },
                                "I've Sent Bitcoin Cash Payment"
                            }
                        }
                    }
                }
            } else if let Some(xsl_idx) = *show_scruple_manual_idx.read()
                && let Some(merch) = payments_snap.get(xsl_idx).cloned()
                && let Some(ref l1_addr) = merch.scruple_l1_address
            {
                {
                    let next_items = active_items.clone();
                    let rail_c = active_rail.clone().unwrap_or_else(|| rail_ids::NIP_A3_PAYTO.to_string());
                    rsx! {
                        div { class: "rounded-2xl border border-teal-500/40 bg-teal-500/5 p-4 space-y-3 text-xs",
                            p { class: "font-bold text-foreground",
                                "Send ℈ {format_scruple_auto(merch.amount_grains)} to {merch.name}"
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
                                class: "w-full py-2.5 rounded-xl font-semibold bg-teal-600 text-white hover:bg-teal-700 transition cursor-pointer",
                                onclick: move |_| {
                                    let raw = manual_txid.read().trim().to_string();
                                    let proof = if raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
                                        raw.to_ascii_lowercase()
                                    } else {
                                        "manual_payment".to_string()
                                    };
                                    manual_txid.set(String::new());
                                    let items_c = next_items.clone();
                                    let rail = rail_c.clone();
                                    spawn(async move {
                                        let mut updated = merchant_payments.peek().clone();
                                        if xsl_idx < updated.len() {
                                            updated[xsl_idx].paid = true;
                                            updated[xsl_idx].preimage = Some(proof);
                                            updated[xsl_idx].payment_medium = Some("scruple_onchain".to_string());
                                            persist_merchant_receipt_db(&updated[xsl_idx]).await;
                                            merchant_payments.set(updated);
                                        }
                                        show_scruple_manual_idx.set(None);
                                        process_merchant_payments(
                                            xsl_idx + 1,
                                            effective_asset,
                                            items_c,
                                            rail,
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
                                            form,
                                        )
                                        .await;
                                    });
                                },
                                "I've Sent Scruple Payment"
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
                        let chosen = active_rail.clone();
                        let run_items = active_items.clone();
                        let pay_disabled = *payment_processing.read()
                            || ambiguous_payment.read().is_some()
                            || chosen.is_none()
                            || pricing_error.is_some();
                        rsx! {
                            div { class: "grid grid-cols-3 gap-2.5 pt-2",
                                button {
                                    r#type: "button",
                                    class: "py-3 rounded-xl text-xs font-semibold border border-border hover:bg-accent transition cursor-pointer",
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
                                        let Some(rail) = chosen.clone() else { return; };
                                        let items = run_items.clone();
                                        spawn(async move {
                                            process_merchant_payments(
                                                0,
                                                effective_asset,
                                                items,
                                                rail,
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
                                                form,
                                            )
                                            .await;
                                        });
                                    },
                                    if *payment_processing.read() {
                                        "Processing Payment..."
                                    } else if chosen.as_deref() == Some(rail_ids::PAY_LATER) {
                                        "Submit Order (Pay Later)"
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
