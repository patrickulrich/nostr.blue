//! Hardened BIP-174 PSBT Decoder, Zero-Trust Verifier, Signer, and Finalizer.
//!
//! Security invariants enforced on EVERY PSBT before signing or finalizing:
//! 1. Accepts BOTH Base64 and Hex PSBT encodings (`decode_psbt_any`).
//! 2. **Zero-Trust Derivation**: NEVER trusts PSBT `bip32_derivation` metadata to classify
//!    change/receive outputs. Re-derives keys from the local BIP-84 seed and verifies exact
//!    `scriptPubKey` equality.
//! 3. **Fake-Change Hard-Rejection**: Any output claiming our master fingerprint (or zero
//!    fingerprint `[0, 0, 0, 0]`) whose scriptPubKey does NOT match our re-derived BIP-84
//!    key OR whose change index exceeds `next_change_index + DEFAULT_GAP_LIMIT` is HARD-REJECTED!
//! 4. **Post-Verification Zero-Fingerprint Backfill**: `[0, 0, 0, 0]` master fingerprints are
//!    backfilled ONLY after local key re-derivation succeeds.
//! 5. **Anti Fee-Drain (`non_witness_utxo`)**: When `non_witness_utxo` is present on an input,
//!    verifies `non_witness_utxo.compute_txid() == outpoint.txid` AND `non_witness_utxo.output[vout]`
//!    matches `witness_utxo` (both value and scriptPubKey).
//! 6. **Configurable Fee Ceiling**: Hard-rejects PSBTs exceeding `max_fee_sats` or
//!    `max_fee_rate_sat_vb`.

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use bitcoin::bip32::Fingerprint;
use bitcoin::ecdsa;
use bitcoin::hashes::Hash;
use bitcoin::psbt::Psbt;
use bitcoin::secp256k1::{Message, SecretKey};
use bitcoin::sighash::{EcdsaSighashType, Prevouts, SighashCache, TapSighashType};
use bitcoin::taproot as btc_taproot;
use bitcoin::{Address, Network, PublicKey as BitcoinPublicKey, Transaction, TxOut, Witness};
use serde::{Deserialize, Serialize};

use crate::hd::{secp_context, Bip84Chain, Bip84WalletKeys, DEFAULT_GAP_LIMIT};
use crate::taproot::{NipBcTaprootKey, NipBcTaprootWatchOnly};
use crate::tx::UtxoDerivation;
use crate::{BtcError, BtcResult};

const ZERO_FINGERPRINT: [u8; 4] = [0u8; 4];

/// Configurable safety policy enforced during zero-trust PSBT inspection and signing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PsbtVerifyPolicy {
    /// Absolute fee ceiling in satoshis (default: 1,000,000 sats = 0.01 BTC).
    pub max_fee_sats: u64,
    /// Maximum effective fee rate ceiling in sat/vB (default: 500.0 sat/vB).
    pub max_fee_rate_sat_vb: f64,
    /// Current BIP-84 change index; change outputs beyond `next_change_index + DEFAULT_GAP_LIMIT`
    /// are hard-rejected to prevent gap-limit stranding attacks.
    pub next_change_index: u32,
    /// Current BIP-84 receive index (used for scanning receive outputs).
    pub next_receive_index: u32,
}

impl Default for PsbtVerifyPolicy {
    fn default() -> Self {
        Self {
            max_fee_sats: 1_000_000,
            max_fee_rate_sat_vb: 500.0,
            next_change_index: 0,
            next_receive_index: 0,
        }
    }
}

/// Verified ownership derivation for a PSBT output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VerifiedOutputDerivation {
    Bip84 { chain: Bip84Chain, index: u32 },
    NipBcTaproot,
}

/// Zero-trust verified input entry in a PSBT inspection summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedPsbtInput {
    pub index: usize,
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
    pub script_pubkey_hex: String,
    pub verified_derivation: Option<UtxoDerivation>,
    pub has_non_witness_utxo: bool,
    pub non_witness_utxo_verified: bool,
}

/// Zero-trust verified output entry distinguishing untrusted `claimed_*` metadata
/// from cryptographically re-derived `verified_*` ownership.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedPsbtOutput {
    pub index: usize,
    pub address: Option<String>,
    pub script_pubkey_hex: String,
    pub value_sats: u64,
    /// True if PSBT metadata (`bip32_derivation` or `tap_internal_key`) claimed this output belongs to us.
    pub claimed_is_ours: bool,
    /// True ONLY after local BIP-84 change key re-derivation verified exact scriptPubKey equality within gap window.
    pub verified_is_change: bool,
    /// True ONLY after local BIP-84 external OR NIP-BC Taproot key re-derivation verified exact scriptPubKey equality.
    pub verified_is_ours_receive: bool,
    pub verified_derivation: Option<VerifiedOutputDerivation>,
}

/// Complete zero-trust verification summary produced before signing or broadcasting any PSBT.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VerifiedPsbtSummary {
    pub inputs: Vec<VerifiedPsbtInput>,
    pub outputs: Vec<VerifiedPsbtOutput>,
    pub total_input_sats: u64,
    pub total_output_sats: u64,
    /// Sum of outputs NOT verified as belonging to our wallet.
    pub external_spend_sats: u64,
    /// Sum of outputs cryptographically verified as our BIP-84 change.
    pub verified_change_sats: u64,
    pub fee_sats: u64,
    pub estimated_vbytes: usize,
    pub effective_fee_rate_sat_vb: f64,
    pub rbf_enabled: bool,
    pub backfilled_zero_fingerprints: usize,
}

/// Decode a BIP-174 PSBT from EITHER Base64 (`cHNidP8…`) or Hex (`70736274ff…`).
pub fn decode_psbt_any(input: &str) -> BtcResult<Psbt> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(BtcError::InvalidPsbt("PSBT input is empty".into()));
    }
    let compact: String = trimmed.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let lower = compact.to_ascii_lowercase();
    let raw_bytes = if lower.starts_with("70736274ff") && compact.len().is_multiple_of(2) {
        hex::decode(&compact)
            .map_err(|e| BtcError::InvalidPsbt(format!("invalid hex PSBT: {e}")))?
    } else if let Ok(b64) = BASE64_STD.decode(compact.as_bytes()) {
        b64
    } else if compact.len().is_multiple_of(2)
        && compact.bytes().all(|b| b.is_ascii_hexdigit())
    {
        hex::decode(&compact)
            .map_err(|e| BtcError::InvalidPsbt(format!("invalid hex PSBT: {e}")))?
    } else {
        return Err(BtcError::InvalidPsbt(
            "PSBT is neither valid Base64 nor valid Hex".into(),
        ));
    };

    Psbt::deserialize(&raw_bytes)
        .map_err(|e| BtcError::InvalidPsbt(format!("failed to parse BIP-174 PSBT: {e}")))
}

/// Encode a PSBT as canonical Base64 (`cHNidP8…`).
pub fn encode_psbt_base64(psbt: &Psbt) -> String {
    BASE64_STD.encode(psbt.serialize())
}

/// Encode a PSBT as lowercase Hex (`70736274ff…`).
pub fn encode_psbt_hex(psbt: &Psbt) -> String {
    psbt.serialize_hex()
}

/// Resolve and cross-check the spent [`TxOut`] for `psbt.inputs[idx]`.
///
/// Uses `previous_output.vout` when resolving `non_witness_utxo`, validates
/// `non_witness_utxo.compute_txid() == previous_output.txid`, and rejects any
/// disagreement between `witness_utxo` and `non_witness_utxo`.
pub fn resolve_input_prev_txout(psbt: &Psbt, idx: usize) -> BtcResult<&TxOut> {
    let tx_in = psbt.unsigned_tx.input.get(idx).ok_or_else(|| {
        BtcError::PsbtVerificationFailed(format!("input #{idx} out of bounds"))
    })?;
    let psbt_in = psbt.inputs.get(idx).ok_or_else(|| {
        BtcError::PsbtVerificationFailed(format!("PSBT input map #{idx} out of bounds"))
    })?;
    let outpoint = tx_in.previous_output;

    if let Some(ref prev_tx) = psbt_in.non_witness_utxo {
        let computed_txid = prev_tx.compute_txid();
        if computed_txid != outpoint.txid {
            return Err(BtcError::PsbtVerificationFailed(format!(
                "input #{idx} non_witness_utxo txid mismatch: computed {computed_txid}, expected {}",
                outpoint.txid
            )));
        }
        let prev_out = prev_tx
            .output
            .get(outpoint.vout as usize)
            .ok_or_else(|| {
                BtcError::PsbtVerificationFailed(format!(
                    "input #{idx} non_witness_utxo missing vout {}",
                    outpoint.vout
                ))
            })?;
        if let Some(ref wit_utxo) = psbt_in.witness_utxo
            && (wit_utxo.value != prev_out.value
                || wit_utxo.script_pubkey != prev_out.script_pubkey)
        {
            return Err(BtcError::PsbtVerificationFailed(format!(
                "input #{idx} witness_utxo disagrees with non_witness_utxo (possible fee-drain attack)"
            )));
        }
        Ok(prev_out)
    } else if let Some(ref wit_utxo) = psbt_in.witness_utxo {
        Ok(wit_utxo)
    } else {
        Err(BtcError::PsbtVerificationFailed(format!(
            "input #{idx} missing both witness_utxo and non_witness_utxo"
        )))
    }
}

