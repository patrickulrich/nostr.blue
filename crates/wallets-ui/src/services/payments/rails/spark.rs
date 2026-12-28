//! Self-custodial Spark Bitcoin Lightning payment rail (`rail_ids::SPARK`).
//!
//! Strictly validates every BOLT11 invoice via `validate_bolt11_for_target`,
//! forces `prefer_spark: false` inside `nostrblue-spark::pay_bolt11_verified`
//! so NIP-57 zap preimages and merchant receipts always route cleanly over
//! Lightning, and preserves strict 3-state `Paid` / `Ambiguous` / `Failed`
//! semantics so ambiguous timeouts never trigger double-spends.

use dioxus::prelude::ReadableExt;
use nostrblue_protocol::nip99_commerce::format_int_commas;
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentRailSpec};
use nostrblue_spark::SparkPayOutcome;

use crate::services::payments::asset::AssetAmount;
use crate::services::payments::coordinator::{
    AvailableRailOption, CoordinatorPayOutcome, PaymentTarget, RailReadiness,
};
use crate::services::payments::rails::lightning::{
    has_lightning_route, validate_bolt11_for_target,
};
use crate::stores::spark::{self, SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET};

/// Evaluate readiness of the Spark Bitcoin Lightning rail for `target`.
pub fn evaluate_spark(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    if !has_lightning_route(target) {
        return None;
    }

    let store = SPARK_WALLET.resolve();
    let status = store.status().read().clone();
    let balance_sats = *store.balance_sats().read();

    let readiness = if !spark::has_effective_api_key() {
        RailReadiness::NeedsSetup {
            action_label: "API Key".to_string(),
            subtitle: "Add a Breez API key in /wallet → Bitcoin → Spark Settings".to_string(),
        }
    } else if !spark::has_active_spark_key() {
        RailReadiness::NeedsSetup {
            action_label: "Set Up Spark".to_string(),
            subtitle: "Create a 24-word Funding Key or import a key in /wallet".to_string(),
        }
    } else if !spark::check_terms_accepted() {
        RailReadiness::NeedsSetup {
            action_label: "Open Spark".to_string(),
            subtitle: "Accept wallet terms in /wallet to activate".to_string(),
        }
    } else {
        match status {
            SparkWalletStatus::Ready => {
                if balance_sats < target.amount_sats {
                    RailReadiness::InsufficientBalance {
                        balance: AssetAmount::sats(balance_sats),
                        required: AssetAmount::sats(target.amount_sats),
                        subtitle: format!("Spark balance: {} sats", format_int_commas(balance_sats)),
                    }
                } else {
                    RailReadiness::Ready {
                        balance: Some(AssetAmount::sats(balance_sats)),
                        subtitle: "Instant self-custodial Spark Lightning payment".to_string(),
                    }
                }
            }
            SparkWalletStatus::Loading => RailReadiness::NeedsSetup {
                action_label: "Syncing…".to_string(),
                subtitle: "Spark wallet is syncing…".to_string(),
            },
            SparkWalletStatus::Error(err) => RailReadiness::NeedsSetup {
                action_label: "Reconnect".to_string(),
                subtitle: err,
            },
            SparkWalletStatus::NeedsKey => RailReadiness::NeedsSetup {
                action_label: "Set Up Spark".to_string(),
                subtitle: "Configure your recovery phrase in /wallet".to_string(),
            },
            SparkWalletStatus::NeedsApiKey => RailReadiness::NeedsSetup {
                action_label: "API Key".to_string(),
                subtitle: "Configure a Breez API key in /wallet → Bitcoin → Spark Settings".to_string(),
            },
            SparkWalletStatus::Uninitialized => RailReadiness::Ready {
                balance: None,
                subtitle: "Self-custodial Spark Lightning (connects automatically)".to_string(),
            },
        }
    };

    Some(AvailableRailOption {
        rail_id: spec.id.to_string(),
        label: spec.label.to_string(),
        short_label: spec.short_label.to_string(),
        readiness,
        selected_mint: None,
    })
}

/// Execute a verified BOLT11 payment via Spark Lightning.
///
/// Lazily initializes the Spark engine if the active account already has a key,
/// API key, and accepted terms. Never auto-retries on `Ambiguous`.
pub async fn pay_spark(target: &PaymentTarget) -> CoordinatorPayOutcome {
    let rail_id = rail_ids::SPARK;
    let Some(invoice) = target.bolt11.as_deref() else {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "No Lightning invoice available for Spark payment.".to_string(),
        };
    };
    if let Err(err) = validate_bolt11_for_target(invoice, target) {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: err,
        };
    }

    if !spark::is_wallet_ready() {
        if !spark::has_effective_api_key() {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Spark API key is not configured.".to_string(),
            };
        }
        if !spark::has_active_spark_key() {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Spark wallet key is not configured. Open /wallet first.".to_string(),
            };
        }
        if !spark::check_terms_accepted() {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: "Accept Spark wallet terms in /wallet first.".to_string(),
            };
        }
        if let Err(e) = spark::init_wallet().await {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: format!("Could not connect Spark wallet: {e}"),
            };
        }
    }

    match spark::pay_bolt11_verified(invoice, None, None).await {
        SparkPayOutcome::Paid {
            preimage, fee_sats, ..
        } => CoordinatorPayOutcome::Paid {
            rail_id: rail_id.to_string(),
            proof_medium: "lightning".to_string(),
            proof: preimage
                .filter(|p| p.len() == 64 && p.chars().all(|c| c.is_ascii_hexdigit()))
                .unwrap_or_else(|| "manual_payment".to_string()),
            reference: None,
            fee: Some(AssetAmount::sats(fee_sats)),
        },
        SparkPayOutcome::Ambiguous { reason, .. } => CoordinatorPayOutcome::Ambiguous {
            rail_id: rail_id.to_string(),
            reason,
        },
        SparkPayOutcome::Failed {
            before_send,
            reason,
        } => CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: before_send,
            reason,
        },
    }
}
