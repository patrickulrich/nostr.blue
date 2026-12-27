//! Deterministic Bitcoin Cash coin selection, byte-accurate multi-input fee math,
//! CashTokens quarantine filtering, send-max, and UTXO consolidation.

use std::collections::BTreeSet;

use nostrblue_protocol::bch_tips::BCH_DUST_FLOOR_SATS;
use serde::{Deserialize, Serialize};

use crate::error::{BchError, BchResult};
use crate::hd::BchChain;

/// Default minimum relay fee rate on Bitcoin Cash (`1 sat/byte`).
pub const DEFAULT_MIN_FEE_PER_BYTE: u64 = 1;

/// Hard safety ceiling on fee rate (`50 sat/byte`) to prevent fee calculation bugs.
pub const MAX_SAFE_FEE_PER_BYTE: u64 = 50;

/// Mainnet coinbase maturity depth (`100` blocks).
pub const MAINNET_COINBASE_MATURITY: u64 = 100;

/// Threshold of spendable UTXOs above which the UI suggests 1-click UTXO consolidation.
pub const UTXO_CONSOLIDATION_HINT_THRESHOLD: usize = 25;

/// Maximum inputs batched into a single UTXO consolidation transaction.
pub const MAX_CONSOLIDATION_INPUTS: usize = 100;

/// Conservative P2PKH input byte size (compressed pubkey, worst-case 72-byte DER sig + 0x41).
pub const P2PKH_COMPRESSED_INPUT_BYTES: usize = 149;

/// Conservative P2PKH input byte size (uncompressed 65-byte pubkey for legacy WIF sweeps).
pub const P2PKH_UNCOMPRESSED_INPUT_BYTES: usize = 181;

/// P2PKH output byte size (`8 value + 1 len + 25 script`).
pub const P2PKH_OUTPUT_BYTES: usize = 34;

/// One UTXO tracked by the BCH wallet engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendableUtxo {
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
    /// Block height (`0` for unconfirmed mempool UTXOs).
    pub height: u64,
    #[serde(default)]
    pub is_coinbase: bool,
    /// Defense-in-depth CashTokens quarantine flag (`token_data` OR raw script prefix `0xef`).
    #[serde(default)]
    pub has_cashtokens: bool,
    pub chain: BchChain,
    pub hd_index: u32,
    pub cashaddr: String,
    pub script_pubkey_hex: String,
    pub scripthash: String,
    /// True when materialized locally as synthetic 0-conf HD change before Fulcrum indexes it.
    #[serde(default)]
    pub synthetic_local: bool,
}

impl SpendableUtxo {
    pub fn outpoint_key(&self) -> String {
        outpoint_key(&self.txid, self.vout)
    }

    pub fn is_confirmed(&self) -> bool {
        self.height > 0
    }

    pub fn is_mature(&self, chain_tip: u64) -> bool {
        if !self.is_coinbase {
            return true;
        }
        self.height > 0 && chain_tip.saturating_sub(self.height).saturating_add(1) >= MAINNET_COINBASE_MATURITY
    }
}

/// Canonical outpoint string key `"<txid>:<vout>"`.
pub fn outpoint_key(txid: &str, vout: u32) -> String {
    format!("{}:{vout}", txid.trim().to_ascii_lowercase())
}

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

/// Compute exact conservative serialized transaction size in bytes.
pub fn estimate_tx_bytes(
    input_count: usize,
    uncompressed_inputs: bool,
    output_script_lens: &[usize],
    has_p2pkh_change: bool,
) -> usize {
    let out_count = output_script_lens.len() + usize::from(has_p2pkh_change);
    let overhead = 4 // version
        + compact_size_len(input_count)
        + compact_size_len(out_count)
        + 4; // locktime
    let per_input = if uncompressed_inputs {
        P2PKH_UNCOMPRESSED_INPUT_BYTES
    } else {
        P2PKH_COMPRESSED_INPUT_BYTES
    };
    let inputs_bytes = input_count.saturating_mul(per_input);
    let mut outputs_bytes = 0usize;
    for &slen in output_script_lens {
        outputs_bytes = outputs_bytes.saturating_add(8 + compact_size_len(slen) + slen);
    }
    if has_p2pkh_change {
        outputs_bytes = outputs_bytes.saturating_add(P2PKH_OUTPUT_BYTES);
    }
    overhead + inputs_bytes + outputs_bytes
}

fn compact_size_len(n: usize) -> usize {
    if n < 0xfd {
        1
    } else if n <= 0xffff {
        3
    } else {
        5
    }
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
    let available: u64 = eligible.iter().map(|u| u.value_sats).sum();

    let mut selected = Vec::new();
    let mut total_in: u64 = 0;

    for utxo in eligible {
        selected.push(utxo.clone());
        total_in = total_in.saturating_add(utxo.value_sats);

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
    let total_in: u64 = eligible.iter().map(|u| u.value_sats).sum();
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

    let total_in: u64 = eligible.iter().map(|u| u.value_sats).sum();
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
}
