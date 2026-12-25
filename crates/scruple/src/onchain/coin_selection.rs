//! Exact canonical LEB128 size estimation & deterministic coin selection for Scruple L1.
//!
//! Takes advantage of Scruple's deduplicated `TxAuth` (`1 × 260 B` `TxAuth::SingleSig` per
//! unique input address hash, regardless of how many UTXOs share that address).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::{ScrupleError, ScrupleResult};
use crate::onchain::tx::{OutPoint, MAX_TX_SIZE};
use crate::{L1_DUST_FLOOR_GRAINS, MIN_RELAY_FEE_PER_BYTE};

/// Fixed wire size of a `TxAuth::SingleSig` entry: `1 B tag + 83 B pk + 176 B sig = 260 B`.
pub const SINGLE_SIG_AUTH_BYTES: usize = 260;

/// Maximum standard outputs per transaction (matches Scruple consensus/mempool policy).
pub const MAX_STANDARD_TX_OUTPUTS: usize = 64;

/// Unspent L1 output tracked by the wallet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendableUtxo {
    pub outpoint: OutPoint,
    pub txid: String,
    pub addr_version: u8,
    pub addr_hash_hex: String,
    pub hd_index: u32,
    pub amount_grains: u64,
    pub is_coinbase: bool,
    pub mature: bool,
    pub spent_in_mempool: bool,
}

/// Output of deterministic coin selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoinSelectionResult {
    pub selected: Vec<SpendableUtxo>,
    pub total_input: u64,
    pub total_output: u64,
    pub fee_grains: u64,
    pub change_grains: u64,
    pub estimated_bytes: usize,
}

/// Canonical string key `"height:tx_index:out_index"` for freezing/identifying UTXOs.
pub fn outpoint_key(op: &OutPoint) -> String {
    format!("{}:{}:{}", op.height, op.tx_index, op.out_index)
}

/// Canonical unsigned LEB128 varint byte length.
pub fn varint_len(mut v: u64) -> usize {
    let mut len = 1usize;
    while v >= 0x80 {
        v >>= 7;
        len += 1;
    }
    len
}

fn outpoint_wire_len(op: &OutPoint) -> usize {
    varint_len(op.height) + varint_len(op.tx_index as u64) + varint_len(op.out_index as u64)
}

fn output_wire_len(amount: u64) -> usize {
    1 + 32 + varint_len(amount)
}

/// Exact serialized wire byte length of a single-sig Scruple L1 transaction.
pub fn estimate_single_sig_tx_bytes(inputs: &[SpendableUtxo], output_amounts: &[u64]) -> usize {
    let unique_signers: BTreeSet<(u8, String)> = inputs
        .iter()
        .map(|u| (u.addr_version, u.addr_hash_hex.to_ascii_lowercase()))
        .collect();
    let mut bytes = 1; // tx flag (0 = normal)
    bytes += varint_len(inputs.len() as u64);
    for inp in inputs {
        bytes += outpoint_wire_len(&inp.outpoint);
    }
    bytes += varint_len(output_amounts.len() as u64);
    for &amt in output_amounts {
        bytes += output_wire_len(amt);
    }
    bytes += varint_len(unique_signers.len() as u64);
    bytes += unique_signers.len() * SINGLE_SIG_AUTH_BYTES;
    bytes
}

