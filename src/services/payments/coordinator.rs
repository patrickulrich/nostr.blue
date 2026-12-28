#![cfg_attr(not(any(feature = "marketplace", feature = "mostro")), allow(dead_code))]
//! Unified Multi-Asset, Multi-Rail Wallet Payment Coordinator.
//!
//! Thin orchestrator delegating per-rail evaluation and execution to
//! [`crate::services::payments::rails`]. Powers Marketplace Checkout,
//! Pay-Later Order Settlement, Mostro Hold Invoices, and Zaps across
//! every wallet rail a user has enabled in `/settings/payments`:
//! - Direct Cashu ecash & P2PK (NUT-11/60/61) when Cashu is enabled & merchant accepts ecash
//! - Cashu → Lightning melt (with explicit mint fee reserve preview)
//! - Self-custodial Spark Bitcoin Lightning (`spark`)
//! - Nostr Wallet Connect (NIP-47 `pay_invoice_verified` with `Ambiguous` safety)
//! - WebLN browser extension (`pay_webln_preimage`)
//! - Bring Your Own Lightning (QR / Copy BOLT11 / optional `lightning:` URI handoff)
//! - Scruple SIP-0002 eCash (`scruple_ecash`) & On-Chain L1 (`scruple_onchain`)
//! - Multi-asset NIP-A3 `payto` targets
//! - Pay Later / Request Invoice (Kind-16 Type-1 order)

use crate::services::payments::asset::PaymentAsset;
use crate::services::payments::rails;
use crate::stores::settings_store;
use dioxus::prelude::ReadableExt;
use nostrblue_core::lifecycle::LocalBoxFuture;
pub use nostrblue_core::services::payments::coordinator::{
    default_selected_rail, AvailableRailOption, CoordinatorPayOutcome, PaymentCoordinatorBackend,
    PaymentTarget, RailReadiness,
};
use nostrblue_protocol::wallet_keys::{find_rail_spec, rail_ids};

#[cfg(feature = "cashu")]
#[allow(unused_imports)]
pub use crate::services::payments::rails::cashu::{
    pay_lightning_melt_with_preview, pick_cashu_mint, preview_cashu_melt,
    total_cashu_balance_sats, CashuMeltPreview,
};

/// Root payment coordinator backend registered into `nostrblue-core` at boot
/// so `nostrblue-shared-ui` (`LightningInvoicePanel`) and vertical crates can
/// evaluate and execute payments without statically depending on wallets.
pub struct RootPaymentCoordinatorBackend;

impl PaymentCoordinatorBackend for RootPaymentCoordinatorBackend {
    fn evaluate_available_rails(&self, target: &PaymentTarget) -> Vec<AvailableRailOption> {
        evaluate_available_rails(target)
    }

