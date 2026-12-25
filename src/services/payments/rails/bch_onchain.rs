//! Bitcoin Cash On-Chain payment rail (`bch_onchain`).

use crate::services::payments::coordinator::{
    AvailableRailOption, CoordinatorPayOutcome, PaymentTarget,
};
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentRailSpec};

#[cfg(feature = "bch")]
use crate::services::payments::asset::AssetAmount;
#[cfg(feature = "bch")]
use crate::services::payments::coordinator::RailReadiness;
#[cfg(feature = "bch")]
use crate::stores::bch::{self, BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET};
#[cfg(feature = "bch")]
use dioxus::prelude::ReadableExt;
#[cfg(feature = "bch")]
use nostrblue_bch::{estimate_tx_bytes, BchError, DEFAULT_MIN_FEE_PER_BYTE};
#[cfg(feature = "bch")]
use nostrblue_protocol::bch_tips::{format_bch_auto, is_valid_cashaddr, BCH_DUST_FLOOR_SATS};

pub fn evaluate(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    #[cfg(not(feature = "bch"))]
    {
        let _ = (spec, target);
        None
    }
    #[cfg(feature = "bch")]
    {
        let required = target.expected_bch_sats();
        if required == 0 {
            return None;
        }
        let addr = target.recipient_bch_address.as_ref()?;
        if !is_valid_cashaddr(addr) {
            return None;
        }

        let store = BCH_WALLET.resolve();
        if *store.status().read() != BchWalletStatus::Ready {
            return Some(AvailableRailOption {
                rail_id: spec.id.to_string(),
                label: spec.label.to_string(),
                short_label: spec.short_label.to_string(),
                readiness: RailReadiness::NeedsSetup {
                    action_label: "Open BCH Wallet".to_string(),
                    subtitle: "Initialize your Bitcoin Cash wallet at /bchwallet first."
                        .to_string(),
                },
                selected_mint: None,
            });
        }

        if required < BCH_DUST_FLOOR_SATS {
            return Some(AvailableRailOption {
                rail_id: spec.id.to_string(),
                label: spec.label.to_string(),
                short_label: spec.short_label.to_string(),
                readiness: RailReadiness::Incompatible {
                    reason: format!(
                        "Below BCH dust floor ({BCH_DUST_FLOOR_SATS} sats)."
                    ),
                },
                selected_mint: None,
            });
        }

        let spendable = *store.spendable_sats().read();
        let fee_rate = (*store.fee_rate_sat_per_byte().read()).max(DEFAULT_MIN_FEE_PER_BYTE);
        let utxos_store = store.utxos();
        let utxos = utxos_store.read();
        // Estimate exact multi-input fee headroom using actual spendable UTXO count (never hardcoded 300 sats!).
        let input_estimate = {
            let mut acc = 0u64;
            let mut cnt = 0usize;
            for u in utxos.iter().filter(|u| !u.has_cashtokens) {
                cnt += 1;
                acc = acc.saturating_add(u.value_sats);
                if acc >= required.saturating_add((cnt as u64) * 150 * fee_rate + 100) {
                    break;
                }
            }
            cnt.max(1)
        };
        let fee_headroom =
            (estimate_tx_bytes(input_estimate, false, &[25], true) as u64).saturating_mul(fee_rate);
        let est_needed = required.saturating_add(fee_headroom);

        let readiness = if spendable >= est_needed {
            RailReadiness::Ready {
                balance: Some(AssetAmount::bch_sats(spendable)),
                subtitle: "Self-custodial Bitcoin Cash on-chain payment (0% platform fee)"
                    .to_string(),
            }
        } else {
            RailReadiness::InsufficientBalance {
                balance: AssetAmount::bch_sats(spendable),
                required: AssetAmount::bch_sats(est_needed),
                subtitle: format!(
                    "Need ~{} BCH, have {}",
                    format_bch_auto(est_needed),
                    format_bch_auto(spendable)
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
    #[cfg(not(feature = "bch"))]
    {
        let _ = target;
        CoordinatorPayOutcome::Failed {
            rail_id: rail_ids::BCH_ONCHAIN.to_string(),
            before_publish: true,
            reason: "Bitcoin Cash wallet is not enabled in this build.".to_string(),
        }
    }
    #[cfg(feature = "bch")]
    {
        let sats = target.expected_bch_sats();
        if sats < BCH_DUST_FLOOR_SATS {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::BCH_ONCHAIN.to_string(),
                before_publish: true,
                reason: format!("BCH payment amount must be at least {BCH_DUST_FLOOR_SATS} sats."),
            };
        }
        let Some(ref addr) = target.recipient_bch_address else {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::BCH_ONCHAIN.to_string(),
                before_publish: true,
                reason: "Missing recipient Bitcoin Cash address.".to_string(),
            };
        };
        if !bch::is_wallet_ready() {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::BCH_ONCHAIN.to_string(),
                before_publish: true,
                reason: "Bitcoin Cash wallet is not initialized yet.".to_string(),
            };
        }

        match bch::send_bch(addr, sats, None, None, None).await {
            Ok(sent) => CoordinatorPayOutcome::Paid {
                rail_id: rail_ids::BCH_ONCHAIN.to_string(),
                proof_medium: "bch".to_string(),
                proof: sent.txid,
                reference: Some(addr.clone()),
                fee: Some(AssetAmount::bch_sats(sent.fee_sats)),
            },
            Err(BchError::BroadcastAmbiguous(reason)) => CoordinatorPayOutcome::Ambiguous {
                rail_id: rail_ids::BCH_ONCHAIN.to_string(),
                reason,
            },
            Err(err) => CoordinatorPayOutcome::Failed {
                rail_id: rail_ids::BCH_ONCHAIN.to_string(),
                before_publish: true,
                reason: err.to_string(),
            },
        }
    }
}