fn estimate_finalized_vbytes(psbt: &Psbt) -> usize {
    // Base tx overhead: 4 version + 1 segwit marker/flag (~0.5 vB) + varints + 4 locktime ~= 11 vB
    let mut vbytes: usize = 11;
    for idx in 0..psbt.inputs.len() {
        let spk_opt = resolve_input_prev_txout(psbt, idx)
            .ok()
            .map(|u| &u.script_pubkey);
        let input_vb = match spk_opt {
            Some(spk) if spk.is_p2wpkh() => 68,
            Some(spk) if spk.is_p2tr() => 58,
            Some(spk) if spk.is_p2wsh() => 105,
            _ => 148,
        };
        vbytes = vbytes.saturating_add(input_vb);
    }
    for out in &psbt.unsigned_tx.output {
        // 8 value + 1..3 script len + script len
        let out_vb = 9usize.saturating_add(out.script_pubkey.len());
        vbytes = vbytes.saturating_add(out_vb);
    }
    vbytes.max(1)
}

/// Phase 1 of two-phase `[0, 0, 0, 0]` fingerprint handling:
/// promotes `[0, 0, 0, 0]` to `our_fp` ONLY where local BIP-84 key re-derivation proves
/// exact key ownership (full 33-byte parity-preserving pubkey for `bip32_derivation`;
/// x-only pubkey for BIP-371 `tap_key_origins`). Unmatched `[0, 0, 0, 0]` entries belonging
/// to third-party wallets/co-signers are left untouched and never false-rejected.
fn fill_missing_zero_fingerprints(
    psbt: &mut Psbt,
    funding_keys: Option<&Bip84WalletKeys>,
) -> usize {
    let Some(fk) = funding_keys else {
        return 0;
    };
    let our_fp = fk.fingerprint();
    let zero_fp = Fingerprint::from(ZERO_FINGERPRINT);
    let mut backfilled = 0usize;

    for psbt_out in &mut psbt.outputs {
        for (&pk, (fp, path)) in &mut psbt_out.bip32_derivation {
            if *fp == zero_fp
                && let Some((chain, child_idx)) = Bip84WalletKeys::parse_bip84_path(path)
                && fk.derive_pubkey(chain, child_idx).ok() == Some(pk)
            {
                *fp = our_fp;
                backfilled += 1;
            }
        }
        for (&xonly_pk, (_, (fp, path))) in &mut psbt_out.tap_key_origins {
            if *fp == zero_fp
                && let Some((chain, child_idx)) = Bip84WalletKeys::parse_bip84_path(path)
                && fk
                    .derive_pubkey(chain, child_idx)
                    .ok()
                    .map(|p| p.x_only_public_key().0)
                    == Some(xonly_pk)
            {
                *fp = our_fp;
                backfilled += 1;
            }
        }
    }

    for psbt_in in &mut psbt.inputs {
        for (&pk, (fp, path)) in &mut psbt_in.bip32_derivation {
            if *fp == zero_fp
                && let Some((chain, child_idx)) = Bip84WalletKeys::parse_bip84_path(path)
                && fk.derive_pubkey(chain, child_idx).ok() == Some(pk)
            {
                *fp = our_fp;
                backfilled += 1;
            }
        }
        for (&xonly_pk, (_, (fp, path))) in &mut psbt_in.tap_key_origins {
            if *fp == zero_fp
                && let Some((chain, child_idx)) = Bip84WalletKeys::parse_bip84_path(path)
                && fk
                    .derive_pubkey(chain, child_idx)
                    .ok()
                    .map(|p| p.x_only_public_key().0)
                    == Some(xonly_pk)
            {
                *fp = our_fp;
                backfilled += 1;
            }
        }
    }

    backfilled
}

/// BIP-174 combiner verifying a returned (possibly trimmed) signed PSBT against the locally
/// approved unsigned preview PSBT.
///
/// Enforces:
/// 1. Exact `returned.unsigned_tx == expected.unsigned_tx` (txid, version, inputs, outputs, locktime).
/// 2. Equal PSBT input/output map lengths.
/// 3. Rejects any *conflicting* `Some(witness_utxo)` or `Some(non_witness_utxo)` on returned inputs,
///    while accepting stripped/`None` UTXO and derivation maps on standard trimmed signed PSBTs.
/// 4. Combines **only** signature fields (`partial_sigs`, `tap_key_sig`, `final_script_witness`,
///    `final_script_sig`) from `returned` onto a clone of `expected`.
pub fn combine_signed_psbt_with_expected(returned: &Psbt, expected: &Psbt) -> BtcResult<Psbt> {
    if returned.unsigned_tx != expected.unsigned_tx {
        return Err(BtcError::PsbtVerificationFailed(
            "Returned signed PSBT unsigned_tx does not match approved preview transaction (txid, inputs, outputs, or locktime tampered)".into(),
        ));
    }
    if returned.inputs.len() != expected.inputs.len()
        || returned.outputs.len() != expected.outputs.len()
        || returned.inputs.len() != expected.unsigned_tx.input.len()
        || returned.outputs.len() != expected.unsigned_tx.output.len()
    {
        return Err(BtcError::PsbtVerificationFailed(
            "Returned signed PSBT input/output map length mismatch".into(),
        ));
    }

    let mut combined = expected.clone();
    for idx in 0..expected.inputs.len() {
        let exp_utxo = resolve_input_prev_txout(expected, idx)?;
        let ret_in = &returned.inputs[idx];
        let exp_in = &expected.inputs[idx];
        let outpoint = expected.unsigned_tx.input[idx].previous_output;

        if let Some(ref ret_wu) = ret_in.witness_utxo
            && (ret_wu.value != exp_utxo.value || ret_wu.script_pubkey != exp_utxo.script_pubkey)
        {
            return Err(BtcError::PsbtVerificationFailed(format!(
                "Returned PSBT input #{idx} witness_utxo conflicts with approved preview"
            )));
        }

        if let Some(ref ret_nwu) = ret_in.non_witness_utxo {
            if ret_nwu.compute_txid() != outpoint.txid {
                return Err(BtcError::PsbtVerificationFailed(format!(
                    "Returned PSBT input #{idx} non_witness_utxo txid mismatch"
                )));
            }
            let ret_prev = ret_nwu.output.get(outpoint.vout as usize).ok_or_else(|| {
                BtcError::PsbtVerificationFailed(format!(
                    "Returned PSBT input #{idx} non_witness_utxo missing vout {}",
                    outpoint.vout
                ))
            })?;
            if ret_prev.value != exp_utxo.value
                || ret_prev.script_pubkey != exp_utxo.script_pubkey
            {
                return Err(BtcError::PsbtVerificationFailed(format!(
                    "Returned PSBT input #{idx} non_witness_utxo conflicts with approved preview"
                )));
            }
            if let Some(ref exp_nwu) = exp_in.non_witness_utxo
                && ret_nwu != exp_nwu
            {
                return Err(BtcError::PsbtVerificationFailed(format!(
                    "Returned PSBT input #{idx} non_witness_utxo differs from approved preview"
                )));
            }
        }

        if let Some(sht) = ret_in.sighash_type {
            if exp_utxo.script_pubkey.is_p2wpkh() {
                let ecdsa_ty = sht.ecdsa_hash_ty().map_err(|e| {
                    BtcError::PsbtVerificationFailed(format!(
                        "Returned PSBT input #{idx} has invalid ECDSA sighash type: {e}"
                    ))
                })?;
                if ecdsa_ty != EcdsaSighashType::All {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "Returned PSBT input #{idx} enforces EcdsaSighashType::All (got {ecdsa_ty:?})"
                    )));
                }
            } else if exp_utxo.script_pubkey.is_p2tr() {
                let tap_ty = sht.taproot_hash_ty().map_err(|e| {
                    BtcError::PsbtVerificationFailed(format!(
                        "Returned PSBT input #{idx} has invalid Taproot sighash type: {e}"
                    ))
                })?;
                if !matches!(tap_ty, TapSighashType::Default | TapSighashType::All) {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "Returned PSBT input #{idx} enforces TapSighashType::Default/All (got {tap_ty:?})"
                    )));
                }
            }
        }

        // BIP-174 selective signature-only combination onto `expected`
        let dst = &mut combined.inputs[idx];
        for (&pk, &sig) in &ret_in.partial_sigs {
            dst.partial_sigs.insert(pk, sig);
        }
        if let Some(tap_sig) = ret_in.tap_key_sig {
            dst.tap_key_sig = Some(tap_sig);
        }
        if let Some(ref wit) = ret_in.final_script_witness {
            dst.final_script_witness = Some(wit.clone());
        }
        if let Some(ref ssig) = ret_in.final_script_sig {
            dst.final_script_sig = Some(ssig.clone());
        }
    }

    Ok(combined)
}

