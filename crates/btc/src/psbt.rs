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

fn estimate_finalized_vbytes(psbt: &Psbt) -> usize {
    // Base tx overhead: 4 version + 1 segwit marker/flag (~0.5 vB) + varints + 4 locktime ~= 11 vB
    let mut vbytes: usize = 11;
    for inp in &psbt.inputs {
        let spk_opt = inp
            .witness_utxo
            .as_ref()
            .map(|u| &u.script_pubkey)
            .or_else(|| {
                inp.non_witness_utxo
                    .as_ref()
                    .and_then(|tx| tx.output.first().map(|o| &o.script_pubkey))
            });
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

/// Perform zero-trust cryptographic verification of a BIP-174 PSBT.
///
/// Backfills `[0, 0, 0, 0]` master fingerprints ONLY after local key re-derivation confirms
/// the exact `scriptPubKey`. Hard-rejects fake change claims, out-of-window change indices,
/// `non_witness_utxo` mismatches, negative fees, and fee ceiling violations.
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
    let zero_fp = Fingerprint::from(ZERO_FINGERPRINT);
    let mut backfilled_zero_fingerprints = 0usize;

    let mut verified_inputs = Vec::with_capacity(psbt.inputs.len());
    let mut total_input_sats: u64 = 0;

    for idx in 0..psbt.inputs.len() {
        let tx_in = &psbt.unsigned_tx.input[idx];
        let outpoint = tx_in.previous_output;
        let psbt_in = &mut psbt.inputs[idx];

        let has_non_witness_utxo = psbt_in.non_witness_utxo.is_some();
        let mut non_witness_utxo_verified = false;

        let resolved_utxo: TxOut = if let Some(ref prev_tx) = psbt_in.non_witness_utxo {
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
                })?
                .clone();
            if let Some(ref wit_utxo) = psbt_in.witness_utxo
                && (wit_utxo.value != prev_out.value
                    || wit_utxo.script_pubkey != prev_out.script_pubkey)
            {
                return Err(BtcError::PsbtVerificationFailed(format!(
                    "input #{idx} witness_utxo disagrees with non_witness_utxo (possible fee-drain attack)"
                )));
            }
            non_witness_utxo_verified = true;
            prev_out
        } else if let Some(ref wit_utxo) = psbt_in.witness_utxo {
            wit_utxo.clone()
        } else {
            return Err(BtcError::PsbtVerificationFailed(format!(
                "input #{idx} missing both witness_utxo and non_witness_utxo"
            )));
        };

        let val_sats = resolved_utxo.value.to_sat();
        total_input_sats = total_input_sats
            .checked_add(val_sats)
            .ok_or_else(|| BtcError::PsbtVerificationFailed("input value overflow".into()))?;

        let mut verified_derivation: Option<UtxoDerivation> = None;

        // Verify BIP-84 derivation claims on this input (never trust metadata without re-deriving!)
        if let Some(fk) = funding_keys {
            let our_fp_val = fk.fingerprint();
            let mut backfill_keys = Vec::new();
            for (&pk, (fp, path)) in &psbt_in.bip32_derivation {
                if *fp == our_fp_val || *fp == zero_fp {
                    let Some((chain, child_idx)) = Bip84WalletKeys::parse_bip84_path(path) else {
                        if *fp == our_fp_val {
                            return Err(BtcError::PsbtVerificationFailed(format!(
                                "input #{idx} claims our master fingerprint with non-BIP-84 path {path}"
                            )));
                        }
                        continue;
                    };
                    let derived_pk = fk.derive_pubkey(chain, child_idx)?;
                    let derived_spk = fk.derive_script_pubkey(chain, child_idx)?;
                    if derived_pk != pk || derived_spk != resolved_utxo.script_pubkey {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "input #{idx} bip32_derivation does not match derived BIP-84 key/script at {path}"
                        )));
                    }
                    verified_derivation = Some(UtxoDerivation::Bip84 {
                        chain,
                        index: child_idx,
                    });
                    if *fp == zero_fp {
                        backfill_keys.push(pk);
                    }
                }
            }
            for pk in backfill_keys {
                if let Some((fp, _)) = psbt_in.bip32_derivation.get_mut(&pk) {
                    *fp = our_fp_val;
                    backfilled_zero_fingerprints += 1;
                }
            }
        }

        // Verify NIP-BC Taproot ownership on this input
        if verified_derivation.is_none()
            && let Some(watch) = nipbc_watch
            && resolved_utxo.script_pubkey == *watch.script_pubkey()
        {
            if let Some(claimed_internal) = psbt_in.tap_internal_key
                && claimed_internal != watch.internal_pubkey
            {
                return Err(BtcError::PsbtVerificationFailed(format!(
                    "input #{idx} tap_internal_key does not match NIP-BC internal pubkey"
                )));
            }
            verified_derivation = Some(UtxoDerivation::NipBcTaproot);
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

    // Verify outputs with strict zero-trust fake-change hard-rejection!
    let mut verified_outputs = Vec::with_capacity(psbt.outputs.len());
    let mut total_output_sats: u64 = 0;
    let mut external_spend_sats: u64 = 0;
    let mut verified_change_sats: u64 = 0;
    let max_change_allowed = policy
        .next_change_index
        .saturating_add(DEFAULT_GAP_LIMIT);

    for idx in 0..psbt.outputs.len() {
        let tx_out = &psbt.unsigned_tx.output[idx];
        let psbt_out = &mut psbt.outputs[idx];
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
            let mut backfill_keys = Vec::new();
            for (&pk, (fp, path)) in &psbt_out.bip32_derivation {
                if *fp == our_fp_val || *fp == zero_fp {
                    claimed_is_ours = true;
                    let Some((chain, child_idx)) = Bip84WalletKeys::parse_bip84_path(path) else {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "output #{idx} claims wallet fingerprint with non-BIP-84 derivation path {path}"
                        )));
                    };
                    let derived_pk = fk.derive_pubkey(chain, child_idx)?;
                    let derived_spk = fk.derive_script_pubkey(chain, child_idx)?;
                    if derived_pk != pk || derived_spk != tx_out.script_pubkey {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "FAKE CHANGE REJECTED: output #{idx} claims our wallet at {path} but scriptPubKey does not match our derived BIP-84 key"
                        )));
                    }
                    if chain == Bip84Chain::Change && child_idx >= max_change_allowed {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "FAKE CHANGE REJECTED: output #{idx} change index {child_idx} exceeds allowed gap window ({max_change_allowed})"
                        )));
                    }
                    if *fp == zero_fp {
                        backfill_keys.push(pk);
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
            for pk in backfill_keys {
                if let Some((fp, _)) = psbt_out.bip32_derivation.get_mut(&pk) {
                    *fp = our_fp_val;
                    backfilled_zero_fingerprints += 1;
                }
            }
        }

        // Check NIP-BC Taproot output claims / self-sends
        if let Some(watch) = nipbc_watch {
            if let Some(claimed_internal) = psbt_out.tap_internal_key {
                if claimed_internal == watch.internal_pubkey {
                    claimed_is_ours = true;
                    if tx_out.script_pubkey != *watch.script_pubkey() {
                        return Err(BtcError::PsbtVerificationFailed(format!(
                            "FAKE CHANGE REJECTED: output #{idx} claims NIP-BC internal key with mismatched scriptPubKey"
                        )));
                    }
                    verified_is_ours_receive = true;
                    verified_derivation = Some(VerifiedOutputDerivation::NipBcTaproot);
                }
            } else if verified_derivation.is_none()
                && tx_out.script_pubkey == *watch.script_pubkey()
            {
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
/// - BIP-84 P2WPKH inputs: BIP-143 sighash + RFC 6979 ECDSA with explicit Low-S `.normalize_s()`.
/// - NIP-BC P2TR inputs: BIP-341 key-path Schnorr signature (`TapSighashType::Default`).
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

    let prevouts: Vec<TxOut> = psbt
        .inputs
        .iter()
        .enumerate()
        .map(|(idx, inp)| {
            if let Some(ref wu) = inp.witness_utxo {
                Ok(wu.clone())
            } else if let Some(ref nwu) = inp.non_witness_utxo {
                let vout = psbt.unsigned_tx.input[idx].previous_output.vout as usize;
                nwu.output.get(vout).cloned().ok_or_else(|| {
                    BtcError::InvalidPsbt(format!("missing vout {vout} on input #{idx}"))
                })
            } else {
                Err(BtcError::InvalidPsbt(format!(
                    "missing prevout on input #{idx}"
                )))
            }
        })
        .collect::<BtcResult<Vec<_>>>()?;

    let secp = secp_context();
    let unsigned_tx = psbt.unsigned_tx.clone();
    let mut sighash_cache = SighashCache::new(&unsigned_tx);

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
                        BtcError::InvalidPsbt(format!("invalid ECDSA sighash type on input #{idx}: {e}"))
                    })?,
                    None => EcdsaSighashType::All,
                };
                let sighash = sighash_cache
                    .p2wpkh_signature_hash(
                        idx,
                        &prevouts[idx].script_pubkey,
                        prevouts[idx].value,
                        sighash_ty,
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
                        sighash_type: sighash_ty,
                    },
                );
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
            }
        }
    }

    Ok(summary)
}

