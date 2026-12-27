//! Priority-ordered instant Bitcoin Lightning (`BOLT11`) dispatcher shared across
//! Zaps, Split Zaps, Code Bounties, Repo Zap Distribution, Places BTCMap tips,
//! Music/Podcast V4V `lnaddress` splits, and `LightningInvoicePanel`.
//!
//! Strictly respects `SETTINGS.payments.effective_ordered_rails_for_asset(BtcSats)`
//! across Spark, NWC (NIP-47), Cashu → Lightning, and WebLN, and NEVER falls
//! through to a secondary rail after an `Ambiguous` payment outcome.

use dioxus::prelude::ReadableExt;
use nostrblue_protocol::wallet_keys::{find_rail_spec, rail_ids, PaymentAssetKind};

use crate::platform::lightning;
use crate::services::payments::asset::PaymentAsset;
use crate::services::payments::coordinator::{self, CoordinatorPayOutcome, PaymentTarget};
use crate::stores::{nwc_store, settings_store};
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};

/// Strict 3-state outcome (+ `NoReadyRail`) from attempting an instant BOLT11
/// payment across the user's ranked Bitcoin Lightning rails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstantLightningOutcome {
    Paid {
        rail_id: String,
        rail_label: &'static str,
        preimage: Option<String>,
        fee_sats: Option<u64>,
    },
    /// Payment may be in-flight on `rail_id`. Callers MUST NOT auto-retry or
    /// fall back to another rail or QR prompt.
    Ambiguous {
        rail_id: String,
        rail_label: &'static str,
        reason: String,
    },
    /// No instant Lightning rail is enabled and ready (safe to show QR/manual fallback).
    NoReadyRail,
    /// Every ready instant rail definitively failed before or during routing
    /// (safe to show QR/manual fallback).
    AllFailed(Vec<(String, String)>),
}

fn rail_display_label(rail_id: &str) -> &'static str {
    find_rail_spec(rail_id)
        .map(|s| s.short_label)
        .unwrap_or("Lightning")
}

