//! Exact canonical LEB128 size estimation & deterministic coin selection for Scruple L1.
//!
//! Takes advantage of Scruple's deduplicated `TxAuth` (`1 × 260 B` `TxAuth::SingleSig` per
//! unique input address hash, regardless of how many UTXOs share that address).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{ScrupleError, ScrupleResult};
use crate::onchain::tx::{OutPoint, MAX_TX_IO, MAX_TX_SIZE};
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
    /// Sub-dust remainder (`< dust_floor`) absorbed into `fee_grains` so the confirmation UI
    /// can explicitly disclose when dust was added to the miner fee.
    pub dust_absorbed_grains: u64,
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

/// Output of [`select_max_fitting_coins`] when sweeping a large UTXO set (`> MAX_TX_SIZE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaxFittingSelection {
    pub selection: CoinSelectionResult,
    /// Number of eligible unfrozen UTXOs that did not fit into this single-tx batch.
    pub skipped_utxo_count: usize,
}

/// Filter eligible UTXOs down to economical address groups whose net effective value
/// exceeds their marginal fee cost at `fee_rate` (accounting for 260 B auth deduplication).
fn filter_economical_utxos(
    eligible: Vec<SpendableUtxo>,
    fee_rate: u64,
) -> (Vec<SpendableUtxo>, usize) {
    let same_addr_cost = 5u64.saturating_mul(fee_rate);
    let mut by_addr: BTreeMap<(u8, String), Vec<SpendableUtxo>> = BTreeMap::new();
    for u in eligible {
        by_addr
            .entry((u.addr_version, u.addr_hash_hex.to_ascii_lowercase()))
            .or_default()
            .push(u);
    }
    let mut economical = Vec::new();
    let mut uneconomical_count = 0usize;
    for (_, mut grp) in by_addr {
        grp.sort_by(|a, b| {
            b.amount_grains
                .cmp(&a.amount_grains)
                .then_with(|| a.outpoint.cmp(&b.outpoint))
        });
        let mut positive = Vec::new();
        let mut grp_sum = 0u64;
        for u in grp {
            if u.amount_grains > same_addr_cost {
                grp_sum = grp_sum.saturating_add(u.amount_grains);
                positive.push(u);
            } else {
                uneconomical_count += 1;
            }
        }
        let grp_cost = (SINGLE_SIG_AUTH_BYTES as u64)
            .saturating_mul(fee_rate)
            .saturating_add((positive.len() as u64).saturating_mul(same_addr_cost));
        if !positive.is_empty() && grp_sum > grp_cost {
            economical.extend(positive);
        } else {
            uneconomical_count += positive.len();
        }
    }
    (economical, uneconomical_count)
}