/// Perform zero-trust cryptographic verification of a BIP-174 PSBT.
///
/// Uses a two-phase `[0, 0, 0, 0]` fingerprint pass (promoting zero fingerprints ONLY where local
/// key re-derivation proves ownership), verifies outputs BEFORE inputs across both
/// `bip32_derivation` and BIP-371 `tap_key_origins`, enforces gap limits on BOTH change and
/// external chains, validates `tap_internal_key` even on script mismatches, enforces strict
/// sighash policies (`EcdsaSighashType::All` on BIP-84 P2WPKH, `TapSighashType::Default` on
/// NIP-BC Taproot), cross-checks `non_witness_utxo`, and enforces fee ceilings.
pub fn inspect_and_verify_psbt(
    psbt: &mut Psbt,
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_watch: Option<&NipBcTaprootWatchOnly>,
    policy: &PsbtVerifyPolicy,
) -> BtcResult<VerifiedPsbtSummary> {
    if psbt.unsigned_tx.input.is_empty() {
        return Err(BtcError::PsbtVerificationFailed(
            "PSBT has zero inputs".into(),
        ));
    }
    if psbt.unsigned_tx.output.is_empty() {
        return Err(BtcError::PsbtVerificationFailed(
            "PSBT has zero outputs".into(),
        ));
    }
    if psbt.inputs.len() != psbt.unsigned_tx.input.len()
        || psbt.outputs.len() != psbt.unsigned_tx.output.len()
    {
        return Err(BtcError::PsbtVerificationFailed(
            "PSBT input/output map length mismatch".into(),
        ));
    }

    let our_fp = funding_keys.map(Bip84WalletKeys::fingerprint);

    // Phase 1: Backfill `[0, 0, 0, 0]` fingerprints ONLY where re-derivation proves ownership.
    let backfilled_zero_fingerprints = fill_missing_zero_fingerprints(psbt, funding_keys);

    // Phase 2A: Verify OUTPUTS BEFORE INPUTS with strict zero-trust fake-change hard-rejection!
    let mut verified_outputs = Vec::with_capacity(psbt.outputs.len());
    let mut total_output_sats: u64 = 0;
    let mut external_spend_sats: u64 = 0;
    let mut verified_change_sats: u64 = 0;
    let max_change_allowed = policy
        .next_change_index
        .saturating_add(DEFAULT_GAP_LIMIT);
    let max_receive_allowed = policy
        .next_receive_index
        .saturating_add(DEFAULT_GAP_LIMIT);

    for idx in 0..psbt.outputs.len() {
        let tx_out = &psbt.unsigned_tx.output[idx];
        let psbt_out = &psbt.outputs[idx];
        let val_sats = tx_out.value.to_sat();
        total_output_sats = total_output_sats
            .checked_add(val_sats)
            .ok_or_else(|| BtcError::PsbtVerificationFailed("output value overflow".into()))?;

        let address = Address::from_script(&tx_out.script_pubkey, Network::Bitcoin)
            .ok()
            .map(|a| a.to_string());

        let mut claimed_is_ours = false;
        let mut verified_is_change = false;
        let mut verified_is_ours_receive = false;
        let mut verified_derivation: Option<VerifiedOutputDerivation> = None;

        if let Some(fk) = funding_keys {
            let our_fp_val = our_fp.expect("funding_keys has fingerprint");
            for (&pk, (fp, path)) in &psbt_out.bip32_derivation {
                if *fp == our_fp_val {
                    claimed_is_ours = true;
                    let Some((chain, child_idx)) = Bip84WalletKeys::parse_bip84_path(path) else {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "FAKE CHANGE REJECTED: output #{idx} claims wallet fingerprint with non-BIP-84 derivation path {path}"
                        )));
                    };
                    let derived_pk = fk.derive_pubkey(chain, child_idx)?;
                    let derived_spk = fk.derive_script_pubkey(chain, child_idx)?;
                    if derived_pk != pk || derived_spk != tx_out.script_pubkey {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "FAKE CHANGE REJECTED: output #{idx} claims our wallet at {path} but scriptPubKey does not match our derived BIP-84 key"
                        )));
                    }
                    match chain {
                        Bip84Chain::Change if child_idx >= max_change_allowed => {
                            return Err(BtcError::PsbtVerificationFailed(format!(
                                "FAKE CHANGE REJECTED: output #{idx} change index {child_idx} exceeds allowed gap window ({max_change_allowed})"
                            )));
                        }
                        Bip84Chain::External if child_idx >= max_receive_allowed => {
                            return Err(BtcError::PsbtVerificationFailed(format!(
                                "FAKE CHANGE REJECTED: output #{idx} receive index {child_idx} exceeds allowed gap window ({max_receive_allowed})"
                            )));
                        }
                        _ => {}
                    }
                    verified_derivation = Some(VerifiedOutputDerivation::Bip84 {
                        chain,
                        index: child_idx,
                    });
                    match chain {
                        Bip84Chain::Change => verified_is_change = true,
                        Bip84Chain::External => verified_is_ours_receive = true,
                    }
                }
            }
            // BIP-371 `tap_key_origins`: Funding Key is strictly BIP-84 P2WPKH-only (never Taproot).
            for (&xonly_pk, (_, (fp, path))) in &psbt_out.tap_key_origins {
                if *fp == our_fp_val {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "FAKE CHANGE REJECTED: output #{idx} claims our BIP-84 Funding Key fingerprint in tap_key_origins ({path}, {xonly_pk})"
                    )));
                }
            }
        }

        // Check NIP-BC Taproot output claims across `tap_internal_key`, BIP-371 `tap_key_origins`, and script match
        if let Some(watch) = nipbc_watch {
            let watch_output_xonly = watch.output_key.to_x_only_public_key();
            if let Some(claimed_internal) = psbt_out.tap_internal_key {
                if claimed_internal == watch.internal_pubkey {
                    claimed_is_ours = true;
                    if tx_out.script_pubkey != *watch.script_pubkey()
                        || psbt_out.tap_tree.is_some()
                    {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "FAKE CHANGE REJECTED: output #{idx} claims NIP-BC internal key with mismatched scriptPubKey or tap_tree"
                        )));
                    }
                    verified_is_ours_receive = true;
                    verified_derivation = Some(VerifiedOutputDerivation::NipBcTaproot);
                } else if tx_out.script_pubkey == *watch.script_pubkey() {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "FAKE CHANGE REJECTED: output #{idx} pays NIP-BC scriptPubKey with mismatched tap_internal_key"
                    )));
                }
            }
            for (&xonly_pk, (leaves, _)) in &psbt_out.tap_key_origins {
                if xonly_pk == watch.internal_pubkey || xonly_pk == watch_output_xonly {
                    claimed_is_ours = true;
                    if tx_out.script_pubkey != *watch.script_pubkey()
                        || !leaves.is_empty()
                        || psbt_out.tap_tree.is_some()
                    {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "FAKE CHANGE REJECTED: output #{idx} claims NIP-BC key in tap_key_origins with mismatched scriptPubKey or script-path data"
                        )));
                    }
                    verified_is_ours_receive = true;
                    verified_derivation = Some(VerifiedOutputDerivation::NipBcTaproot);
                }
            }
            if verified_derivation.is_none() && tx_out.script_pubkey == *watch.script_pubkey() {
                if psbt_out.tap_tree.is_some() {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "FAKE CHANGE REJECTED: output #{idx} attaches tap_tree to key-path-only NIP-BC output"
                    )));
                }
                verified_is_ours_receive = true;
                verified_derivation = Some(VerifiedOutputDerivation::NipBcTaproot);
            }
        }

        if verified_is_change {
            verified_change_sats = verified_change_sats.saturating_add(val_sats);
        } else if !verified_is_ours_receive {
            external_spend_sats = external_spend_sats.saturating_add(val_sats);
        }

        verified_outputs.push(VerifiedPsbtOutput {
            index: idx,
            address,
            script_pubkey_hex: hex::encode(tx_out.script_pubkey.as_bytes()),
            value_sats: val_sats,
            claimed_is_ours,
            verified_is_change,
            verified_is_ours_receive,
            verified_derivation,
        });
    }

    // Phase 2B: Verify INPUTS after outputs!
    let mut verified_inputs = Vec::with_capacity(psbt.inputs.len());
    let mut total_input_sats: u64 = 0;

    for idx in 0..psbt.inputs.len() {
        let outpoint = psbt.unsigned_tx.input[idx].previous_output;
        let resolved_utxo = resolve_input_prev_txout(psbt, idx)?.clone();
        let psbt_in = &psbt.inputs[idx];

        let has_non_witness_utxo = psbt_in.non_witness_utxo.is_some();
        let non_witness_utxo_verified = has_non_witness_utxo;

        let val_sats = resolved_utxo.value.to_sat();
        total_input_sats = total_input_sats
            .checked_add(val_sats)
            .ok_or_else(|| BtcError::PsbtVerificationFailed("input value overflow".into()))?;

        let mut verified_derivation: Option<UtxoDerivation> = None;

        // Verify BIP-84 derivation claims on this input (only entries matching our fingerprint after Phase 1 backfill)
        if let Some(fk) = funding_keys {
            let our_fp_val = our_fp.expect("funding_keys has fingerprint");
            for (&pk, (fp, path)) in &psbt_in.bip32_derivation {
                if *fp == our_fp_val {
                    let Some((chain, child_idx)) = Bip84WalletKeys::parse_bip84_path(path) else {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "INPUT OWNERSHIP MISMATCH: input #{idx} claims our master fingerprint with non-BIP-84 path {path}"
                        )));
                    };
                    let derived_pk = fk.derive_pubkey(chain, child_idx)?;
                    let derived_spk = fk.derive_script_pubkey(chain, child_idx)?;
                    if derived_pk != pk || derived_spk != resolved_utxo.script_pubkey {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "INPUT OWNERSHIP MISMATCH: input #{idx} bip32_derivation does not match derived BIP-84 key/script at {path}"
                        )));
                    }
                    verified_derivation = Some(UtxoDerivation::Bip84 {
                        chain,
                        index: child_idx,
                    });
                }
            }
            for (&xonly_pk, (_, (fp, path))) in &psbt_in.tap_key_origins {
                if *fp == our_fp_val {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "INPUT OWNERSHIP MISMATCH: input #{idx} claims our BIP-84 Funding Key fingerprint in tap_key_origins ({path}, {xonly_pk})"
                    )));
                }
            }
        }

        // Verify NIP-BC Taproot claims on this input EVEN WHEN `script_pubkey` differs!
        if let Some(watch) = nipbc_watch {
            let watch_output_xonly = watch.output_key.to_x_only_public_key();
            if let Some(claimed_internal) = psbt_in.tap_internal_key {
                if claimed_internal == watch.internal_pubkey {
                    if resolved_utxo.script_pubkey != *watch.script_pubkey()
                        || psbt_in.tap_merkle_root.is_some()
                    {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "INPUT OWNERSHIP MISMATCH: input #{idx} claims NIP-BC tap_internal_key with mismatched scriptPubKey or tap_merkle_root"
                        )));
                    }
                    verified_derivation = Some(UtxoDerivation::NipBcTaproot);
                } else if resolved_utxo.script_pubkey == *watch.script_pubkey() {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "INPUT OWNERSHIP MISMATCH: input #{idx} tap_internal_key does not match NIP-BC internal pubkey"
                    )));
                }
            }
            for (&xonly_pk, (leaves, _)) in &psbt_in.tap_key_origins {
                if xonly_pk == watch.internal_pubkey || xonly_pk == watch_output_xonly {
                    if resolved_utxo.script_pubkey != *watch.script_pubkey()
                        || !leaves.is_empty()
                        || psbt_in.tap_merkle_root.is_some()
                    {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "INPUT OWNERSHIP MISMATCH: input #{idx} claims NIP-BC key in tap_key_origins with mismatched scriptPubKey or script-path data"
                        )));
                    }
                    verified_derivation = Some(UtxoDerivation::NipBcTaproot);
                }
            }
            if verified_derivation.is_none()
                && resolved_utxo.script_pubkey == *watch.script_pubkey()
            {
                if psbt_in.tap_merkle_root.is_some() {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "INPUT OWNERSHIP MISMATCH: input #{idx} attaches tap_merkle_root to key-path-only NIP-BC input"
                    )));
                }
                verified_derivation = Some(UtxoDerivation::NipBcTaproot);
            }
        }

        // Strict sighash policy enforcement on inputs (reject SIGHASH_NONE / SINGLE / ANYONECANPAY)
        if let Some(sht) = psbt_in.sighash_type {
            if matches!(verified_derivation, Some(UtxoDerivation::Bip84 { .. }))
                || (verified_derivation.is_none() && resolved_utxo.script_pubkey.is_p2wpkh())
            {
                let ecdsa_ty = sht.ecdsa_hash_ty().map_err(|e| {
                    BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} has invalid ECDSA sighash type: {e}"
                    ))
                })?;
                if ecdsa_ty != EcdsaSighashType::All {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} BIP-84 P2WPKH enforces EcdsaSighashType::All (got {ecdsa_ty:?})"
                    )));
                }
            } else if matches!(verified_derivation, Some(UtxoDerivation::NipBcTaproot))
                || resolved_utxo.script_pubkey.is_p2tr()
            {
                let tap_ty = sht.taproot_hash_ty().map_err(|e| {
                    BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} has invalid Taproot sighash type: {e}"
                    ))
                })?;
                if !matches!(tap_ty, TapSighashType::Default | TapSighashType::All) {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} NIP-BC Taproot enforces TapSighashType::Default/All (got {tap_ty:?})"
                    )));
                }
            }
        }

        verified_inputs.push(VerifiedPsbtInput {
            index: idx,
            txid: outpoint.txid.to_string(),
            vout: outpoint.vout,
            value_sats: val_sats,
            script_pubkey_hex: hex::encode(resolved_utxo.script_pubkey.as_bytes()),
            verified_derivation,
            has_non_witness_utxo,
            non_witness_utxo_verified,
        });
    }

    if total_input_sats < total_output_sats {
        return Err(BtcError::PsbtVerificationFailed(format!(
            "PSBT outputs ({total_output_sats} sats) exceed inputs ({total_input_sats} sats)"
        )));
    }
    let fee_sats = total_input_sats - total_output_sats;
    let estimated_vbytes = estimate_finalized_vbytes(psbt);
    let effective_fee_rate_sat_vb = (fee_sats as f64) / (estimated_vbytes as f64);

    if fee_sats > policy.max_fee_sats {
        return Err(BtcError::FeeAboveCeiling {
            fee_sats,
            max_fee_sats: policy.max_fee_sats,
        });
    }
    if effective_fee_rate_sat_vb > policy.max_fee_rate_sat_vb {
        let max_at_rate = (policy.max_fee_rate_sat_vb * estimated_vbytes as f64).ceil() as u64;
        return Err(BtcError::FeeAboveCeiling {
            fee_sats,
            max_fee_sats: max_at_rate,
        });
    }

    let rbf_enabled = psbt
        .unsigned_tx
        .input
        .iter()
        .any(|i| i.sequence.is_rbf());

    Ok(VerifiedPsbtSummary {
        inputs: verified_inputs,
        outputs: verified_outputs,
        total_input_sats,
        total_output_sats,
        external_spend_sats,
        verified_change_sats,
        fee_sats,
        estimated_vbytes,
        effective_fee_rate_sat_vb,
        rbf_enabled,
        backfilled_zero_fingerprints,
    })
}