/// Finalize every signed P2WPKH and P2TR key-path input in `psbt` and extract the
/// broadcastable consensus [`Transaction`].
pub fn finalize_psbt(psbt: &mut Psbt) -> BtcResult<Transaction> {
    for (idx, inp) in psbt.inputs.iter_mut().enumerate() {
        if inp.final_script_witness.is_some() || inp.final_script_sig.is_some() {
            continue;
        }
        if let Some(tap_sig) = inp.tap_key_sig {
            inp.final_script_witness = Some(Witness::from_slice(&[tap_sig.to_vec()]));
            inp.tap_key_sig = None;
            inp.tap_internal_key = None;
            inp.tap_merkle_root = None;
            inp.tap_key_origins.clear();
            inp.bip32_derivation.clear();
            inp.sighash_type = None;
            continue;
        }
        if inp.partial_sigs.len() == 1 {
            let is_p2wpkh = inp
                .witness_utxo
                .as_ref()
                .is_some_and(|u| u.script_pubkey.is_p2wpkh());
            if is_p2wpkh {
                let (pk, sig) = inp
                    .partial_sigs
                    .iter()
                    .next()
                    .map(|(&k, &v)| (k, v))
                    .expect("len == 1");
                inp.final_script_witness = Some(Witness::p2wpkh(&sig, &pk.inner));
                inp.partial_sigs.clear();
                inp.bip32_derivation.clear();
                inp.sighash_type = None;
                continue;
            }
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
}
