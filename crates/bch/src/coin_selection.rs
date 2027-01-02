//! Deterministic Bitcoin Cash coin selection, byte-accurate multi-input fee math,
//! CashTokens quarantine filtering, send-max, and UTXO consolidation.

use std::collections::BTreeSet;

use nostrblue_protocol::bch_tips::{bch_dust_floor_for_script_len, BCH_DUST_FLOOR_SATS};
pub use nostrblue_protocol::bch_types::{
    estimate_tx_bytes, estimate_tx_bytes_with_scheme, outpoint_key, BchSigScheme, SpendableUtxo,
    DEFAULT_MIN_FEE_PER_BYTE, MAINNET_COINBASE_MATURITY, MAX_CONSOLIDATION_INPUTS,
    MAX_SAFE_FEE_PER_BYTE, P2PKH_COMPRESSED_INPUT_BYTES, P2PKH_COMPRESSED_SCHNORR_INPUT_BYTES,
    P2PKH_OUTPUT_BYTES, P2PKH_UNCOMPRESSED_INPUT_BYTES, P2PKH_UNCOMPRESSED_SCHNORR_INPUT_BYTES,
    UTXO_CONSOLIDATION_HINT_THRESHOLD,
};

use crate::error::{BchError, BchResult};
#[cfg(test)]
use crate::hd::BchChain;
use crate::tx::MAX_STANDARD_BCH_TX_BYTES;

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