/// Evaluate exact 4-pass fixed-point fee/change sizing for a fixed `selected` UTXO slice.
fn finalize_fixed_point_selection(
    selected: &[SpendableUtxo],
    total_in: u64,
    recipient_amounts: &[u64],
    target_out: u64,
    fee_rate: u64,
    dust: u64,
) -> ScrupleResult<Option<CoinSelectionResult>> {
    let bytes_no_change = estimate_single_sig_tx_bytes(selected, recipient_amounts);
    if bytes_no_change > MAX_TX_SIZE {
        return Err(ScrupleError::InvalidArgument(format!(
            "selected transaction exceeds MAX_TX_SIZE ({MAX_TX_SIZE} bytes)"
        )));
    }
    let fee_no_change = (bytes_no_change as u64).saturating_mul(fee_rate);
    if total_in < target_out.saturating_add(fee_no_change) {
        return Ok(None);
    }

    let leftover = total_in - target_out - fee_no_change;
    if leftover < dust {
        return Ok(Some(CoinSelectionResult {
            selected: selected.to_vec(),
            total_input: total_in,
            total_output: target_out,
            fee_grains: total_in - target_out,
            change_grains: 0,
            dust_absorbed_grains: leftover,
            estimated_bytes: bytes_no_change,
        }));
    }

    // Never drop a >= dust_floor leftover by falling through on output-count or MAX_TX_SIZE
    // overflow — fail closed instead of silently burning user change to miners.
    if recipient_amounts.len() + 1 > MAX_STANDARD_TX_OUTPUTS {
        return Err(ScrupleError::InvalidArgument(format!(
            "cannot safely create change output without exceeding MAX_STANDARD_TX_OUTPUTS ({MAX_STANDARD_TX_OUTPUTS})"
        )));
    }

    // 4-pass fixed-point fee/change convergence so LEB128 varint length of change never shifts final fee short.
    let mut est_change = leftover;
    let mut final_bytes = bytes_no_change;
    let mut final_fee = fee_no_change;
    let mut converged_change = 0u64;
    for _ in 0..4 {
        let mut with_change = recipient_amounts.to_vec();
        with_change.push(est_change);
        let b = estimate_single_sig_tx_bytes(selected, &with_change);
        if b > MAX_TX_SIZE {
            return Err(ScrupleError::InvalidArgument(format!(
                "cannot safely create change output without exceeding MAX_TX_SIZE ({MAX_TX_SIZE} bytes)"
            )));
        }
        let f = (b as u64).saturating_mul(fee_rate);
        let next_change = total_in.saturating_sub(target_out.saturating_add(f));
        final_bytes = b;
        final_fee = f;
        converged_change = next_change;
        if next_change < dust || next_change == est_change {
            break;
        }
        est_change = next_change;
    }

    if converged_change >= dust {
        return Ok(Some(CoinSelectionResult {
            selected: selected.to_vec(),
            total_input: total_in,
            total_output: target_out,
            fee_grains: final_fee,
            change_grains: converged_change,
            dust_absorbed_grains: 0,
            estimated_bytes: final_bytes,
        }));
    }

    // Only reachable when `bytes_with_change <= MAX_TX_SIZE` and adding the change output's
    // marginal fee pushes the remainder strictly below `dust` (bounded sub-dust absorption).
    Ok(Some(CoinSelectionResult {
        selected: selected.to_vec(),
        total_input: total_in,
        total_output: target_out,
        fee_grains: total_in - target_out,
        change_grains: 0,
        dust_absorbed_grains: leftover,
        estimated_bytes: bytes_no_change,
    }))
}

/// Deterministically select mature, unspent, unfrozen UTXOs to fund `recipient_amounts`
/// at `fee_rate_per_byte`, maximizing marginal effective value (`amount - marginal_cost`)
/// to exploit Scruple's 260-byte SQIsign auth deduplication (`P1-4`).
pub fn select_coins(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    recipient_amounts: &[u64],
    fee_rate_per_byte: u64,
    dust_floor: u64,
) -> ScrupleResult<CoinSelectionResult> {
    select_coins_with_control(
        utxos,
        frozen_outpoints,
        None,
        recipient_amounts,
        fee_rate_per_byte,
        dust_floor,
    )
}