/// Verify and sign every locally-owned BIP-84 P2WPKH and/or NIP-BC P2TR input in `psbt`.
///
/// - BIP-84 P2WPKH inputs: BIP-143 sighash (`EcdsaSighashType::All` strictly enforced) +
///   RFC 6979 ECDSA with explicit Low-S `.normalize_s()`.
/// - NIP-BC P2TR inputs: BIP-341 key-path Schnorr signature (`TapSighashType::Default` strictly enforced).
pub fn sign_psbt(
    psbt: &mut Psbt,
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_key: Option<&NipBcTaprootKey>,
    policy: &PsbtVerifyPolicy,
) -> BtcResult<VerifiedPsbtSummary> {
    let summary = inspect_and_verify_psbt(
        psbt,
        funding_keys,
        nipbc_key.map(NipBcTaprootKey::watch_only),
        policy,
    )?;

    let prevouts: Vec<TxOut> = (0..psbt.inputs.len())
        .map(|idx| resolve_input_prev_txout(psbt, idx).cloned())
        .collect::<BtcResult<Vec<_>>>()?;

    let secp = secp_context();
    let unsigned_tx = psbt.unsigned_tx.clone();
    let mut sighash_cache = SighashCache::new(&unsigned_tx);
    let mut signed_count = 0usize;

    for (idx, v_in) in summary.inputs.iter().enumerate() {
        let Some(ref deriv) = v_in.verified_derivation else {
            continue;
        };
        match deriv {
            UtxoDerivation::Bip84 { chain, index } => {
                let Some(fk) = funding_keys else {
                    continue;
                };
                let (sk_bytes, secp_pk) = fk.derive_signing_key(*chain, *index)?;
                let sighash_ty = match psbt.inputs[idx].sighash_type {
                    Some(t) => t.ecdsa_hash_ty().map_err(|e| {
                        BtcError::InvalidPsbt(format!(
                            "invalid ECDSA sighash type on input #{idx}: {e}"
                        ))
                    })?,
                    None => EcdsaSighashType::All,
                };
                if sighash_ty != EcdsaSighashType::All {
                    return Err(BtcError::InvalidPsbt(format!(
                        "BIP-84 P2WPKH signing enforces EcdsaSighashType::All (got {sighash_ty:?})"
                    )));
                }
                let sighash = sighash_cache
                    .p2wpkh_signature_hash(
                        idx,
                        &prevouts[idx].script_pubkey,
                        prevouts[idx].value,
                        EcdsaSighashType::All,
                    )
                    .map_err(|e| BtcError::Crypto(format!("P2WPKH sighash failed: {e}")))?;
                let mut sk = SecretKey::from_slice(sk_bytes.as_slice())
                    .map_err(|e| BtcError::Crypto(format!("invalid signing secret key: {e}")))?;
                let msg = Message::from_digest(*sighash.as_byte_array());
                let mut ecdsa_sig = secp.sign_ecdsa(&msg, &sk);
                ecdsa_sig.normalize_s();
                sk.non_secure_erase();
                secp.verify_ecdsa(&msg, &ecdsa_sig, &secp_pk)
                    .map_err(|e| BtcError::Crypto(format!("ECDSA self-verify failed: {e}")))?;

                psbt.inputs[idx].partial_sigs.insert(
                    BitcoinPublicKey::new(secp_pk),
                    ecdsa::Signature {
                        signature: ecdsa_sig,
                        sighash_type: EcdsaSighashType::All,
                    },
                );
                signed_count += 1;
            }
            UtxoDerivation::NipBcTaproot => {
                let Some(nk) = nipbc_key else {
                    continue;
                };
                let sighash_ty = match psbt.inputs[idx].sighash_type {
                    Some(t) => t.taproot_hash_ty().map_err(|e| {
                        BtcError::InvalidPsbt(format!(
                            "invalid Taproot sighash type on input #{idx}: {e}"
                        ))
                    })?,
                    None => TapSighashType::Default,
                };
                if sighash_ty != TapSighashType::Default {
                    return Err(BtcError::InvalidPsbt(format!(
                        "NIP-BC key-path signing enforces TapSighashType::Default (got {sighash_ty:?})"
                    )));
                }
                let sighash = sighash_cache
                    .taproot_key_spend_signature_hash(
                        idx,
                        &Prevouts::All(&prevouts),
                        TapSighashType::Default,
                    )
                    .map_err(|e| BtcError::Crypto(format!("Taproot sighash failed: {e}")))?;
                let tap_sig = nk.sign_keypath_sighash(&sighash)?;
                psbt.inputs[idx].tap_key_sig = Some(tap_sig);
                signed_count += 1;
            }
        }
    }

    if signed_count == 0 {
        return Err(BtcError::PsbtVerificationFailed(
            "PSBT contains no inputs signable by the active wallet keys".into(),
        ));
    }

    Ok(summary)
}

