//! Deterministic Bitcoin Cash coin selection, byte-accurate multi-input fee math,
//! CashTokens quarantine filtering, send-max, and UTXO consolidation.

use std::collections::BTreeSet;

use nostrblue_protocol::bch_tips::BCH_DUST_FLOOR_SATS;
pub use nostrblue_protocol::bch_types::{
    estimate_tx_bytes, outpoint_key, SpendableUtxo, DEFAULT_MIN_FEE_PER_BYTE,
    MAINNET_COINBASE_MATURITY, MAX_CONSOLIDATION_INPUTS, MAX_SAFE_FEE_PER_BYTE,
    P2PKH_COMPRESSED_INPUT_BYTES, P2PKH_OUTPUT_BYTES, P2PKH_UNCOMPRESSED_INPUT_BYTES,
    UTXO_CONSOLIDATION_HINT_THRESHOLD,
};

use crate::error::{BchError, BchResult};
#[cfg(test)]
use crate::hd::BchChain;

/// Output of coin selection ready for transaction construction & signing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoinSelectionResult {
    pub selected: Vec<SpendableUtxo>,
    pub total_input_sats: u64,
    pub send_amount_sats: u64,
    pub fee_sats: u64,
    pub change_sats: u64,
    pub estimated_bytes: usize,
}

/// Filter wallet UTXOs to those safe and eligible to spend right now.
///
/// Strictly excludes:
/// - CashTokens UTXOs (`has_cashtokens == true`)
/// - Immature coinbase UTXOs (`< 100` confirmations)
/// - User-frozen outpoints
/// - Write-ahead `pending_spent_outpoints` locked by an in-flight/unconfirmed spend
pub fn filter_spendable_utxos(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
) -> Vec<SpendableUtxo> {
    let mut eligible: Vec<SpendableUtxo> = utxos
        .iter()
        .filter(|u| {
            if u.has_cashtokens || !u.is_mature(chain_tip) || u.value_sats == 0 {
                return false;
            }
            let key = u.outpoint_key();
            !frozen_outpoints.contains(&key) && !pending_spent_outpoints.contains(&key)
        })
        .cloned()
        .collect();

    // Deterministic ordering: confirmed UTXOs first (minimizes unconfirmed ancestor chains),
    // then largest value first (minimizes input count & fees), tie-broken by outpoint.
    eligible.sort_by(|a, b| {
        b.is_confirmed()
            .cmp(&a.is_confirmed())
            .then_with(|| b.value_sats.cmp(&a.value_sats))
            .then_with(|| a.txid.cmp(&b.txid))
            .then_with(|| a.vout.cmp(&b.vout))
    });
    eligible
}

fn checked_sum_utxos(utxos: &[SpendableUtxo]) -> BchResult<u64> {
    utxos.iter().try_fold(0u64, |acc, u| {
        acc.checked_add(u.value_sats)
            .ok_or_else(|| BchError::InvalidTx("UTXO value sum overflow".into()))
    })
}

/// Deterministic coin selection for an exact target send amount (`>= 546 sats`).
pub fn select_coins(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    target_amount_sats: u64,
    output_script_lens: &[usize],
    fee_rate_sat_per_byte: u64,
) -> BchResult<CoinSelectionResult> {
    if target_amount_sats < BCH_DUST_FLOOR_SATS {
        return Err(BchError::DustOutput {
            amount: target_amount_sats,
            dust_floor: BCH_DUST_FLOOR_SATS,
        });
    }
    let rate = fee_rate_sat_per_byte.clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
    let eligible = filter_spendable_utxos(utxos, frozen_outpoints, pending_spent_outpoints, chain_tip);
    let available = checked_sum_utxos(&eligible)?;

    let mut selected = Vec::new();
    let mut total_in: u64 = 0;

    for utxo in eligible {
        selected.push(utxo.clone());
        total_in = total_in
            .checked_add(utxo.value_sats)
            .ok_or_else(|| BchError::InvalidTx("selected UTXO value sum overflow".into()))?;

        let bytes_with_change = estimate_tx_bytes(selected.len(), false, output_script_lens, true);
        let fee_with_change = (bytes_with_change as u64).saturating_mul(rate);
        let needed_with_change = target_amount_sats
            .saturating_add(fee_with_change)
            .saturating_add(BCH_DUST_FLOOR_SATS);

        if total_in >= needed_with_change {
            let change = total_in - target_amount_sats - fee_with_change;
            validate_fee_ceiling(fee_with_change, bytes_with_change)?;
            return Ok(CoinSelectionResult {
                selected,
                total_input_sats: total_in,
                send_amount_sats: target_amount_sats,
                fee_sats: fee_with_change,
                change_sats: change,
                estimated_bytes: bytes_with_change,
            });
        }

        // Sub-dust remainder: omit change output and absorb remainder into fee if safe.
        let bytes_no_change = estimate_tx_bytes(selected.len(), false, output_script_lens, false);
        let min_fee_no_change = (bytes_no_change as u64).saturating_mul(rate);
        if total_in >= target_amount_sats.saturating_add(min_fee_no_change) {
            let absorbed_fee = total_in - target_amount_sats;
            if absorbed_fee <= (bytes_no_change as u64).saturating_mul(MAX_SAFE_FEE_PER_BYTE) {
                return Ok(CoinSelectionResult {
                    selected,
                    total_input_sats: total_in,
                    send_amount_sats: target_amount_sats,
                    fee_sats: absorbed_fee,
                    change_sats: 0,
                    estimated_bytes: bytes_no_change,
                });
            }
        }
    }

    let min_bytes = estimate_tx_bytes(selected.len().max(1), false, output_script_lens, false);
    let required = target_amount_sats.saturating_add((min_bytes as u64).saturating_mul(rate));
    Err(BchError::InsufficientFunds {
        available,
        required,
    })
}