/// Coin-control variant of [`select_coins`]. When `selected_outpoints` is `Some(ops)`,
/// spends ONLY those explicit mature unfrozen outpoints; when `None`, performs automatic
/// economical auth-dedup selection.
pub fn select_coins_with_control(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    selected_outpoints: Option<&[String]>,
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

    // Explicit manual coin control path: spend ONLY the requested outpoints.
    if let Some(explicit_ops) = selected_outpoints {
        if explicit_ops.is_empty() {
            return Err(ScrupleError::InvalidArgument(
                "coin control requires at least one selected outpoint".into(),
            ));
        }
        let wanted: BTreeSet<String> = explicit_ops
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let mut chosen = Vec::new();
        let mut seen = BTreeSet::new();
        for u in utxos {
            let k = outpoint_key(&u.outpoint);
            if !wanted.contains(&k) || !seen.insert(k.clone()) {
                continue;
            }
            if frozen_outpoints.contains(&k) {
                return Err(ScrupleError::InvalidArgument(format!(
                    "selected UTXO {k} is frozen; unfreeze it first"
                )));
            }
            if !u.mature || u.spent_in_mempool || u.addr_version != 1 {
                return Err(ScrupleError::InvalidArgument(format!(
                    "selected UTXO {k} is not currently spendable"
                )));
            }
            chosen.push(u.clone());
        }
        if chosen.len() != wanted.len() {
            return Err(ScrupleError::InvalidArgument(
                "one or more selected UTXOs are no longer present in the wallet".into(),
            ));
        }
        if chosen.len() > MAX_TX_IO {
            return Err(ScrupleError::InvalidArgument(format!(
                "selected transaction exceeds MAX_TX_IO ({MAX_TX_IO} inputs)"
            )));
        }
        let total_in: u64 = chosen
            .iter()
            .try_fold(0u64, |acc, u| acc.checked_add(u.amount_grains))
            .ok_or_else(|| ScrupleError::InvalidArgument("input sum overflow".into()))?;
        return match finalize_fixed_point_selection(
            &chosen,
            total_in,
            recipient_amounts,
            target_out,
            fee_rate,
            dust,
        )? {
            Some(res) => Ok(res),
            None => {
                let b = estimate_single_sig_tx_bytes(&chosen, recipient_amounts);
                Err(ScrupleError::InsufficientFunds {
                    available: total_in,
                    required: target_out.saturating_add((b as u64).saturating_mul(fee_rate)),
                })
            }
        };
    }

    let eligible: Vec<SpendableUtxo> = utxos
        .iter()
        .filter(|u| {
            u.mature
                && !u.spent_in_mempool
                && u.addr_version == 1
                && !frozen_outpoints.contains(&outpoint_key(&u.outpoint))
        })
        .cloned()
        .collect();

    let total_available: u64 = eligible
        .iter()
        .fold(0u64, |acc, u| acc.saturating_add(u.amount_grains));
    let (mut remaining, uneconomical_count) = filter_economical_utxos(eligible, fee_rate);
    if remaining.is_empty() {
        let min_fee = (SINGLE_SIG_AUTH_BYTES as u64 + 64).saturating_mul(fee_rate);
        if uneconomical_count > 0 {
            return Err(ScrupleError::InsufficientFunds {
                available: 0,
                required: target_out.saturating_add(min_fee),
            });
        }
        return Err(ScrupleError::InsufficientFunds {
            available: total_available,
            required: target_out.saturating_add(min_fee),
        });
    }

    let new_addr_cost = ((SINGLE_SIG_AUTH_BYTES + 5) as u64).saturating_mul(fee_rate);
    let same_addr_cost = 5u64.saturating_mul(fee_rate);
    let mut selected_addrs: BTreeSet<(u8, String)> = BTreeSet::new();
    let mut selected = Vec::new();
    let mut total_in = 0u64;

    // Greedy selection maximizing marginal effective value (`amount - marginal_cost`),
    // preferring co-located UTXOs sharing an already-selected address to save 260 B per signer!
    while !remaining.is_empty() {
        if selected.len() >= MAX_TX_IO {
            return Err(ScrupleError::InvalidArgument(format!(
                "selected transaction exceeds MAX_TX_IO ({MAX_TX_IO} inputs)"
            )));
        }
        let best_idx = remaining
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| {
                let key_a = (a.addr_version, a.addr_hash_hex.to_ascii_lowercase());
                let key_b = (b.addr_version, b.addr_hash_hex.to_ascii_lowercase());
                let cost_a = if selected_addrs.contains(&key_a) {
                    same_addr_cost
                } else {
                    new_addr_cost
                };
                let cost_b = if selected_addrs.contains(&key_b) {
                    same_addr_cost
                } else {
                    new_addr_cost
                };
                let eff_a = (a.amount_grains as i128) - (cost_a as i128);
                let eff_b = (b.amount_grains as i128) - (cost_b as i128);
                eff_a
                    .cmp(&eff_b)
                    .then_with(|| a.amount_grains.cmp(&b.amount_grains))
                    .then_with(|| b.outpoint.cmp(&a.outpoint))
            })
            .map(|(i, _)| i)
            .unwrap();

        let utxo = remaining.swap_remove(best_idx);
        selected_addrs.insert((utxo.addr_version, utxo.addr_hash_hex.to_ascii_lowercase()));
        total_in = total_in
            .checked_add(utxo.amount_grains)
            .ok_or_else(|| ScrupleError::InvalidArgument("input sum overflow".into()))?;
        selected.push(utxo);

        if let Some(res) = finalize_fixed_point_selection(
            &selected,
            total_in,
            recipient_amounts,
            target_out,
            fee_rate,
            dust,
        )? {
            return Ok(res);
        }
    }

    let min_fee = (SINGLE_SIG_AUTH_BYTES as u64 + 64).saturating_mul(fee_rate);
    Err(ScrupleError::InsufficientFunds {
        available: total_available,
        required: target_out.saturating_add(min_fee),
    })
}