    fn pay_via_rail(
        &self,
        rail_id: String,
        target: PaymentTarget,
        selected_mint: Option<String>,
    ) -> LocalBoxFuture<'static, CoordinatorPayOutcome> {
        Box::pin(async move { pay_via_rail(&rail_id, &target, selected_mint.as_deref()).await })
    }

    fn spark_instant_ready(&self, min_sats: u64, reactive: bool) -> bool {
        #[cfg(feature = "spark")]
        {
            use crate::stores::spark::{self, SparkWalletStoreStoreExt, SPARK_WALLET};
            let store = SPARK_WALLET.resolve();
            let bal = if reactive {
                let _ = store.status().read();
                *store.balance_sats().read()
            } else {
                *store.balance_sats().peek()
            };
            spark::has_effective_api_key()
                && spark::has_active_spark_key()
                && spark::check_terms_accepted()
                && (!spark::is_wallet_ready() || bal >= min_sats)
        }
        #[cfg(not(feature = "spark"))]
        {
            let _ = (min_sats, reactive);
            false
        }
    }

    fn cashu_lightning_ready(&self, min_sats: u64) -> bool {
        #[cfg(feature = "cashu")]
        {
            if min_sats <= 1 {
                total_cashu_balance_sats() > 0
            } else {
                pick_cashu_mint(min_sats, &[]).is_some_and(|(_, bal)| bal >= min_sats)
            }
        }
        #[cfg(not(feature = "cashu"))]
        {
            let _ = min_sats;
            false
        }
    }

    fn preview_cashu_melt(
        &self,
        mint_url: String,
        bolt11: String,
    ) -> LocalBoxFuture<'static, Result<nostrblue_core::services::payments::coordinator::CashuMeltPreview, String>> {
        Box::pin(async move {
            #[cfg(feature = "cashu")]
            {
                rails::cashu::preview_cashu_melt(&mint_url, &bolt11).await
            }
            #[cfg(not(feature = "cashu"))]
            {
                let _ = (mint_url, bolt11);
                Err("Built-in Cashu wallet is disabled in this build.".to_string())
            }
        })
    }

    fn pay_lightning_melt_with_preview(
        &self,
        target: PaymentTarget,
        preview: nostrblue_core::services::payments::coordinator::CashuMeltPreview,
    ) -> LocalBoxFuture<'static, CoordinatorPayOutcome> {
        Box::pin(async move {
            #[cfg(feature = "cashu")]
            {
                rails::cashu::pay_lightning_melt_with_preview(&target, &preview).await
            }
            #[cfg(not(feature = "cashu"))]
            {
                let _ = (target, preview);
                CoordinatorPayOutcome::Failed {
                    rail_id: rail_ids::CASHU_LIGHTNING.to_string(),
                    before_publish: true,
                    reason: "Built-in Cashu wallet is disabled in this build.".to_string(),
                }
            }
        })
    }
}

/// Evaluate ALL user-enabled payment rails compatible with `target.asset` and
/// recipient routes, returning every selectable option in priority order.
pub fn evaluate_available_rails(target: &PaymentTarget) -> Vec<AvailableRailOption> {
    let settings = settings_store::SETTINGS.read().clone();
    let ordered_ids = settings.payments.effective_ordered_rails(&settings);
    let mut options = Vec::new();

    for id in ordered_ids {
        let Some(spec) = find_rail_spec(&id) else {
            continue;
        };
        let evaluated = match (target.asset, id.as_str()) {
            #[cfg(feature = "cashu")]
            (PaymentAsset::BtcSats, rail_ids::CASHU_DIRECT) => {
                rails::cashu::evaluate_direct(spec, target)
            }
            #[cfg(feature = "cashu")]
            (PaymentAsset::BtcSats, rail_ids::CASHU_LIGHTNING) => {
                rails::cashu::evaluate_lightning_melt(spec, target)
            }
            #[cfg(feature = "spark")]
            (PaymentAsset::BtcSats, rail_ids::SPARK) => rails::spark::evaluate_spark(spec, target),
            (PaymentAsset::BtcSats, rail_ids::NWC) => rails::lightning::evaluate_nwc(spec, target),
            #[cfg(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "spark"
            ))]
            (PaymentAsset::BtcSats, rail_ids::CLINK_DEBIT) => {
                rails::lightning::evaluate_clink_debit(spec, target)
            }
            (PaymentAsset::BtcSats, rail_ids::WEBLN) => {
                rails::lightning::evaluate_webln(spec, target)
            }
            (PaymentAsset::BtcSats, rail_ids::EXTERNAL_QR) => {
                rails::lightning::evaluate_external_qr(spec, target)
            }
            #[cfg(feature = "scruple")]
            (PaymentAsset::ScrupleGrains, rail_ids::SCRUPLE_ECASH) => {
                rails::scruple_ecash::evaluate(spec, target)
            }
            #[cfg(feature = "scruple")]
            (PaymentAsset::ScrupleGrains, rail_ids::SCRUPLE_ONCHAIN) => {
                rails::scruple_onchain::evaluate(spec, target)
            }
            #[cfg(feature = "bch")]
            (PaymentAsset::BchSats, rail_ids::BCH_ONCHAIN) => {
                rails::bch_onchain::evaluate(spec, target)
            }
            (_, rail_ids::NIP_A3_PAYTO) => rails::payto::evaluate(spec, target),
            _ => None,
        };
        if let Some(opt) = evaluated {
            options.push(opt);
        }
    }

    if target.allow_pay_later {
        options.push(rails::pay_later::build_option());
    }

    options
}