/// Reactive check (`reads` signals) returning `true` if at least one instant
/// BOLT11 rail (`Spark`, `NWC`, `Cashu → Lightning`, or optionally `WebLN`) is
/// enabled and currently ready to pay.
pub fn has_any_ready_instant_rail(allow_webln: bool) -> bool {
    let settings = settings_store::SETTINGS.read().clone();
    let ordered = settings
        .payments
        .effective_ordered_rails_for_asset(PaymentAssetKind::BtcSats, &settings);

    for rail_id in ordered {
        match rail_id.as_str() {
            #[cfg(feature = "spark")]
            rail_ids::SPARK => {
                use crate::stores::spark::{self, SparkWalletStoreStoreExt, SPARK_WALLET};
                let store = SPARK_WALLET.resolve();
                let _ = store.status().read();
                let bal = *store.balance_sats().read();
                if spark::has_effective_api_key()
                    && spark::has_active_spark_key()
                    && spark::check_terms_accepted()
                    && (!spark::is_wallet_ready() || bal > 0)
                {
                    return true;
                }
            }
            rail_ids::NWC => {
                let _status_tick = nwc_store::NWC_STATUS.read();
                if nwc_store::is_connected() {
                    return true;
                }
            }
            #[cfg(feature = "cashu")]
            rail_ids::CASHU_LIGHTNING => {
                if coordinator::total_cashu_balance_sats() > 0 {
                    return true;
                }
            }
            rail_ids::WEBLN if allow_webln && lightning::webln_available() => {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Non-reactive snapshot of ready instant BOLT11 rail IDs in the user's exact
/// configured `spend_priority` order for a payment of `amount_sats`.
pub fn ordered_ready_instant_rails(amount_sats: u64, allow_webln: bool) -> Vec<String> {
    let settings = settings_store::SETTINGS.peek().clone();
    let ordered = settings
        .payments
        .effective_ordered_rails_for_asset(PaymentAssetKind::BtcSats, &settings);

    let mut ready = Vec::new();
    for rail_id in ordered {
        let ok = match rail_id.as_str() {
            #[cfg(feature = "spark")]
            rail_ids::SPARK => {
                use crate::stores::spark::{self, SparkWalletStoreStoreExt, SPARK_WALLET};
                let bal = *SPARK_WALLET.resolve().balance_sats().peek();
                spark::has_effective_api_key()
                    && spark::has_active_spark_key()
                    && spark::check_terms_accepted()
                    && (!spark::is_wallet_ready() || bal >= amount_sats)
            }
            rail_ids::NWC => {
                let bal_sats = (*nwc_store::NWC_BALANCE.peek()).map(|msat| msat / 1000);
                nwc_store::is_connected() && bal_sats.is_none_or(|b| b >= amount_sats)
            }
            #[cfg(feature = "cashu")]
            rail_ids::CASHU_LIGHTNING => coordinator::pick_cashu_mint(amount_sats, &[])
                .is_some_and(|(_, bal)| bal >= amount_sats),
            rail_ids::WEBLN => allow_webln && lightning::webln_available(),
            _ => false,
        };
        if ok {
            ready.push(rail_id);
        }
    }
    ready
}

/// Pay a validated `BOLT11` invoice across the user's ranked instant Bitcoin
/// Lightning rails (`Spark`, `NWC`, `Cashu → Lightning`, optionally `WebLN`).
///
/// - Re-validates the invoice cryptographically against `amount_sats` (mainnet,
///   exact amount, unexpired) before touching any rail.
/// - Immediately halts on `Paid` OR `Ambiguous` (never double-spends).
/// - Falls through to the next ranked instant rail only on definitive `Failed`.
pub async fn pay_bolt11_by_priority(
    invoice: &str,
    amount_sats: u64,
    allow_webln: bool,
) -> InstantLightningOutcome {
    let expectation = match InvoiceExpectation::for_sats(amount_sats) {
        Ok(exp) => exp,
        Err(e) => return InstantLightningOutcome::AllFailed(vec![("validation".into(), e)]),
    };
    if let Err(e) = validate_invoice(invoice, expectation) {
        return InstantLightningOutcome::AllFailed(vec![(
            "validation".into(),
            format!("Refusing to pay invalid invoice: {e}"),
        )]);
    }

    let rails = ordered_ready_instant_rails(amount_sats, allow_webln);
    if rails.is_empty() {
        return InstantLightningOutcome::NoReadyRail;
    }

    let target = PaymentTarget {
        asset: PaymentAsset::BtcSats,
        amount_sats,
        bolt11: Some(invoice.to_string()),
        ..Default::default()
    };

    let mut failures = Vec::new();
    for rail_id in rails {
        let label = rail_display_label(&rail_id);
        match coordinator::pay_via_rail(&rail_id, &target, None).await {
            CoordinatorPayOutcome::Paid { proof, fee, .. } => {
                let preimage = (proof.len() == 64 && proof.chars().all(|c| c.is_ascii_hexdigit()))
                    .then_some(proof);
                let fee_sats = fee.map(|a| a.minor_units);
                return InstantLightningOutcome::Paid {
                    rail_id,
                    rail_label: label,
                    preimage,
                    fee_sats,
                };
            }
            CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                return InstantLightningOutcome::Ambiguous {
                    rail_id,
                    rail_label: label,
                    reason,
                };
            }
            CoordinatorPayOutcome::Failed { reason, .. } => {
                log::warn!("Instant Lightning rail '{rail_id}' failed (safe to try next): {reason}");
                failures.push((label.to_string(), reason));
            }
        }
    }

    InstantLightningOutcome::AllFailed(failures)
}

/// Human-readable short summary of the top ready instant rail (e.g., `"Spark"`, `"NWC"`),
/// useful for dynamic pay button labels.
#[cfg(feature = "places")]
pub fn top_ready_instant_rail_label(amount_sats: u64, allow_webln: bool) -> Option<&'static str> {
    let settings = settings_store::SETTINGS.read().clone();
    let ordered = settings
        .payments
        .effective_ordered_rails_for_asset(PaymentAssetKind::BtcSats, &settings);

    for rail_id in ordered {
        let ok = match rail_id.as_str() {
            #[cfg(feature = "spark")]
            rail_ids::SPARK => {
                use crate::stores::spark::{self, SparkWalletStoreStoreExt, SPARK_WALLET};
                let store = SPARK_WALLET.resolve();
                let _ = store.status().read();
                let bal = *store.balance_sats().read();
                spark::has_effective_api_key()
                    && spark::has_active_spark_key()
                    && spark::check_terms_accepted()
                    && (!spark::is_wallet_ready() || bal >= amount_sats)
            }
            rail_ids::NWC => {
                let _status_tick = nwc_store::NWC_STATUS.read();
                let bal_sats = (*nwc_store::NWC_BALANCE.read()).map(|msat| msat / 1000);
                nwc_store::is_connected() && bal_sats.is_none_or(|b| b >= amount_sats)
            }
            #[cfg(feature = "cashu")]
            rail_ids::CASHU_LIGHTNING => coordinator::pick_cashu_mint(amount_sats, &[])
                .is_some_and(|(_, bal)| bal >= amount_sats),
            rail_ids::WEBLN => allow_webln && lightning::webln_available(),
            _ => false,
        };
        if ok {
            return Some(rail_display_label(&rail_id));
        }
    }
    None
}