/// Sweep every economical mature, unfrozen UTXO into a single recipient output (no change).
pub fn select_coins_send_max(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    fee_rate_per_byte: u64,
    dust_floor: u64,
) -> ScrupleResult<CoinSelectionResult> {
    let fee_rate = fee_rate_per_byte.max(MIN_RELAY_FEE_PER_BYTE);
    let dust = dust_floor.max(L1_DUST_FLOOR_GRAINS);

    let eligible: Vec<SpendableUtxo> = utxos
        .iter()
        .filter(|u| {
            u.mature
                && !u.spent_in_mempool
                && u.addr_version == 1
                && !frozen_outpoints.contains(&outpoint_key(&u.outpoint))
        })
        .cloned()
        .collect();
    let (mut economical, _) = filter_economical_utxos(eligible, fee_rate);
    economical.sort_by(|a, b| {
        b.amount_grains
            .cmp(&a.amount_grains)
            .then_with(|| a.outpoint.cmp(&b.outpoint))
    });
    if economical.is_empty() {
        return Err(ScrupleError::InsufficientFunds {
            available: 0,
            required: dust,
        });
    }

    if economical.len() > MAX_TX_IO {
        return Err(ScrupleError::InvalidArgument(format!(
            "send-max transaction exceeds MAX_TX_IO ({MAX_TX_IO} inputs)"
        )));
    }

    let total_in: u64 = economical
        .iter()
        .fold(0u64, |acc, u| acc.saturating_add(u.amount_grains));
    let mut est_sendable = total_in;
    let mut final_bytes = 0usize;
    let mut final_sendable = 0u64;
    for _ in 0..4 {
        let b = estimate_single_sig_tx_bytes(&economical, &[est_sendable]);
        if b > MAX_TX_SIZE {
            return Err(ScrupleError::InvalidArgument(format!(
                "send-max transaction exceeds MAX_TX_SIZE ({MAX_TX_SIZE} bytes)"
            )));
        }
        let fee = (b as u64).saturating_mul(fee_rate);
        let sendable = total_in.saturating_sub(fee);
        if sendable < dust {
            return Err(ScrupleError::InsufficientFunds {
                available: total_in,
                required: dust.saturating_add(fee),
            });
        }
        final_bytes = b;
        final_sendable = sendable;
        if sendable == est_sendable {
            break;
        }
        est_sendable = sendable;
    }

    Ok(CoinSelectionResult {
        selected: economical,
        total_input: total_in,
        total_output: final_sendable,
        fee_grains: total_in - final_sendable,
        change_grains: 0,
        dust_absorbed_grains: 0,
        estimated_bytes: final_bytes,
    })
}