/// Deterministically select mature, unspent, unfrozen UTXOs to fund `recipient_amounts`
/// at `fee_rate_per_byte`, absorbing sub-dust remainders (`< dust_floor`) into the fee.
pub fn select_coins(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    recipient_amounts: &[u64],
    fee_rate_per_byte: u64,
    dust_floor: u64,
) -> ScrupleResult<CoinSelectionResult> {
    let fee_rate = fee_rate_per_byte.max(MIN_RELAY_FEE_PER_BYTE);
    let dust = dust_floor.max(L1_DUST_FLOOR_GRAINS);

    if recipient_amounts.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "transaction requires at least one recipient output".into(),
        ));
    }
    if recipient_amounts.len() > MAX_STANDARD_TX_OUTPUTS {
        return Err(ScrupleError::InvalidArgument(format!(
            "recipient count {} exceeds MAX_STANDARD_TX_OUTPUTS ({MAX_STANDARD_TX_OUTPUTS})",
            recipient_amounts.len()
        )));
    }

    let mut target_out = 0u64;
    for &amt in recipient_amounts {
        if amt < dust {
            return Err(ScrupleError::DustOutput {
                amount: amt,
                dust_floor: dust,
            });
        }
        target_out = target_out
            .checked_add(amt)
            .ok_or_else(|| ScrupleError::InvalidArgument("recipient output sum overflow".into()))?;
    }

    let mut eligible: Vec<SpendableUtxo> = utxos
        .iter()
        .filter(|u| {
            u.mature
                && !u.spent_in_mempool
                && u.addr_version == 1
                && !frozen_outpoints.contains(&outpoint_key(&u.outpoint))
        })
        .cloned()
        .collect();
    eligible.sort_by(|a, b| {
        b.amount_grains
            .cmp(&a.amount_grains)
            .then_with(|| a.outpoint.cmp(&b.outpoint))
    });

    let total_available: u64 = eligible
        .iter()
        .fold(0u64, |acc, u| acc.saturating_add(u.amount_grains));
    let mut selected = Vec::new();
    let mut total_in = 0u64;

    for utxo in eligible {
        total_in = total_in
            .checked_add(utxo.amount_grains)
            .ok_or_else(|| ScrupleError::InvalidArgument("input sum overflow".into()))?;
        selected.push(utxo);

        let bytes_no_change = estimate_single_sig_tx_bytes(&selected, recipient_amounts);
        if bytes_no_change > MAX_TX_SIZE {
            return Err(ScrupleError::InvalidArgument(format!(
                "selected transaction exceeds MAX_TX_SIZE ({MAX_TX_SIZE} bytes)"
            )));
        }
        let fee_no_change = (bytes_no_change as u64).saturating_mul(fee_rate);
        if total_in < target_out.saturating_add(fee_no_change) {
            continue;
        }

        let leftover = total_in - target_out - fee_no_change;
        if leftover < dust {
            return Ok(CoinSelectionResult {
                selected,
                total_input: total_in,
                total_output: target_out,
                fee_grains: total_in - target_out,
                change_grains: 0,
                estimated_bytes: bytes_no_change,
            });
        }

        let mut with_change = recipient_amounts.to_vec();
        with_change.push(leftover);
        let bytes_with_change = estimate_single_sig_tx_bytes(&selected, &with_change);
        let fee_with_change = (bytes_with_change as u64).saturating_mul(fee_rate);
        let change_grains = total_in.saturating_sub(target_out.saturating_add(fee_with_change));
        if bytes_with_change <= MAX_TX_SIZE && change_grains >= dust {
            let mut final_outs = recipient_amounts.to_vec();
            final_outs.push(change_grains);
            let final_bytes = estimate_single_sig_tx_bytes(&selected, &final_outs);
            let final_fee = (final_bytes as u64).saturating_mul(fee_rate);
            let final_change = total_in.saturating_sub(target_out.saturating_add(final_fee));
            if final_bytes <= MAX_TX_SIZE && final_change >= dust {
                return Ok(CoinSelectionResult {
                    selected,
                    total_input: total_in,
                    total_output: target_out,
                    fee_grains: final_fee,
                    change_grains: final_change,
                    estimated_bytes: final_bytes,
                });
            }
        }

        return Ok(CoinSelectionResult {
            selected,
            total_input: total_in,
            total_output: target_out,
            fee_grains: total_in - target_out,
            change_grains: 0,
            estimated_bytes: bytes_no_change,
        });
    }

    let min_fee = (SINGLE_SIG_AUTH_BYTES as u64 + 64).saturating_mul(fee_rate);
    Err(ScrupleError::InsufficientFunds {
        available: total_available,
        required: target_out.saturating_add(min_fee),
    })
}