/// Execute an instant electronic payment over `rail_id`.
///
/// Validates BOLT11 invoices strictly against `expected_sats` before sending.
/// Never auto-retries on `CoordinatorPayOutcome::Ambiguous`.
#[cfg_attr(not(any(feature = "cashu", feature = "scruple")), allow(unused_variables))]
pub async fn pay_via_rail(
    rail_id: &str,
    target: &PaymentTarget,
    selected_mint: Option<&str>,
) -> CoordinatorPayOutcome {
    use nostrblue_protocol::wallet_keys::PaymentAssetKind;
    // Enforce asset match between selected rail and target asset so a BTC rail
    // can never be dispatched for a Scruple target (or vice versa).
    if let Some(spec) = find_rail_spec(rail_id) {
        let asset_matches = matches!(
            (spec.asset, target.asset),
            (PaymentAssetKind::BtcSats, PaymentAsset::BtcSats)
                | (PaymentAssetKind::ScrupleGrains, PaymentAsset::ScrupleGrains)
                | (PaymentAssetKind::BchSats, PaymentAsset::BchSats)
                | (PaymentAssetKind::MultiAsset, _)
        );
        if !asset_matches {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: format!(
                    "Payment rail '{rail_id}' does not support target asset {:?}.",
                    target.asset
                ),
            };
        }
    }
    // Reject zero-amount payments upfront so no rail ever executes an unverified
    // amountless invoice without explicit opt-in.
    match target.asset {
        PaymentAsset::BtcSats if target.amount_sats == 0 => {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Refusing to execute zero-sat payment.".to_string(),
            };
        }
        PaymentAsset::ScrupleGrains if target.expected_grains() == 0 => {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Refusing to execute zero-grain Scruple payment.".to_string(),
            };
        }
        PaymentAsset::BchSats if target.expected_bch_sats() == 0 => {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Refusing to execute zero-sat Bitcoin Cash payment.".to_string(),
            };
        }
        _ => {}
    }
    match rail_id {
        #[cfg(feature = "spark")]
        rail_ids::SPARK => rails::spark::pay_spark(target).await,
        rail_ids::NWC => rails::lightning::pay_nwc(target).await,
        #[cfg(any(
            feature = "cashu",
            feature = "scruple",
            feature = "bch",
            feature = "spark"
        ))]
        rail_ids::CLINK_DEBIT => rails::lightning::pay_clink_debit(target).await,
        rail_ids::WEBLN => rails::lightning::pay_webln(target).await,
        #[cfg(feature = "cashu")]
        rail_ids::CASHU_DIRECT => rails::cashu::pay_direct(target, selected_mint).await,
        #[cfg(feature = "cashu")]
        rail_ids::CASHU_LIGHTNING => {
            rails::cashu::pay_lightning_melt(target, selected_mint).await
        }
        #[cfg(feature = "scruple")]
        rail_ids::SCRUPLE_ECASH => rails::scruple_ecash::pay(target, selected_mint).await,
        #[cfg(feature = "scruple")]
        rail_ids::SCRUPLE_ONCHAIN => rails::scruple_onchain::pay(target).await,
        #[cfg(feature = "bch")]
        rail_ids::BCH_ONCHAIN => rails::bch_onchain::pay(target).await,
        other => CoordinatorPayOutcome::Failed {
            rail_id: other.to_string(),
            before_publish: true,
            reason: format!("Rail '{other}' requires interactive confirmation."),
        },
    }
}