/// Deterministic coin selection for an exact target send amount, enforcing both the
/// recipient output script's BCH dust floor (`546` P2PKH, `540` P2SH20, `576` P2SH32) and
/// the `100,000`-byte standard relay transaction size cap ([`MAX_STANDARD_BCH_TX_BYTES`]).
///
/// Always pass the exact same [`BchSigScheme`] to coin selection and transaction signing so
/// fee estimates and serialized transaction sizes match identically.
#[allow(clippy::too_many_arguments)]
pub fn select_coins_with_scheme(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    target_amount_sats: u64,
    output_script_lens: &[usize],
    fee_rate_sat_per_byte: u64,
    sig_scheme: BchSigScheme,
) -> BchResult<CoinSelectionResult> {
    let recipient_dust_floor = output_script_lens
        .first()
        .copied()
        .map(bch_dust_floor_for_script_len)
        .unwrap_or(BCH_DUST_FLOOR_SATS);
    if target_amount_sats < recipient_dust_floor {
        return Err(BchError::DustOutput {
            amount: target_amount_sats,
            dust_floor: recipient_dust_floor,
        });
    }
    let min_possible_bytes =
        estimate_tx_bytes_with_scheme(1, false, sig_scheme, output_script_lens, false);
    if min_possible_bytes > MAX_STANDARD_BCH_TX_BYTES {
        return Err(BchError::InvalidTx(format!(
            "transaction outputs require {min_possible_bytes} bytes, exceeding the {MAX_STANDARD_BCH_TX_BYTES}-byte BCH standard relay limit; send in smaller batches"
        )));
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

        let bytes_no_change = estimate_tx_bytes_with_scheme(
            selected.len(),
            false,
            sig_scheme,
            output_script_lens,
            false,
        );
        if bytes_no_change > MAX_STANDARD_BCH_TX_BYTES {
            return Err(BchError::InvalidTx(format!(
                "transaction would exceed {MAX_STANDARD_BCH_TX_BYTES}-byte BCH standard relay limit ({bytes_no_change} bytes across {} inputs); run Consolidate UTXOs first or send a smaller amount",
                selected.len()
            )));
        }

        let bytes_with_change = estimate_tx_bytes_with_scheme(
            selected.len(),
            false,
            sig_scheme,
            output_script_lens,
            true,
        );
        let fee_with_change = (bytes_with_change as u64).saturating_mul(rate);
        let needed_with_change = target_amount_sats
            .saturating_add(fee_with_change)
            .saturating_add(BCH_DUST_FLOOR_SATS);

        if bytes_with_change <= MAX_STANDARD_BCH_TX_BYTES && total_in >= needed_with_change {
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

        // Sub-dust remainder only: omit change output and absorb remainder into fee ONLY when the
        // extra fee above `min_fee_no_change` stays strictly below `BCH_DUST_FLOOR_SATS` (546 sats)
        // AND within the safe fee ceiling. Near the 100 KB standardness limit where adding a change
        // output would exceed `MAX_STANDARD_BCH_TX_BYTES`, never silently burn non-dust change as
        // miner fee — return a clear error guiding UTXO consolidation instead.
        let min_fee_no_change = (bytes_no_change as u64).saturating_mul(rate);
        if total_in >= target_amount_sats.saturating_add(min_fee_no_change) {
            let absorbed_fee = total_in - target_amount_sats;
            let extra_absorbed = absorbed_fee.saturating_sub(min_fee_no_change);
            if extra_absorbed < BCH_DUST_FLOOR_SATS
                && absorbed_fee <= (bytes_no_change as u64).saturating_mul(MAX_SAFE_FEE_PER_BYTE)
            {
                return Ok(CoinSelectionResult {
                    selected,
                    total_input_sats: total_in,
                    send_amount_sats: target_amount_sats,
                    fee_sats: absorbed_fee,
                    change_sats: 0,
                    estimated_bytes: bytes_no_change,
                });
            }
            if bytes_with_change > MAX_STANDARD_BCH_TX_BYTES {
                return Err(BchError::InvalidTx(format!(
                    "transaction with change output would exceed {MAX_STANDARD_BCH_TX_BYTES}-byte BCH standard relay limit ({bytes_with_change} bytes across {} inputs) with {extra_absorbed} sats of non-dust change; run Consolidate UTXOs first or send a smaller amount",
                    selected.len()
                )));
            }
        }
    }

    let min_bytes = estimate_tx_bytes_with_scheme(
        selected.len().max(1),
        false,
        sig_scheme,
        output_script_lens,
        false,
    );
    let mut required = target_amount_sats.saturating_add((min_bytes as u64).saturating_mul(rate));
    if available >= required {
        let with_change_bytes = estimate_tx_bytes_with_scheme(
            selected.len().max(1),
            false,
            sig_scheme,
            output_script_lens,
            true,
        );
        required = required.max(
            target_amount_sats
                .saturating_add((with_change_bytes as u64).saturating_mul(rate))
                .saturating_add(BCH_DUST_FLOOR_SATS),
        );
    }
    Err(BchError::InsufficientFunds {
        available,
        required,
    })
}

/// Deterministic coin selection for an exact target send amount using default ECDSA sizing.
pub fn select_coins(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    target_amount_sats: u64,
    output_script_lens: &[usize],
    fee_rate_sat_per_byte: u64,
) -> BchResult<CoinSelectionResult> {
    select_coins_with_scheme(
        utxos,
        frozen_outpoints,
        pending_spent_outpoints,
        chain_tip,
        target_amount_sats,
        output_script_lens,
        fee_rate_sat_per_byte,
        BchSigScheme::Ecdsa,
    )
}

/// Deterministic coin selection for multi-output transactions with explicit [`BchSigScheme`].
#[allow(clippy::too_many_arguments)]
pub fn select_coins_many_with_scheme(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    recipient_outputs: &[(u64, usize)],
    op_return_script_len: Option<usize>,
    fee_rate_sat_per_byte: u64,
    sig_scheme: BchSigScheme,
) -> BchResult<CoinSelectionResult> {
    if recipient_outputs.is_empty() {
        return Err(BchError::InvalidArgument(
            "send_many requires at least one recipient".into(),
        ));
    }
    let mut out_lens = Vec::with_capacity(
        recipient_outputs.len() + usize::from(op_return_script_len.is_some()),
    );
    let mut total_target: u64 = 0;
    for &(amount_sats, script_len) in recipient_outputs {
        let dust_floor = bch_dust_floor_for_script_len(script_len);
        if amount_sats < dust_floor {
            return Err(BchError::DustOutput {
                amount: amount_sats,
                dust_floor,
            });
        }
        out_lens.push(script_len);
        total_target = total_target
            .checked_add(amount_sats)
            .ok_or_else(|| BchError::InvalidArgument("recipient sum overflow".into()))?;
    }
    if let Some(op_len) = op_return_script_len {
        out_lens.push(op_len);
    }
    select_coins_with_scheme(
        utxos,
        frozen_outpoints,
        pending_spent_outpoints,
        chain_tip,
        total_target,
        &out_lens,
        fee_rate_sat_per_byte,
        sig_scheme,
    )
}

/// Deterministic coin selection for multi-output transactions using default ECDSA sizing.
pub fn select_coins_many(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    recipient_outputs: &[(u64, usize)],
    op_return_script_len: Option<usize>,
    fee_rate_sat_per_byte: u64,
) -> BchResult<CoinSelectionResult> {
    select_coins_many_with_scheme(
        utxos,
        frozen_outpoints,
        pending_spent_outpoints,
        chain_tip,
        recipient_outputs,
        op_return_script_len,
        fee_rate_sat_per_byte,
        BchSigScheme::Ecdsa,
    )
}

/// Select all spendable non-token UTXOs for an exact multi-input `Send Max` sweep with explicit
/// [`BchSigScheme`], enforcing both recipient dust floor and [`MAX_STANDARD_BCH_TX_BYTES`].
pub fn select_coins_send_max_with_scheme(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    output_script_lens: &[usize],
    fee_rate_sat_per_byte: u64,
    sig_scheme: BchSigScheme,
) -> BchResult<CoinSelectionResult> {
    let recipient_dust_floor = output_script_lens
        .first()
        .copied()
        .map(bch_dust_floor_for_script_len)
        .unwrap_or(BCH_DUST_FLOOR_SATS);
    let rate = fee_rate_sat_per_byte.clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
    let per_input_fee = (sig_scheme.p2pkh_input_bytes(false) as u64).saturating_mul(rate);
    let eligible: Vec<SpendableUtxo> =
        filter_spendable_utxos(utxos, frozen_outpoints, pending_spent_outpoints, chain_tip)
            .into_iter()
            .filter(|u| u.value_sats > per_input_fee)
            .collect();
    if eligible.is_empty() {
        return Err(BchError::InsufficientFunds {
            available: 0,
            required: recipient_dust_floor,
        });
    }
    let total_in = checked_sum_utxos(&eligible)?;
    let est_bytes = estimate_tx_bytes_with_scheme(
        eligible.len(),
        false,
        sig_scheme,
        output_script_lens,
        false,
    );
    if est_bytes > MAX_STANDARD_BCH_TX_BYTES {
        return Err(BchError::InvalidTx(format!(
            "Send Max transaction would be {est_bytes} bytes ({} inputs), exceeding the {MAX_STANDARD_BCH_TX_BYTES}-byte BCH standard relay limit; run Consolidate UTXOs first to merge UTXOs in batches of {MAX_CONSOLIDATION_INPUTS}",
            eligible.len()
        )));
    }
    let fee = (est_bytes as u64).saturating_mul(rate);
    validate_fee_ceiling(fee, est_bytes)?;
    let send_amount = total_in.saturating_sub(fee);
    if send_amount < recipient_dust_floor {
        return Err(BchError::DustOutput {
            amount: send_amount,
            dust_floor: recipient_dust_floor,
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

/// Select all spendable non-token UTXOs for an exact multi-input `Send Max` sweep (ECDSA default).
pub fn select_coins_send_max(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    output_script_lens: &[usize],
    fee_rate_sat_per_byte: u64,
) -> BchResult<CoinSelectionResult> {
    select_coins_send_max_with_scheme(
        utxos,
        frozen_outpoints,
        pending_spent_outpoints,
        chain_tip,
        output_script_lens,
        fee_rate_sat_per_byte,
        BchSigScheme::Ecdsa,
    )
}

/// Select up to [`MAX_CONSOLIDATION_INPUTS`] (100) smallest spendable UTXOs with explicit
/// [`BchSigScheme`] to merge into one clean HD change output.
pub fn select_coins_for_consolidation_with_scheme(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    fee_rate_sat_per_byte: u64,
    sig_scheme: BchSigScheme,
) -> BchResult<CoinSelectionResult> {
    let rate = fee_rate_sat_per_byte.clamp(DEFAULT_MIN_FEE_PER_BYTE, MAX_SAFE_FEE_PER_BYTE);
    let per_input_fee = (sig_scheme.p2pkh_input_bytes(false) as u64).saturating_mul(rate);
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
    let est_bytes = estimate_tx_bytes_with_scheme(eligible.len(), false, sig_scheme, &[25], false);
    if est_bytes > MAX_STANDARD_BCH_TX_BYTES {
        return Err(BchError::InvalidTx(format!(
            "consolidation transaction ({est_bytes} bytes) exceeds {MAX_STANDARD_BCH_TX_BYTES}-byte standard relay limit"
        )));
    }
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

/// Select up to [`MAX_CONSOLIDATION_INPUTS`] (100) smallest spendable UTXOs (ECDSA default).
pub fn select_coins_for_consolidation(
    utxos: &[SpendableUtxo],
    frozen_outpoints: &BTreeSet<String>,
    pending_spent_outpoints: &BTreeSet<String>,
    chain_tip: u64,
    fee_rate_sat_per_byte: u64,
) -> BchResult<CoinSelectionResult> {
    select_coins_for_consolidation_with_scheme(
        utxos,
        frozen_outpoints,
        pending_spent_outpoints,
        chain_tip,
        fee_rate_sat_per_byte,
        BchSigScheme::Ecdsa,
    )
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

    #[test]
    fn enforces_per_script_dust_floor_for_p2pkh_p2sh20_and_p2sh32() {
        let utxos = vec![mk_utxo(1, 10_000, 880_000, false)];
        let empty = BTreeSet::new();

        // P2SH32 (`35` bytes) requires >= 576 sats (575 rejected, 576 accepted).
        assert!(matches!(
            select_coins(&utxos, &empty, &empty, 880_010, 575, &[35], 1),
            Err(BchError::DustOutput {
                amount: 575,
                dust_floor: 576
            })
        ));
        assert!(select_coins(&utxos, &empty, &empty, 880_010, 576, &[35], 1).is_ok());

        // P2SH20 (`23` bytes) allows 540 sats and rejects 539 sats.
        assert!(matches!(
            select_coins(&utxos, &empty, &empty, 880_010, 539, &[23], 1),
            Err(BchError::DustOutput {
                amount: 539,
                dust_floor: 540
            })
        ));
        assert!(select_coins(&utxos, &empty, &empty, 880_010, 540, &[23], 1).is_ok());

        // Send Max to P2SH32 (`35` bytes) rejects when net sendable is 575 sats.
        // 1-in 1-out P2SH32 size = 4 + 1 + 1 + 4 + 148 + (8 + 1 + 35) = 202 bytes -> 202 sat fee.
        let tight_p2sh32 = vec![mk_utxo(1, 202 + 575, 880_000, false)];
        assert!(matches!(
            select_coins_send_max(&tight_p2sh32, &empty, &empty, 880_010, &[35], 1),
            Err(BchError::DustOutput {
                amount: 575,
                dust_floor: 576
            })
        ));
        let ok_p2sh32 = vec![mk_utxo(1, 202 + 576, 880_000, false)];
        assert_eq!(
            select_coins_send_max(&ok_p2sh32, &empty, &empty, 880_010, &[35], 1)
                .unwrap()
                .send_amount_sats,
            576
        );

        // Multi-output `select_coins_many` checks every recipient output's own script dust floor.
        assert!(matches!(
            select_coins_many(&utxos, &empty, &empty, 880_010, &[(1_000, 25), (575, 35)], None, 1),
            Err(BchError::DustOutput {
                amount: 575,
                dust_floor: 576
            })
        ));
        let many_ok = select_coins_many(
            &utxos,
            &empty,
            &empty,
            880_010,
            &[(540, 23), (576, 35)],
            None,
            1,
        )
        .unwrap();
        assert_eq!(many_ok.send_amount_sats, 1_116);
    }

    #[test]
    fn enforces_max_standard_tx_bytes_in_select_coins_send_max_and_many() {
        // 700 UTXOs * 149 B > 100,000-byte standard relay limit.
        let utxos: Vec<SpendableUtxo> = (0..700)
            .map(|i| mk_utxo(i, 1_000, 880_000, false))
            .collect();
        let empty = BTreeSet::new();

        let err_max = select_coins_send_max(&utxos, &empty, &empty, 880_010, &[25], 1)
            .expect_err("700-UTXO send_max must reject >100KB tx");
        assert!(matches!(
            err_max,
            BchError::InvalidTx(ref msg) if msg.contains("Consolidate UTXOs")
        ));

        let err_sel = select_coins(&utxos, &empty, &empty, 880_010, 580_000, &[25], 1)
            .expect_err("select_coins requiring ~690 inputs must reject >100KB tx");
        assert!(matches!(
            err_sel,
            BchError::InvalidTx(ref msg) if msg.contains("Consolidate UTXOs")
        ));

        // Excessive recipient count in `select_coins_many` (> 100 KB of outputs alone).
        let big_utxo = vec![mk_utxo(1, 50_000_000, 880_000, false)];
        let many_recipients: Vec<(u64, usize)> = vec![(1_000, 25); 3_000];
        let err_many = select_coins_many(&big_utxo, &empty, &empty, 880_010, &many_recipients, None, 1)
            .expect_err("3000-output send_many must reject >100KB tx");
        assert!(matches!(
            err_many,
            BchError::InvalidTx(ref msg) if msg.contains("standard relay limit")
        ));
    }

    #[test]
    fn refuses_to_burn_non_dust_change_as_fee_at_100kb_boundary() {
        // 675 ECDSA P2PKH inputs + 2 P2PKH outputs = 99,980 bytes without change (<= 100,000),
        // and 100,014 bytes with change (> 100,000).
        let utxos: Vec<SpendableUtxo> = (0..675)
            .map(|i| mk_utxo(i, 10_000, 880_000, false))
            .collect();
        let empty = BTreeSet::new();

        let bytes_no_change =
            estimate_tx_bytes_with_scheme(675, false, BchSigScheme::Ecdsa, &[25, 25], false);
        let bytes_with_change =
            estimate_tx_bytes_with_scheme(675, false, BchSigScheme::Ecdsa, &[25, 25], true);
        assert!(bytes_no_change <= MAX_STANDARD_BCH_TX_BYTES);
        assert!(bytes_with_change > MAX_STANDARD_BCH_TX_BYTES);

        // 674 inputs = 6,740,000 sats (insufficient for 6,641,000 + ~99,832 fee);
        // 675 inputs = 6,750,000 sats -> surplus above min_fee_no_change is 9,020 sats (>= 546).
        // Must FAIL with consolidation guidance instead of burning 9,020 sats as miner fee!
        let err = select_coins_with_scheme(
            &utxos,
            &empty,
            &empty,
            880_010,
            6_641_000,
            &[25, 25],
            1,
            BchSigScheme::Ecdsa,
        )
        .expect_err("non-dust change at 100KB boundary must never be burned as miner fee");
        assert!(matches!(
            err,
            BchError::InvalidTx(ref msg) if msg.contains("Consolidate UTXOs")
        ));

        // When surplus is genuinely sub-dust (320 sats < 546), absorbing into fee still succeeds.
        let sub_dust_ok = select_coins_with_scheme(
            &utxos,
            &empty,
            &empty,
            880_010,
            6_649_700,
            &[25, 25],
            1,
            BchSigScheme::Ecdsa,
        )
        .expect("genuinely sub-dust remainder at 100KB boundary may be absorbed");
        assert_eq!(sub_dust_ok.change_sats, 0);
        assert_eq!(sub_dust_ok.fee_sats, 100_300);
        assert!(
            sub_dust_ok.fee_sats.saturating_sub(bytes_no_change as u64) < BCH_DUST_FLOOR_SATS
        );
    }
}