/// Select the maximum economical subset of unfrozen mature UTXOs that fits strictly inside
/// `MAX_TX_SIZE` (`100,000` B) and `MAX_TX_IO` (`1,024`) for a single-transaction partial
/// Send Max sweep (`--fit-max`, `P1-4`).
pub fn select_max_fitting_coins(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    fee_rate_per_byte: u64,
    dust_floor: u64,
) -> ScrupleResult<MaxFittingSelection> {
    let fee_rate = fee_rate_per_byte.max(MIN_RELAY_FEE_PER_BYTE);
    let dust = dust_floor.max(L1_DUST_FLOOR_GRAINS);
    let same_addr_cost = 5u64.saturating_mul(fee_rate);

    let eligible: Vec<SpendableUtxo> = utxos
        .iter()
        .filter(|u| {
            u.mature
                && !u.spent_in_mempool
                && u.addr_version == 1
                && !frozen_outpoints.contains(&outpoint_key(&u.outpoint))
        })
        .cloned()
        .collect();
    let total_eligible = eligible.len();
    if total_eligible == 0 {
        return Err(ScrupleError::InsufficientFunds {
            available: 0,
            required: dust,
        });
    }

    let mut by_addr: BTreeMap<(u8, String), Vec<SpendableUtxo>> = BTreeMap::new();
    for u in eligible {
        by_addr
            .entry((u.addr_version, u.addr_hash_hex.to_ascii_lowercase()))
            .or_default()
            .push(u);
    }

    let mut groups: Vec<(u64, Vec<SpendableUtxo>)> = Vec::new();
    for (_, mut grp) in by_addr {
        grp.sort_by(|a, b| {
            b.amount_grains
                .cmp(&a.amount_grains)
                .then_with(|| a.outpoint.cmp(&b.outpoint))
        });
        let mut pos = Vec::new();
        let mut sum = 0u64;
        for u in grp {
            if u.amount_grains > same_addr_cost {
                sum = sum.saturating_add(u.amount_grains);
                pos.push(u);
            }
        }
        let grp_cost = (SINGLE_SIG_AUTH_BYTES as u64)
            .saturating_mul(fee_rate)
            .saturating_add((pos.len() as u64).saturating_mul(same_addr_cost));
        if !pos.is_empty() && sum > grp_cost {
            groups.push((sum - grp_cost, pos));
        }
    }
    if groups.is_empty() {
        return Err(ScrupleError::InsufficientFunds {
            available: 0,
            required: dust,
        });
    }
    groups.sort_by_key(|(net, _)| std::cmp::Reverse(*net));

    let mut picked: Vec<SpendableUtxo> = Vec::new();
    let mut unique_addrs: BTreeSet<(u8, String)> = BTreeSet::new();
    let mut est_bytes: usize = 55;
    for (_, grp) in groups {
        for u in grp {
            if picked.len() >= MAX_TX_IO {
                break;
            }
            let key = (u.addr_version, u.addr_hash_hex.to_ascii_lowercase());
            let is_new = !unique_addrs.contains(&key);
            let delta = outpoint_wire_len(&u.outpoint) + if is_new { SINGLE_SIG_AUTH_BYTES } else { 0 };
            if est_bytes + delta > MAX_TX_SIZE {
                if is_new {
                    break;
                } else {
                    continue;
                }
            }
            if is_new {
                unique_addrs.insert(key);
            }
            est_bytes += delta;
            picked.push(u);
        }
    }

    while !picked.is_empty() {
        let total_in: u64 = picked
            .iter()
            .fold(0u64, |acc, u| acc.saturating_add(u.amount_grains));
        let bytes = estimate_single_sig_tx_bytes(&picked, &[total_in]);
        if bytes > MAX_TX_SIZE {
            picked.pop();
            continue;
        }
        let mut est_sendable = total_in;
        let mut final_bytes = bytes;
        let mut final_sendable = 0u64;
        for _ in 0..4 {
            let b = estimate_single_sig_tx_bytes(&picked, &[est_sendable]);
            let fee = (b as u64).saturating_mul(fee_rate);
            let s = total_in.saturating_sub(fee);
            final_bytes = b;
            final_sendable = s;
            if s == est_sendable {
                break;
            }
            est_sendable = s;
        }
        if final_bytes <= MAX_TX_SIZE && final_sendable >= dust {
            let skipped = total_eligible.saturating_sub(picked.len());
            return Ok(MaxFittingSelection {
                selection: CoinSelectionResult {
                    selected: picked,
                    total_input: total_in,
                    total_output: final_sendable,
                    fee_grains: total_in - final_sendable,
                    change_grains: 0,
                    dust_absorbed_grains: 0,
                    estimated_bytes: final_bytes,
                },
                skipped_utxo_count: skipped,
            });
        }
        picked.pop();
    }

    Err(ScrupleError::InsufficientFunds {
        available: 0,
        required: dust,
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

    #[test]
    fn auth_dedup_prefers_colocated_utxos() {
        // Address A has 100_000 + 49_900; Address B has 50_000.
        // At fee_rate = 10 gr/B, picking B as 2nd input costs 265*10 = 2_650 gr extra (eff = 47_350),
        // while picking A's co-located 49_900 costs only 5*10 = 50 gr extra (eff = 49_850)!
        let addr_a = "11".repeat(32);
        let addr_b = "22".repeat(32);
        let u_a1 = mk_utxo(10, 100_000, &addr_a);
        let u_a2 = mk_utxo(11, 49_900, &addr_a);
        let u_b = mk_utxo(12, 50_000, &addr_b);

        let sel = select_coins(&[u_a1, u_a2, u_b], &BTreeSet::new(), &[130_000], 10, 5_000).unwrap();
        assert_eq!(sel.selected.len(), 2);
        assert!(
            sel.selected.iter().all(|u| u.addr_hash_hex == addr_a),
            "auth-dedup must prefer co-located UTXO on already-signed address A"
        );
    }

    #[test]
    fn select_max_fitting_coins_sweeps_over_400_utxos() {
        // 420 distinct-address UTXOs exceed MAX_TX_SIZE (~375 unique signers max).
        // `select_coins_send_max` fails, while `select_max_fitting_coins` sweeps the largest fitting batch!
        let mut utxos = Vec::new();
        for i in 0..420u32 {
            let mut h = [0u8; 32];
            h[0..4].copy_from_slice(&i.to_le_bytes());
            utxos.push(SpendableUtxo {
                outpoint: OutPoint {
                    height: 100 + i as u64,
                    tx_index: 0,
                    out_index: 0,
                },
                txid: "a".repeat(64),
                addr_version: 1,
                addr_hash_hex: hex::encode(h),
                hd_index: i,
                amount_grains: 50_000 + (i as u64) * 100,
                is_coinbase: false,
                mature: true,
                spent_in_mempool: false,
            });
        }
        assert!(select_coins_send_max(&utxos, &BTreeSet::new(), 1, 5_000).is_err());

        let fit = select_max_fitting_coins(&utxos, &BTreeSet::new(), 1, 5_000).unwrap();
        assert!(fit.selection.selected.len() >= 350);
        assert!(fit.selection.selected.len() < 420);
        assert!(fit.skipped_utxo_count > 0);
        assert_eq!(fit.selection.selected.len() + fit.skipped_utxo_count, 420);
        assert!(fit.selection.estimated_bytes <= MAX_TX_SIZE);
        assert_eq!(fit.selection.change_grains, 0);
        assert_eq!(
            fit.selection.total_output + fit.selection.fee_grains,
            fit.selection.total_input
        );
    }

    #[test]
    fn never_burns_large_change_on_max_tx_size_overflow() {
        // Construct enough distinct-signer UTXOs that `bytes_no_change <= MAX_TX_SIZE`
        // while adding a 35+ byte change output pushes `bytes_with_change > MAX_TX_SIZE`.
        // Each unique signer adds 260B auth + ~4-5B outpoint ~= 265B; ~377 unique signers -> ~99,970B.
        let mut utxos = Vec::new();
        for i in 0..377u32 {
            let mut h = [0u8; 32];
            h[0..4].copy_from_slice(&i.to_le_bytes());
            utxos.push(SpendableUtxo {
                outpoint: OutPoint {
                    height: 100 + i as u64,
                    tx_index: 0,
                    out_index: 0,
                },
                txid: "a".repeat(64),
                addr_version: 1,
                addr_hash_hex: hex::encode(h),
                hd_index: i,
                amount_grains: 10_000_000, // 0.1 XSL each; last input creates large leftover
                is_coinbase: false,
                mature: true,
                spent_in_mempool: false,
            });
        }
        // Choose recipient_amounts so bytes_no_change lands right under MAX_TX_SIZE
        // while adding change pushes bytes_with_change > MAX_TX_SIZE.
        let mut recipients = vec![5_000u64; 10];
        let mut base_bytes = estimate_single_sig_tx_bytes(&utxos, &recipients);
        while base_bytes + 36 <= MAX_TX_SIZE {
            recipients.push(5_000);
            base_bytes = estimate_single_sig_tx_bytes(&utxos, &recipients);
        }
        // Adjust utxo count slightly if we overshot MAX_TX_SIZE without change.
        while base_bytes > MAX_TX_SIZE {
            utxos.pop();
            base_bytes = estimate_single_sig_tx_bytes(&utxos, &recipients);
        }
        while base_bytes + 35 <= MAX_TX_SIZE && recipients.len() < MAX_STANDARD_TX_OUTPUTS {
            recipients.push(5_000);
            base_bytes = estimate_single_sig_tx_bytes(&utxos, &recipients);
        }
        let mut with_chg = recipients.clone();
        with_chg.push(5_000_000);
        assert!(base_bytes <= MAX_TX_SIZE);
        assert!(estimate_single_sig_tx_bytes(&utxos, &with_chg) > MAX_TX_SIZE);

        // Require all `utxos` to be selected, leaving a huge 5_000_000 grain leftover.
        let total_in: u64 = utxos.iter().map(|u| u.amount_grains).sum();
        let target_total = total_in - (base_bytes as u64) - 5_000_000;
        let other_sum: u64 = recipients[1..].iter().sum();
        recipients[0] = target_total - other_sum;

        let err = select_coins(&utxos, &BTreeSet::new(), &recipients, 1, 5_000).unwrap_err();
        assert!(
            matches!(err, ScrupleError::InvalidArgument(_)),
            "must fail closed instead of burning 5_000_000 grains of change: {err:?}"
        );
    }

    #[test]
    fn rejects_more_than_64_standard_outputs() {
        let u = mk_utxo(10, 100_000_000, &"11".repeat(32));
        // 65 recipients -> rejected immediately.
        let too_many = vec![5_000u64; MAX_STANDARD_TX_OUTPUTS + 1];
        assert!(select_coins(std::slice::from_ref(&u), &BTreeSet::new(), &too_many, 1, 5_000).is_err());

        // 64 recipients with large leftover requiring a 65th change output -> must fail closed, NOT burn change!
        let max_recips = vec![5_000u64; MAX_STANDARD_TX_OUTPUTS];
        let err = select_coins(&[u], &BTreeSet::new(), &max_recips, 1, 5_000).unwrap_err();
        assert!(matches!(err, ScrupleError::InvalidArgument(_)));
    }

    #[test]
    fn sub_dust_change_reports_dust_absorbed_grains() {
        let u = mk_utxo(10, 100_000, &"11".repeat(32));
        let est = estimate_single_sig_tx_bytes(std::slice::from_ref(&u), &[97_000]);
        let target = 100_000 - (est as u64) - 1_234; // leaves 1,234 grains < 5,000 dust floor
        let sel = select_coins(&[u], &BTreeSet::new(), &[target], 1, 5_000).unwrap();
        assert_eq!(sel.change_grains, 0);
        assert_eq!(sel.dust_absorbed_grains, 1_234);
        assert_eq!(sel.fee_grains, (est as u64) + 1_234);
    }
}