/// Sweep every mature, unfrozen UTXO into a single recipient output (no change).
pub fn select_coins_send_max(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    fee_rate_per_byte: u64,
    dust_floor: u64,
) -> ScrupleResult<CoinSelectionResult> {
    let fee_rate = fee_rate_per_byte.max(MIN_RELAY_FEE_PER_BYTE);
    let dust = dust_floor.max(L1_DUST_FLOOR_GRAINS);

    let mut eligible: Vec<SpendableUtxo> = utxos
        .iter()
        .filter(|u| {
            u.mature
                && !u.spent_in_mempool
                && u.addr_version == 1
                && !frozen_outpoints.contains(&outpoint_key(&u.outpoint))
        })
        .cloned()
        .collect();
    eligible.sort_by(|a, b| {
        b.amount_grains
            .cmp(&a.amount_grains)
            .then_with(|| a.outpoint.cmp(&b.outpoint))
    });
    if eligible.is_empty() {
        return Err(ScrupleError::InsufficientFunds {
            available: 0,
            required: dust,
        });
    }

    let total_in: u64 = eligible
        .iter()
        .fold(0u64, |acc, u| acc.saturating_add(u.amount_grains));
    let est_bytes = estimate_single_sig_tx_bytes(&eligible, &[total_in]);
    if est_bytes > MAX_TX_SIZE {
        return Err(ScrupleError::InvalidArgument(format!(
            "send-max transaction exceeds MAX_TX_SIZE ({MAX_TX_SIZE} bytes)"
        )));
    }
    let fee = (est_bytes as u64).saturating_mul(fee_rate);
    let sendable = total_in.saturating_sub(fee);
    if sendable < dust {
        return Err(ScrupleError::InsufficientFunds {
            available: total_in,
            required: dust.saturating_add(fee),
        });
    }

    let final_bytes = estimate_single_sig_tx_bytes(&eligible, &[sendable]);
    let final_fee = (final_bytes as u64).saturating_mul(fee_rate);
    let final_sendable = total_in.saturating_sub(final_fee);
    if final_sendable < dust {
        return Err(ScrupleError::InsufficientFunds {
            available: total_in,
            required: dust.saturating_add(final_fee),
        });
    }

    Ok(CoinSelectionResult {
        selected: eligible,
        total_input: total_in,
        total_output: final_sendable,
        fee_grains: total_in - final_sendable,
        change_grains: 0,
        estimated_bytes: final_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_utxo(height: u64, amount_grains: u64, addr_hash: &str) -> SpendableUtxo {
        SpendableUtxo {
            outpoint: OutPoint {
                height,
                tx_index: 0,
                out_index: 0,
            },
            txid: "a".repeat(64),
            addr_version: 1,
            addr_hash_hex: addr_hash.to_string(),
            hd_index: 0,
            amount_grains,
            is_coinbase: false,
            mature: true,
            spent_in_mempool: false,
        }
    }

    #[test]
    fn coin_selection_handles_change_dust_and_frozen_utxos() {
        let u1 = mk_utxo(10, 50_000, &"11".repeat(32));
        let u2 = mk_utxo(11, 200_000, &"22".repeat(32));
        let mut frozen = BTreeSet::new();
        frozen.insert(outpoint_key(&u2.outpoint));

        // Frozen u2 is skipped, so only u1 (50_000) is available -> 100_000 fails.
        assert!(select_coins(&[u1.clone(), u2.clone()], &frozen, &[100_000], 1, 5_000).is_err());

        // Unfrozen -> picks u2 (200_000) for 100_000 with change output.
        let sel = select_coins(&[u1, u2], &BTreeSet::new(), &[100_000], 1, 5_000).unwrap();
        assert_eq!(sel.selected.len(), 1);
        assert_eq!(sel.total_input, 200_000);
        assert_eq!(sel.total_output, 100_000);
        assert!(sel.change_grains >= 5_000);
        assert_eq!(sel.total_output + sel.fee_grains + sel.change_grains, sel.total_input);
    }

    #[test]
    fn send_max_sweeps_all_unfrozen() {
        let u1 = mk_utxo(10, 50_000, &"11".repeat(32));
        let u2 = mk_utxo(11, 50_000, &"11".repeat(32)); // same signer -> deduplicated 260B auth!
        let sel = select_coins_send_max(&[u1, u2], &BTreeSet::new(), 1, 5_000).unwrap();
        assert_eq!(sel.selected.len(), 2);
        assert_eq!(sel.change_grains, 0);
        assert_eq!(sel.total_output + sel.fee_grains, 100_000);
        assert!(sel.estimated_bytes < 350); // deduplicated single 260B auth
    }
}
