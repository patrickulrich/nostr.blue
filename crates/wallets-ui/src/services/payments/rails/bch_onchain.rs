//! Bitcoin Cash On-Chain payment rail (`bch_onchain`).

#[cfg(feature = "bch")]
use nostrblue_protocol::CompactSortExt;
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
use nostrblue_protocol::bch_types::{estimate_tx_bytes, BchError, DEFAULT_MIN_FEE_PER_BYTE};
#[cfg(feature = "bch")]
use nostrblue_protocol::bch_tips::{
    format_bch_auto, is_valid_cashaddr, parse_cashaddr_mainnet, BCH_DUST_FLOOR_SATS,
};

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
        let chain_tip = *store.chain_tip().read();
        let frozen_store = store.frozen_outpoints();
        let frozen = frozen_store.read();
        let pending_spent_store = store.pending_spent_outpoints();
        let pending_spent = pending_spent_store.read();
        let utxos_store = store.utxos();
        let utxos = utxos_store.read();

        let recipient_script_len = parse_cashaddr_mainnet(addr)
            .map(|d| d.script_pubkey().len())
            .unwrap_or(25);

        // Estimate exact multi-input fee headroom mirroring `select_coins` eligibility
        // (excluding CashTokens, frozen, pending-spent, and immature coinbase UTXOs;
        // confirmed-first, largest-first).
        let input_estimate = {
            let mut eligible: Vec<(bool, u64)> = utxos
                .iter()
                .filter(|u| {
                    if u.has_cashtokens || !u.is_mature(chain_tip) {
                        return false;
                    }
                    let key = u.outpoint_key();
                    !frozen.contains(&key) && !pending_spent.contains(&key)
                })
                .map(|u| (u.is_confirmed(), u.value_sats))
                .collect();
            eligible.sort_compact_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            let mut acc = 0u64;
            let mut cnt = 0usize;
            for (_, val) in eligible {
                cnt += 1;
                acc = acc.saturating_add(val);
                let bytes = estimate_tx_bytes(cnt, false, &[recipient_script_len], true) as u64;
                if acc >= required.saturating_add(bytes.saturating_mul(fee_rate)) {
                    break;
                }
            }
            cnt.max(1)
        };
        let fee_headroom = (estimate_tx_bytes(
            input_estimate,
            false,
            &[recipient_script_len],
            true,
        ) as u64)
            .saturating_mul(fee_rate);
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
                    "Need ~{}, have {}",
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

#[cfg(all(test, feature = "bch"))]
mod tests {
    use super::*;

    #[test]
    fn insufficient_subtitle_never_duplicates_bch_unit() {
        let msg = format!(
            "Need ~{}, have {}",
            format_bch_auto(5_250),
            format_bch_auto(1_000)
        );
        assert!(!msg.contains("sats BCH"));
        assert!(!msg.contains("BCH BCH"));
        let big = format!(
            "Need ~{}, have {}",
            format_bch_auto(1_000_000),
            format_bch_auto(10_000)
        );
        assert!(!big.contains("BCH BCH"));
    }
}