/// Select all spendable non-token UTXOs for an exact multi-input `Send Max` sweep.
pub fn select_coins_send_max(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    output_script_lens: &[usize],
    fee_rate_sat_per_byte: u64,
) -> BchResult<CoinSelectionResult> {
    let rate = fee_rate_sat_per_byte.clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
    let per_input_fee = (P2PKH_COMPRESSED_INPUT_BYTES as u64).saturating_mul(rate);
    let eligible: Vec<SpendableUtxo> =
        filter_spendable_utxos(utxos, frozen_outpoints, pending_spent_outpoints, chain_tip)
            .into_iter()
            .filter(|u| u.value_sats > per_input_fee)
            .collect();
    if eligible.is_empty() {
        return Err(BchError::InsufficientFunds {
            available: 0,
            required: BCH_DUST_FLOOR_SATS,
        });
    }
    let total_in = checked_sum_utxos(&eligible)?;
    let est_bytes = estimate_tx_bytes(eligible.len(), false, output_script_lens, false);
    let fee = (est_bytes as u64).saturating_mul(rate);
    validate_fee_ceiling(fee, est_bytes)?;
    let send_amount = total_in.saturating_sub(fee);
    if send_amount < BCH_DUST_FLOOR_SATS {
        return Err(BchError::DustOutput {
            amount: send_amount,
            dust_floor: BCH_DUST_FLOOR_SATS,
        });
    }
    Ok(CoinSelectionResult {
        selected: eligible,
        total_input_sats: total_in,
        send_amount_sats: send_amount,
        fee_sats: fee,
        change_sats: 0,
        estimated_bytes: est_bytes,
    })
}

/// Select up to [`MAX_CONSOLIDATION_INPUTS`] (100) smallest spendable UTXOs to merge into
/// one clean HD change output (reducing future tip fees after collecting many micro-tips).
pub fn select_coins_for_consolidation(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    fee_rate_sat_per_byte: u64,
) -> BchResult<CoinSelectionResult> {
    let rate = fee_rate_sat_per_byte.clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
    let per_input_fee = (P2PKH_COMPRESSED_INPUT_BYTES as u64).saturating_mul(rate);
    let mut eligible: Vec<SpendableUtxo> =
        filter_spendable_utxos(utxos, frozen_outpoints, pending_spent_outpoints, chain_tip)
            .into_iter()
            .filter(|u| u.value_sats > per_input_fee)
            .collect();
    if eligible.len() < 2 {
        return Err(BchError::InvalidArgument(
            "At least 2 economical spendable UTXOs are required for consolidation".into(),
        ));
    }
    // Smallest UTXOs first so dust-adjacent micro-tip outputs get cleaned up first.
    eligible.sort_by(|a, b| {
        a.value_sats
            .cmp(&b.value_sats)
            .then_with(|| a.txid.cmp(&b.txid))
            .then_with(|| a.vout.cmp(&b.vout))
    });
    eligible.truncate(MAX_CONSOLIDATION_INPUTS);

    let total_in = checked_sum_utxos(&eligible)?;
    let est_bytes = estimate_tx_bytes(eligible.len(), false, &[25], false);
    let fee = (est_bytes as u64).saturating_mul(rate);
    validate_fee_ceiling(fee, est_bytes)?;
    let output_sats = total_in.saturating_sub(fee);
    if output_sats < BCH_DUST_FLOOR_SATS {
        return Err(BchError::DustOutput {
            amount: output_sats,
            dust_floor: BCH_DUST_FLOOR_SATS,
        });
    }
    Ok(CoinSelectionResult {
        selected: eligible,
        total_input_sats: total_in,
        send_amount_sats: output_sats,
        fee_sats: fee,
        change_sats: 0,
        estimated_bytes: est_bytes,
    })
}

