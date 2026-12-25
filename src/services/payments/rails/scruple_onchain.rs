//! Scruple On-Chain L1 payment rail (`scruple_onchain`).

use crate::services::payments::coordinator::{
    AvailableRailOption, CoordinatorPayOutcome, PaymentTarget,
};
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentRailSpec};

#[cfg(feature = "scruple")]
use crate::services::payments::asset::AssetAmount;
#[cfg(feature = "scruple")]
use crate::services::payments::coordinator::RailReadiness;
#[cfg(feature = "scruple")]
use crate::stores::scruple::{self, ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
#[cfg(feature = "scruple")]
use dioxus::prelude::ReadableExt;
#[cfg(feature = "scruple")]
use nostrblue_protocol::scruple_tips::{format_scruple_auto, is_valid_scruple_l1_address};
#[cfg(feature = "scruple")]
use nostrblue_scruple::L1_DUST_FLOOR_GRAINS;

pub fn evaluate(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    #[cfg(not(feature = "scruple"))]
    {
        let _ = (spec, target);
        None
    }
    #[cfg(feature = "scruple")]
    {
        let required = target.expected_grains();
        if required == 0 {
            return None;
        }
        let addr = target.recipient_scruple_l1_address.as_ref()?;
        if !is_valid_scruple_l1_address(addr) {
            return None;
        }

        let store = SCRUPLE_WALLET.resolve();
        if *store.status().read() != ScrupleWalletStatus::Ready {
            return Some(AvailableRailOption {
                rail_id: spec.id.to_string(),
                label: spec.label.to_string(),
                short_label: spec.short_label.to_string(),
                readiness: RailReadiness::NeedsSetup {
                    action_label: "Open Scruple".to_string(),
                    subtitle: "Initialize your Scruple wallet at /scruplewallet first.".to_string(),
                },
                selected_mint: None,
            });
        }

        if required < L1_DUST_FLOOR_GRAINS {
            return Some(AvailableRailOption {
                rail_id: spec.id.to_string(),
                label: spec.label.to_string(),
                short_label: spec.short_label.to_string(),
                readiness: RailReadiness::Incompatible {
                    reason: format!(
                        "Below L1 dust floor ({}); use Scruple eCash for smaller amounts.",
                        format_scruple_auto(L1_DUST_FLOOR_GRAINS)
                    ),
                },
                selected_mint: None,
            });
        }

        let spendable = *store.onchain_spendable_grains().read();
        // Compute dynamic L1 fee headroom from live fee presets (~380 B typical single-sig tx, min 500 gr).
        let fee_presets = *store.l1_fee_presets().read();
        let fee_headroom = fee_presets.normal.saturating_mul(380).max(500);
        let est_needed = required.saturating_add(fee_headroom);
        let readiness = if spendable >= est_needed {
            RailReadiness::Ready {
                balance: Some(AssetAmount::grains(spendable)),
                subtitle: "Self-custodial L1 SQIsign on-chain payment".to_string(),
            }
        } else {
            RailReadiness::InsufficientBalance {
                balance: AssetAmount::grains(spendable),
                required: AssetAmount::grains(est_needed),
                subtitle: format!(
                    "Need ~{} on L1, have {}",
                    format_scruple_auto(est_needed),
                    format_scruple_auto(spendable)
                ),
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
}

pub async fn pay(target: &PaymentTarget) -> CoordinatorPayOutcome {
    #[cfg(not(feature = "scruple"))]
    {
        let _ = target;
        CoordinatorPayOutcome::Failed {
            rail_id: rail_ids::SCRUPLE_ONCHAIN.to_string(),
            before_publish: true,
            reason: "Scruple On-Chain L1 wallet is not enabled in this build.".to_string(),
        }
    }
    #[cfg(feature = "scruple")]
    {
        let grains = target.expected_grains();
        if grains < L1_DUST_FLOOR_GRAINS {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::SCRUPLE_ONCHAIN.to_string(),
                before_publish: true,
                reason: format!(
                    "L1 payment amount must be at least {} grains.",
                    L1_DUST_FLOOR_GRAINS
                ),
            };
        }
        let Some(ref addr) = target.recipient_scruple_l1_address else {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::SCRUPLE_ONCHAIN.to_string(),
                before_publish: true,
                reason: "Missing recipient Scruple L1 address.".to_string(),
            };
        };
        if !scruple::is_wallet_ready() {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::SCRUPLE_ONCHAIN.to_string(),
                before_publish: true,
                reason: "Scruple wallet is not initialized yet.".to_string(),
            };
        }

        match scruple::send_l1_with_options(addr, grains, None, true).await {
            Ok(sent) => CoordinatorPayOutcome::Paid {
                rail_id: rail_ids::SCRUPLE_ONCHAIN.to_string(),
                proof_medium: "scruple_onchain".to_string(),
                proof: sent.txid,
                reference: Some(addr.clone()),
                fee: Some(AssetAmount::grains(sent.fee_grains)),
            },
            Err(reason) => CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::SCRUPLE_ONCHAIN.to_string(),
                before_publish: true,
                reason,
            },
        }
    }
}