fn verify_p2wpkh_pubkey_matches_script(
    idx: usize,
    pk: &BitcoinPublicKey,
    script_pubkey: &bitcoin::Script,
) -> BtcResult<()> {
    let wpk_hash = pk.wpubkey_hash().map_err(|_| {
        BtcError::PsbtVerificationFailed(format!(
            "input #{idx} uses uncompressed pubkey for P2WPKH input"
        ))
    })?;
    let expected_program = &script_pubkey.as_bytes()[2..22];
    if wpk_hash.as_byte_array().as_slice() != expected_program {
        return Err(BtcError::PsbtVerificationFailed(format!(
            "input #{idx} pubkey HASH160 does not match P2WPKH witness program"
        )));
    }
    Ok(())
}

/// Finalize every signed P2WPKH and P2TR key-path input in `psbt` and extract the
/// broadcastable consensus [`Transaction`].
///
/// Enforces defense-in-depth signature & witness validation across:
/// - Pre-finalized `final_script_witness` (P2TR 64B `Default` or 65B ending `0x01`; P2WPKH 2 items
///   with DER sig ending `0x01` and compressed pubkey matching P2WPKH `HASH160`)
/// - `tap_key_sig` (`TapSighashType::Default` or `TapSighashType::All` on P2TR inputs)
/// - `partial_sigs` (`EcdsaSighashType::All` and `HASH160(pk) == p2wpkh_program` on P2WPKH inputs,
///   supporting both `witness_utxo` and `non_witness_utxo`-only inputs)
pub fn finalize_psbt(psbt: &mut Psbt) -> BtcResult<Transaction> {
    if psbt.inputs.len() != psbt.unsigned_tx.input.len() {
        return Err(BtcError::InvalidPsbt(
            "PSBT input map length mismatch".into(),
        ));
    }

    let prevouts: Vec<TxOut> = (0..psbt.inputs.len())
        .map(|idx| resolve_input_prev_txout(psbt, idx).cloned())
        .collect::<BtcResult<Vec<_>>>()?;

    for (idx, (inp, prev_txout)) in psbt.inputs.iter_mut().zip(prevouts.iter()).enumerate() {
        let spk = &prev_txout.script_pubkey;

        if inp.final_script_witness.is_some() || inp.final_script_sig.is_some() {
            if spk.is_p2tr() {
                if inp.final_script_sig.as_ref().is_some_and(|s| !s.is_empty()) {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} P2TR final_script_sig must be empty"
                    )));
                }
                let wit = inp.final_script_witness.as_ref().ok_or_else(|| {
                    BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} P2TR input missing final_script_witness"
                    ))
                })?;
                if wit.len() != 1 {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} P2TR key-path witness must have 1 item (got {})",
                        wit.len()
                    )));
                }
                let sig_bytes = wit.nth(0).expect("len == 1");
                let tap_sig = btc_taproot::Signature::from_slice(sig_bytes).map_err(|e| {
                    BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} invalid P2TR final witness signature: {e}"
                    ))
                })?;
                if !matches!(
                    tap_sig.sighash_type,
                    TapSighashType::Default | TapSighashType::All
                ) {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} P2TR final witness enforces Default/All sighash (got {:?})",
                        tap_sig.sighash_type
                    )));
                }
            } else if spk.is_p2wpkh() {
                if inp.final_script_sig.as_ref().is_some_and(|s| !s.is_empty()) {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} P2WPKH final_script_sig must be empty"
                    )));
                }
                let wit = inp.final_script_witness.as_ref().ok_or_else(|| {
                    BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} P2WPKH input missing final_script_witness"
                    ))
                })?;
                if wit.len() != 2 {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} P2WPKH witness must have 2 items (got {})",
                        wit.len()
                    )));
                }
                let sig_bytes = wit.nth(0).expect("len == 2");
                let pk_bytes = wit.nth(1).expect("len == 2");
                let ecdsa_sig = ecdsa::Signature::from_slice(sig_bytes).map_err(|e| {
                    BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} invalid P2WPKH final witness signature: {e}"
                    ))
                })?;
                if ecdsa_sig.sighash_type != EcdsaSighashType::All {
                    return Err(BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} P2WPKH final witness enforces EcdsaSighashType::All (got {:?})",
                        ecdsa_sig.sighash_type
                    )));
                }
                let pk = BitcoinPublicKey::from_slice(pk_bytes).map_err(|e| {
                    BtcError::PsbtVerificationFailed(format!(
                        "input #{idx} invalid P2WPKH final witness pubkey: {e}"
                    ))
                })?;
                verify_p2wpkh_pubkey_matches_script(idx, &pk, spk)?;
            }
            continue;
        }

        if let Some(tap_sig) = inp.tap_key_sig {
            if !spk.is_p2tr() {
                return Err(BtcError::PsbtVerificationFailed(format!(
                    "input #{idx} has tap_key_sig on non-P2TR scriptPubKey"
                )));
            }
            if !matches!(
                tap_sig.sighash_type,
                TapSighashType::Default | TapSighashType::All
            ) {
                return Err(BtcError::PsbtVerificationFailed(format!(
                    "input #{idx} tap_key_sig enforces Default/All sighash (got {:?})",
                    tap_sig.sighash_type
                )));
            }
            inp.final_script_witness = Some(Witness::from_slice(&[tap_sig.to_vec()]));
            inp.tap_key_sig = None;
            inp.tap_internal_key = None;
            inp.tap_merkle_root = None;
            inp.tap_key_origins.clear();
            inp.bip32_derivation.clear();
            inp.sighash_type = None;
            continue;
        }

        if inp.partial_sigs.len() == 1 && spk.is_p2wpkh() {
            let (pk, sig) = inp
                .partial_sigs
                .iter()
                .next()
                .map(|(&k, &v)| (k, v))
                .expect("len == 1");
            if sig.sighash_type != EcdsaSighashType::All {
                return Err(BtcError::PsbtVerificationFailed(format!(
                    "input #{idx} partial_sig enforces EcdsaSighashType::All (got {:?})",
                    sig.sighash_type
                )));
            }
            verify_p2wpkh_pubkey_matches_script(idx, &pk, spk)?;
            inp.final_script_witness = Some(Witness::p2wpkh(&sig, &pk.inner));
            inp.partial_sigs.clear();
            inp.bip32_derivation.clear();
            inp.sighash_type = None;
            continue;
        }

        return Err(BtcError::InvalidPsbt(format!(
            "input #{idx} is not completely signed and cannot be finalized"
        )));
    }

    let tx = psbt.clone().extract_tx_unchecked_fee_rate();
    for (idx, tx_in) in tx.input.iter().enumerate() {
        if tx_in.witness.is_empty() && tx_in.script_sig.is_empty() {
            return Err(BtcError::InvalidPsbt(format!(
                "finalized input #{idx} has empty witness and empty scriptSig"
            )));
        }
    }
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::absolute::LockTime;
    use bitcoin::transaction::Version;
    use bitcoin::{Amount, OutPoint, ScriptBuf, Sequence, TxIn, Txid};
    use std::str::FromStr;

    const MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    fn sample_funding_tx(keys: &Bip84WalletKeys, value_sats: u64) -> Transaction {
        Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_str(&"99".repeat(32)).unwrap(), 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::MAX,
                witness: Witness::new(),
            }],
            output: vec![TxOut {
                value: Amount::from_sat(value_sats),
                script_pubkey: keys.derive_script_pubkey(Bip84Chain::External, 0).unwrap(),
            }],
        }
    }

    fn make_basic_psbt(
        keys: &Bip84WalletKeys,
        prev_tx: &Transaction,
        change_script: ScriptBuf,
        change_index: u32,
        change_fp: Fingerprint,
        fee_sats: u64,
    ) -> Psbt {
        let in_val = prev_tx.output[0].value.to_sat();
        let recipient_script = keys.derive_script_pubkey(Bip84Chain::External, 5).unwrap();
        let spend_sats = 20_000;
        let change_sats = in_val - spend_sats - fee_sats;

        let unsigned_tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(prev_tx.compute_txid(), 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            }],
            output: vec![
                TxOut {
                    value: Amount::from_sat(spend_sats),
                    script_pubkey: recipient_script,
                },
                TxOut {
                    value: Amount::from_sat(change_sats),
                    script_pubkey: change_script,
                },
            ],
        };

        let mut psbt = Psbt::from_unsigned_tx(unsigned_tx).unwrap();
        psbt.inputs[0].witness_utxo = Some(prev_tx.output[0].clone());
        psbt.inputs[0].non_witness_utxo = Some(prev_tx.clone());
        let in_pk = keys.derive_pubkey(Bip84Chain::External, 0).unwrap();
        psbt.inputs[0].bip32_derivation.insert(
            in_pk,
            (
                Fingerprint::from(ZERO_FINGERPRINT),
                Bip84WalletKeys::derivation_path(Bip84Chain::External, 0).unwrap(),
            ),
        );

        let chg_pk = keys.derive_pubkey(Bip84Chain::Change, change_index).unwrap();
        psbt.outputs[1].bip32_derivation.insert(
            chg_pk,
            (
                change_fp,
                Bip84WalletKeys::derivation_path(Bip84Chain::Change, change_index).unwrap(),
            ),
        );
        psbt
    }

    #[test]
    fn psbt_base64_and_hex_roundtrip_backfills_zero_fp_and_signs_low_s() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let prev_tx = sample_funding_tx(&keys, 100_000);
        let chg_spk = keys.derive_script_pubkey(Bip84Chain::Change, 0).unwrap();
        let psbt = make_basic_psbt(
            &keys,
            &prev_tx,
            chg_spk,
            0,
            Fingerprint::from(ZERO_FINGERPRINT),
            1_000,
        );

        // Both base64 and hex decode identically
        let b64 = encode_psbt_base64(&psbt);
        let hx = encode_psbt_hex(&psbt);
        let mut decoded_b64 = decode_psbt_any(&b64).unwrap();
        let decoded_hx = decode_psbt_any(&hx).unwrap();
        assert_eq!(decoded_b64.serialize(), decoded_hx.serialize());

        let policy = PsbtVerifyPolicy::default();
        let summary = sign_psbt(&mut decoded_b64, Some(&keys), None, &policy).unwrap();
        assert_eq!(summary.fee_sats, 1_000);
        assert_eq!(summary.verified_change_sats, 79_000);
        assert_eq!(summary.external_spend_sats, 20_000);
        assert_eq!(summary.backfilled_zero_fingerprints, 2);
        assert!(summary.inputs[0].non_witness_utxo_verified);
        assert!(summary.outputs[1].verified_is_change);

        let finalized = finalize_psbt(&mut decoded_b64).unwrap();
        assert_eq!(finalized.input[0].witness.len(), 2);
    }

    #[test]
    fn psbt_hard_rejects_fake_change_script_and_out_of_window_change_index() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let prev_tx = sample_funding_tx(&keys, 100_000);

        // Attacker swaps change scriptPubKey to attacker's address while claiming our master fingerprint at m/84'/0'/0'/1/0!
        let attacker_spk = keys.derive_script_pubkey(Bip84Chain::External, 99).unwrap();
        let mut fake_psbt = make_basic_psbt(
            &keys,
            &prev_tx,
            attacker_spk,
            0,
            keys.fingerprint(),
            1_000,
        );
        let err = inspect_and_verify_psbt(
            &mut fake_psbt,
            Some(&keys),
            None,
            &PsbtVerifyPolicy::default(),
        )
        .expect_err("fake change must be hard-rejected");
        assert!(err.to_string().contains("FAKE CHANGE"));

        // Out-of-window change index (>= next_change_index + DEFAULT_GAP_LIMIT) must be hard-rejected!
        let far_idx = DEFAULT_GAP_LIMIT + 5;
        let far_spk = keys.derive_script_pubkey(Bip84Chain::Change, far_idx).unwrap();
        let mut far_psbt = make_basic_psbt(
            &keys,
            &prev_tx,
            far_spk,
            far_idx,
            keys.fingerprint(),
            1_000,
        );
        let err_gap = inspect_and_verify_psbt(
            &mut far_psbt,
            Some(&keys),
            None,
            &PsbtVerifyPolicy::default(),
        )
        .expect_err("out-of-window change index must be hard-rejected");
        assert!(err_gap.to_string().contains("gap window"));
    }

    #[test]
    fn psbt_hard_rejects_non_witness_utxo_mismatch_and_fee_ceiling() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let prev_tx = sample_funding_tx(&keys, 100_000);
        let chg_spk = keys.derive_script_pubkey(Bip84Chain::Change, 0).unwrap();

        // Inflated witness_utxo value mismatching non_witness_utxo (fee-drain attack)
        let mut drain_psbt = make_basic_psbt(&keys, &prev_tx, chg_spk.clone(), 0, keys.fingerprint(), 1_000);
        drain_psbt.inputs[0].witness_utxo.as_mut().unwrap().value = Amount::from_sat(500_000);
        let err = inspect_and_verify_psbt(
            &mut drain_psbt,
            Some(&keys),
            None,
            &PsbtVerifyPolicy::default(),
        )
        .expect_err("witness_utxo/non_witness_utxo mismatch must be rejected");
        assert!(err.to_string().contains("disagrees"));

        // Fee above ceiling rejected
        let mut high_fee_psbt = make_basic_psbt(&keys, &prev_tx, chg_spk, 0, keys.fingerprint(), 50_000);
        let tight_policy = PsbtVerifyPolicy {
            max_fee_sats: 10_000,
            ..PsbtVerifyPolicy::default()
        };
        let err_fee = inspect_and_verify_psbt(&mut high_fee_psbt, Some(&keys), None, &tight_policy)
            .expect_err("excessive fee must be rejected");
        assert!(matches!(err_fee, BtcError::FeeAboveCeiling { .. }));
    }

    #[test]
    fn psbt_enforces_sighash_all_across_inspect_sign_and_finalize() {
        use bitcoin::psbt::PsbtSighashType;

        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let prev_tx = sample_funding_tx(&keys, 100_000);
        let chg_spk = keys.derive_script_pubkey(Bip84Chain::Change, 0).unwrap();
        let policy = PsbtVerifyPolicy::default();

        // Reject SIGHASH_NONE, SIGHASH_SINGLE, and ANYONECANPAY variants on BIP-84 P2WPKH inputs
        for bad_ty in [
            EcdsaSighashType::None,
            EcdsaSighashType::Single,
            EcdsaSighashType::AllPlusAnyoneCanPay,
            EcdsaSighashType::NonePlusAnyoneCanPay,
            EcdsaSighashType::SinglePlusAnyoneCanPay,
        ] {
            let mut bad_psbt =
                make_basic_psbt(&keys, &prev_tx, chg_spk.clone(), 0, keys.fingerprint(), 1_000);
            bad_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from(bad_ty));
            assert!(
                inspect_and_verify_psbt(&mut bad_psbt, Some(&keys), None, &policy).is_err(),
                "inspect must reject {bad_ty:?}"
            );
            assert!(
                sign_psbt(&mut bad_psbt, Some(&keys), None, &policy).is_err(),
                "sign_psbt must reject {bad_ty:?}"
            );
        }

        // Defense-in-depth inside finalize_psbt: reject tampered partial_sig sighash, wrong pubkey HASH160,
        // and pre-finalized witness with non-ALL sighash
        let mut valid_psbt =
            make_basic_psbt(&keys, &prev_tx, chg_spk.clone(), 0, keys.fingerprint(), 1_000);
        sign_psbt(&mut valid_psbt, Some(&keys), None, &policy).unwrap();

        let (&orig_pk, &orig_sig) = valid_psbt.inputs[0].partial_sigs.iter().next().unwrap();

        // 1. Tampered partial_sig sighash_type = None
        let mut bad_partial = valid_psbt.clone();
        bad_partial.inputs[0].partial_sigs.insert(
            orig_pk,
            ecdsa::Signature {
                signature: orig_sig.signature,
                sighash_type: EcdsaSighashType::None,
            },
        );
        assert!(finalize_psbt(&mut bad_partial).is_err());

        // 2. Wrong pubkey in partial_sigs (HASH160 != p2wpkh program)
        let mut wrong_pk_psbt = valid_psbt.clone();
        wrong_pk_psbt.inputs[0].partial_sigs.clear();
        let other_pk = keys.derive_pubkey(Bip84Chain::External, 7).unwrap();
        wrong_pk_psbt
            .inputs[0]
            .partial_sigs
            .insert(BitcoinPublicKey::new(other_pk), orig_sig);
        assert!(finalize_psbt(&mut wrong_pk_psbt).is_err());

        // 3. Pre-finalized P2WPKH witness with SIGHASH_ANYONECANPAY rejected
        let mut bad_final_wit = valid_psbt.clone();
        bad_final_wit.inputs[0].partial_sigs.clear();
        let bad_ecdsa = ecdsa::Signature {
            signature: orig_sig.signature,
            sighash_type: EcdsaSighashType::AllPlusAnyoneCanPay,
        };
        bad_final_wit.inputs[0].final_script_witness =
            Some(Witness::p2wpkh(&bad_ecdsa, &orig_pk.inner));
        assert!(finalize_psbt(&mut bad_final_wit).is_err());

        // 4. Pre-finalized P2WPKH witness with valid SIGHASH_ALL + matching pubkey accepted
        let mut good_final_wit = valid_psbt;
        good_final_wit.inputs[0].partial_sigs.clear();
        good_final_wit.inputs[0].final_script_witness =
            Some(Witness::p2wpkh(&orig_sig, &orig_pk.inner));
        assert!(finalize_psbt(&mut good_final_wit).is_ok());

        // 5. P2TR tap_key_sig and pre-finalized P2TR witness sighash checks
        let mut sk = [0u8; 32];
        sk[31] = 0x06;
        let nipbc_key = NipBcTaprootKey::from_nostr_secret_key(&sk).unwrap();
        let tr_tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_str(&"77".repeat(32)).unwrap(), 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            }],
            output: vec![TxOut {
                value: Amount::from_sat(49_000),
                script_pubkey: keys.derive_script_pubkey(Bip84Chain::External, 2).unwrap(),
            }],
        };
        let mut tr_psbt = Psbt::from_unsigned_tx(tr_tx).unwrap();
        tr_psbt.inputs[0].witness_utxo = Some(TxOut {
            value: Amount::from_sat(50_000),
            script_pubkey: nipbc_key.script_pubkey().clone(),
        });
        tr_psbt.inputs[0].tap_internal_key = Some(nipbc_key.internal_pubkey());
        sign_psbt(&mut tr_psbt, None, Some(&nipbc_key), &policy).unwrap();
        let good_tap_sig = tr_psbt.inputs[0].tap_key_sig.unwrap();

        // Reject TapSighashType::None on tap_key_sig
        let mut bad_tr = tr_psbt.clone();
        bad_tr.inputs[0].tap_key_sig = Some(btc_taproot::Signature {
            signature: good_tap_sig.signature,
            sighash_type: TapSighashType::None,
        });
        assert!(finalize_psbt(&mut bad_tr).is_err());

        // Reject pre-finalized 65B P2TR witness ending in 0x02 (SIGHASH_NONE)
        let mut bad_tr_wit = tr_psbt.clone();
        bad_tr_wit.inputs[0].tap_key_sig = None;
        let mut bad_bytes = good_tap_sig.signature.as_ref().to_vec();
        bad_bytes.push(TapSighashType::None as u8);
        bad_tr_wit.inputs[0].final_script_witness = Some(Witness::from_slice(&[bad_bytes]));
        assert!(finalize_psbt(&mut bad_tr_wit).is_err());

        // Accept pre-finalized 65B P2TR witness ending in 0x01 (SIGHASH_ALL) and 64B (Default)
        let mut ok_tr_wit65 = tr_psbt.clone();
        ok_tr_wit65.inputs[0].tap_key_sig = None;
        let mut all_bytes = good_tap_sig.signature.as_ref().to_vec();
        all_bytes.push(TapSighashType::All as u8);
        ok_tr_wit65.inputs[0].final_script_witness = Some(Witness::from_slice(&[all_bytes]));
        assert!(finalize_psbt(&mut ok_tr_wit65).is_ok());

        let mut ok_tr_wit64 = tr_psbt;
        ok_tr_wit64.inputs[0].tap_key_sig = None;
        ok_tr_wit64.inputs[0].final_script_witness =
            Some(Witness::from_slice(&[good_tap_sig.to_vec()]));
        assert!(finalize_psbt(&mut ok_tr_wit64).is_ok());
    }

    #[test]
    fn psbt_zero_trust_ownership_enforces_external_gap_two_phase_zero_fp_and_taproot_claims() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let other_keys = Bip84WalletKeys::from_mnemonic(
            "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong",
        )
        .unwrap();
        let prev_tx = sample_funding_tx(&keys, 100_000);
        let chg_spk = keys.derive_script_pubkey(Bip84Chain::Change, 0).unwrap();
        let policy = PsbtVerifyPolicy::default();

        // 1. External-chain out-of-window stranding attack (m/84'/0'/0'/0/500) must be hard-rejected
        let far_ext_idx = DEFAULT_GAP_LIMIT + 50;
        let mut far_ext_psbt =
            make_basic_psbt(&keys, &prev_tx, chg_spk.clone(), 0, keys.fingerprint(), 1_000);
        far_ext_psbt.unsigned_tx.output[0].script_pubkey =
            keys.derive_script_pubkey(Bip84Chain::External, far_ext_idx).unwrap();
        far_ext_psbt.outputs[0].bip32_derivation.insert(
            keys.derive_pubkey(Bip84Chain::External, far_ext_idx).unwrap(),
            (
                keys.fingerprint(),
                Bip84WalletKeys::derivation_path(Bip84Chain::External, far_ext_idx).unwrap(),
            ),
        );
        let err = inspect_and_verify_psbt(&mut far_ext_psbt, Some(&keys), None, &policy)
            .expect_err("out-of-window external receive output must be rejected");
        assert!(err.to_string().contains("receive index"));

        // 2. Two-phase [0,0,0,0] fingerprint: third-party output with zero fp is NOT false-rejected!
        let mut third_party_psbt =
            make_basic_psbt(&keys, &prev_tx, chg_spk.clone(), 0, keys.fingerprint(), 1_000);
        let third_pk = other_keys.derive_pubkey(Bip84Chain::External, 0).unwrap();
        third_party_psbt.outputs[0].bip32_derivation.insert(
            third_pk,
            (
                Fingerprint::from(ZERO_FINGERPRINT),
                Bip84WalletKeys::derivation_path(Bip84Chain::External, 0).unwrap(),
            ),
        );
        let summary = inspect_and_verify_psbt(&mut third_party_psbt, Some(&keys), None, &policy)
            .expect("third-party zero-fp output must not be false-rejected");
        assert!(!summary.outputs[0].claimed_is_ours);
        assert_eq!(summary.external_spend_sats, 20_000);

        // 3. Output fake-change verified BEFORE input errors (and BIP-371 tap_key_origins rejected)
        let mut both_bad =
            make_basic_psbt(&keys, &prev_tx, chg_spk.clone(), 0, keys.fingerprint(), 1_000);
        // Corrupt input derivation AND attach BIP-371 tap_key_origins claiming our BIP-84 fingerprint on output 0
        both_bad.inputs[0].bip32_derivation.clear();
        both_bad.inputs[0].bip32_derivation.insert(
            third_pk,
            (
                keys.fingerprint(),
                Bip84WalletKeys::derivation_path(Bip84Chain::External, 0).unwrap(),
            ),
        );
        let our_xonly = keys.derive_pubkey(Bip84Chain::External, 0).unwrap().x_only_public_key().0;
        both_bad.outputs[0].tap_key_origins.insert(
            our_xonly,
            (
                Vec::new(),
                (
                    keys.fingerprint(),
                    Bip84WalletKeys::derivation_path(Bip84Chain::External, 0).unwrap(),
                ),
            ),
        );
        let err_order = inspect_and_verify_psbt(&mut both_bad, Some(&keys), None, &policy)
            .expect_err("output tap_key_origins claim must be rejected before inputs");
        assert!(err_order.to_string().contains("FAKE CHANGE"));

        // 4. NIP-BC tap_internal_key checked on inputs even when script_pubkey differs!
        let mut sk = [0u8; 32];
        sk[31] = 0x09;
        let nipbc_key = NipBcTaprootKey::from_nostr_secret_key(&sk).unwrap();
        let mut bad_tik_psbt =
            make_basic_psbt(&keys, &prev_tx, chg_spk, 0, keys.fingerprint(), 1_000);
        bad_tik_psbt.inputs[0].tap_internal_key = Some(nipbc_key.internal_pubkey());
        let err_tik = inspect_and_verify_psbt(
            &mut bad_tik_psbt,
            Some(&keys),
            Some(nipbc_key.watch_only()),
            &policy,
        )
        .expect_err("mismatched tap_internal_key on non-NIP-BC scriptPubKey must be rejected");
        assert!(err_tik.to_string().contains("tap_internal_key"));
    }

    #[test]
    fn psbt_non_witness_utxo_only_vout_indexing_and_finalization() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        // Multi-output prev_tx: vout 0 is legacy P2PKH (148 vB), vout 1 is our BIP-84 P2WPKH (68 vB)!
        let p2pkh_spk = Address::from_str("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa")
            .unwrap()
            .assume_checked()
            .script_pubkey();
        let our_spk = keys.derive_script_pubkey(Bip84Chain::External, 0).unwrap();
        let prev_tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_str(&"88".repeat(32)).unwrap(), 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::MAX,
                witness: Witness::new(),
            }],
            output: vec![
                TxOut {
                    value: Amount::from_sat(10_000),
                    script_pubkey: p2pkh_spk,
                },
                TxOut {
                    value: Amount::from_sat(100_000),
                    script_pubkey: our_spk,
                },
            ],
        };

        let chg_spk = keys.derive_script_pubkey(Bip84Chain::Change, 0).unwrap();
        let dest_spk = keys.derive_script_pubkey(Bip84Chain::External, 5).unwrap();
        let unsigned_tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(prev_tx.compute_txid(), 1), // vout = 1!
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            }],
            output: vec![
                TxOut {
                    value: Amount::from_sat(20_000),
                    script_pubkey: dest_spk,
                },
                TxOut {
                    value: Amount::from_sat(79_000),
                    script_pubkey: chg_spk,
                },
            ],
        };
        let mut psbt = Psbt::from_unsigned_tx(unsigned_tx).unwrap();
        // Supply ONLY non_witness_utxo (witness_utxo = None)!
        psbt.inputs[0].non_witness_utxo = Some(prev_tx);
        psbt.inputs[0].witness_utxo = None;
        psbt.inputs[0].bip32_derivation.insert(
            keys.derive_pubkey(Bip84Chain::External, 0).unwrap(),
            (
                keys.fingerprint(),
                Bip84WalletKeys::derivation_path(Bip84Chain::External, 0).unwrap(),
            ),
        );
        psbt.outputs[1].bip32_derivation.insert(
            keys.derive_pubkey(Bip84Chain::Change, 0).unwrap(),
            (
                keys.fingerprint(),
                Bip84WalletKeys::derivation_path(Bip84Chain::Change, 0).unwrap(),
            ),
        );

        let policy = PsbtVerifyPolicy::default();
        let summary = sign_psbt(&mut psbt, Some(&keys), None, &policy).unwrap();
        assert_eq!(summary.total_input_sats, 100_000);
        // 11 base + 68 (P2WPKH vout=1, NOT 148 P2PKH vout=0!) + 2 * (9 + 22) = 141 vB
        assert_eq!(summary.estimated_vbytes, 141);
        let finalized = finalize_psbt(&mut psbt).expect("non_witness_utxo-only P2WPKH must finalize");
        assert_eq!(finalized.input[0].witness.len(), 2);
    }

    #[test]
    fn psbt_combiner_accepts_trimmed_signed_psbt_and_rejects_tampering() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let prev_tx = sample_funding_tx(&keys, 100_000);
        let chg_spk = keys.derive_script_pubkey(Bip84Chain::Change, 0).unwrap();
        let expected =
            make_basic_psbt(&keys, &prev_tx, chg_spk.clone(), 0, keys.fingerprint(), 1_000);
        let policy = PsbtVerifyPolicy::default();

        // Sign a copy, then trim ALL UTXO + derivation metadata like an air-gapped QR signer!
        let mut signed_trimmed = expected.clone();
        sign_psbt(&mut signed_trimmed, Some(&keys), None, &policy).unwrap();
        signed_trimmed.inputs[0].witness_utxo = None;
        signed_trimmed.inputs[0].non_witness_utxo = None;
        signed_trimmed.inputs[0].bip32_derivation.clear();
        signed_trimmed.outputs[1].bip32_derivation.clear();

        let mut combined = combine_signed_psbt_with_expected(&signed_trimmed, &expected)
            .expect("trimmed signed PSBT must combine cleanly with expected unsigned PSBT");
        let summary = inspect_and_verify_psbt(&mut combined, Some(&keys), None, &policy).unwrap();
        assert_eq!(summary.fee_sats, 1_000);
        let tx = finalize_psbt(&mut combined).unwrap();
        assert_eq!(tx.compute_txid(), expected.unsigned_tx.compute_txid());

        // 1. Tampered output destination rejected
        let mut tampered_addr = signed_trimmed.clone();
        tampered_addr.unsigned_tx.output[0].script_pubkey =
            keys.derive_script_pubkey(Bip84Chain::External, 77).unwrap();
        assert!(combine_signed_psbt_with_expected(&tampered_addr, &expected).is_err());

        // 2. Tampered locktime rejected
        let mut tampered_locktime = signed_trimmed.clone();
        tampered_locktime.unsigned_tx.lock_time = LockTime::from_height(880_000).unwrap();
        assert!(combine_signed_psbt_with_expected(&tampered_locktime, &expected).is_err());

        // 3. Conflicting Some(witness_utxo) on returned PSBT rejected
        let mut conflicting_utxo = signed_trimmed;
        conflicting_utxo.inputs[0].witness_utxo = Some(TxOut {
            value: Amount::from_sat(999_999),
            script_pubkey: prev_tx.output[0].script_pubkey.clone(),
        });
        assert!(combine_signed_psbt_with_expected(&conflicting_utxo, &expected).is_err());

        // 4. Trimmed NIP-BC P2TR signed PSBT (as returned by external NIP-55 signers) also combines cleanly
        let mut sk = [0u8; 32];
        sk[31] = 0x0b;
        let nipbc_key = NipBcTaprootKey::from_nostr_secret_key(&sk).unwrap();
        let tr_unsigned = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_str(&"66".repeat(32)).unwrap(), 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            }],
            output: vec![TxOut {
                value: Amount::from_sat(49_000),
                script_pubkey: keys.derive_script_pubkey(Bip84Chain::External, 3).unwrap(),
            }],
        };
        let mut tr_expected = Psbt::from_unsigned_tx(tr_unsigned).unwrap();
        tr_expected.inputs[0].witness_utxo = Some(TxOut {
            value: Amount::from_sat(50_000),
            script_pubkey: nipbc_key.script_pubkey().clone(),
        });
        tr_expected.inputs[0].tap_internal_key = Some(nipbc_key.internal_pubkey());

        let mut tr_signed_trimmed = tr_expected.clone();
        sign_psbt(&mut tr_signed_trimmed, None, Some(&nipbc_key), &policy).unwrap();
        tr_signed_trimmed.inputs[0].witness_utxo = None;
        tr_signed_trimmed.inputs[0].tap_internal_key = None;

        let mut tr_combined =
            combine_signed_psbt_with_expected(&tr_signed_trimmed, &tr_expected)
                .expect("trimmed P2TR signed PSBT must combine cleanly with expected unsigned PSBT");
        let tr_summary =
            inspect_and_verify_psbt(&mut tr_combined, None, Some(nipbc_key.watch_only()), &policy)
                .unwrap();
        assert_eq!(tr_summary.fee_sats, 1_000);
        let tr_tx = finalize_psbt(&mut tr_combined).unwrap();
        assert_eq!(tr_tx.compute_txid(), tr_expected.unsigned_tx.compute_txid());
    }
}