/// Assert post-signing fee stays within safe bounds (`fee <= tx_bytes * MAX_SAFE_FEE_PER_BYTE`).
pub fn validate_fee_ceiling(fee_sats: u64, tx_bytes: usize) -> BchResult<()> {
    let max_fee = (tx_bytes as u64).saturating_mul(MAX_SAFE_FEE_PER_BYTE);
    if fee_sats > max_fee {
        return Err(BchError::FeeCeilingExceeded {
            fee: fee_sats,
            max_fee,
            tx_bytes,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_utxo(idx: u32, sats: u64, height: u64, has_tokens: bool) -> SpendableUtxo {
        SpendableUtxo {
            txid: format!("{idx:064x}"),
            vout: 0,
            value_sats: sats,
            height,
            is_coinbase: false,
            has_cashtokens: has_tokens,
            chain: BchChain::External,
            hd_index: idx,
            cashaddr: "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603".into(),
            script_pubkey_hex: "76a914000000000000000000000000000000000000000088ac".into(),
            scripthash: "00".repeat(32),
            synthetic_local: false,
        }
    }

    #[test]
    fn quarantines_cashtokens_frozen_and_pending_utxos() {
        let token_utxo = mk_utxo(1, 500_000, 880_000, true);
        let frozen_utxo = mk_utxo(2, 500_000, 880_000, false);
        let pending_utxo = mk_utxo(3, 500_000, 880_000, false);
        let clean_utxo = mk_utxo(4, 10_000, 880_000, false);

        let mut frozen = BTreeSet::new();
        frozen.insert(frozen_utxo.outpoint_key());
        let mut pending = BTreeSet::new();
        pending.insert(pending_utxo.outpoint_key());

        let all = vec![token_utxo, frozen_utxo, pending_utxo, clean_utxo.clone()];
        let sel = select_coins(&all, &frozen, &pending, 880_010, 5_000, &[25], 1).unwrap();
        assert_eq!(sel.selected.len(), 1);
        assert_eq!(sel.selected[0].txid, clean_utxo.txid);
        assert!(sel.change_sats >= BCH_DUST_FLOOR_SATS);
        assert_eq!(sel.total_input_sats, sel.send_amount_sats + sel.fee_sats + sel.change_sats);

        // Requesting 20,000 fails because token/frozen/pending are strictly excluded
        assert!(matches!(
            select_coins(&all, &frozen, &pending, 880_010, 20_000, &[25], 1),
            Err(BchError::InsufficientFunds { available: 10_000, .. })
        ));
    }

    #[test]
    fn multi_input_micro_tip_fee_scaling_and_consolidation() {
        // 30 small 1,000-sat micro-tips (total 30,000 sats): fee MUST reflect all inputs (~4,500 sats, not 300!)
        let utxos: Vec<SpendableUtxo> = (0..30).map(|i| mk_utxo(i, 1_000, 880_000, false)).collect();
        let empty = BTreeSet::new();
        let max_sel = select_coins_send_max(&utxos, &empty, &empty, 880_010, &[25], 1).unwrap();
        assert_eq!(max_sel.selected.len(), 30);
        assert!(max_sel.fee_sats >= 4_400, "multi-input fee must scale with input count: {}", max_sel.fee_sats);
        assert_eq!(max_sel.send_amount_sats + max_sel.fee_sats, 30_000);

        let cons = select_coins_for_consolidation(&utxos, &empty, &empty, 880_010, 1).unwrap();
        assert_eq!(cons.selected.len(), 30);
        assert_eq!(cons.send_amount_sats + cons.fee_sats, 30_000);
    }

    #[test]
    fn sub_dust_change_is_absorbed_cleanly() {
        let utxos = vec![mk_utxo(1, 10_500, 880_000, false)];
        let empty = BTreeSet::new();
        // 1-in 1-out is ~193 bytes -> 193 sat fee; remainder after 10,000 is 500 < 546 dust
        let sel = select_coins(&utxos, &empty, &empty, 880_010, 10_000, &[25], 1).unwrap();
        assert_eq!(sel.change_sats, 0);
        assert_eq!(sel.fee_sats, 500);
    }

    #[test]
    fn checked_utxo_sum_rejects_u64_overflow() {
        let utxos = vec![
            mk_utxo(1, u64::MAX - 100, 880_000, false),
            mk_utxo(2, 5_000, 880_000, false),
        ];
        let empty = BTreeSet::new();
        assert!(matches!(
            select_coins(&utxos, &empty, &empty, 880_010, 1_000, &[25], 1),
            Err(BchError::InvalidTx(_))
        ));
        assert!(matches!(
            select_coins_send_max(&utxos, &empty, &empty, 880_010, &[25], 1),
            Err(BchError::InvalidTx(_))
        ));
        assert!(matches!(
            select_coins_for_consolidation(&utxos, &empty, &empty, 880_010, 1),
            Err(BchError::InvalidTx(_))
        ));
    }
}
