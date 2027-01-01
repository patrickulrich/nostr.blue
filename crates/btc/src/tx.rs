//! Bitcoin L1 Transaction Builder, Coin Selection, Exact `vsize()` Fees,
//! Sub-Dust Change Absorption, `FEE_ABOVE_PREVIEW` Spike Guard, RBF, CPFP,
//! 1-Click NIP-BC → Funding Key Sweep, and Write-Ahead Spend Locks.

use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;

use bitcoin::absolute::LockTime;
use bitcoin::consensus::encode as consensus_encode;
use bitcoin::psbt::Psbt;
use bitcoin::transaction::Version;
use bitcoin::{Address, Amount, Network, OutPoint, Script, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Txid, Witness};
use serde::{Deserialize, Serialize};

use crate::esplora::{BroadcastOutcome, EsploraClient, EsploraHttpTransport};
use crate::hd::{Bip84Chain, Bip84WalletKeys};
use crate::psbt::{
    decode_psbt_any, encode_psbt_base64, finalize_psbt, inspect_and_verify_psbt, sign_psbt,
    PsbtVerifyPolicy,
};
use crate::silent_payments::{
    decode_silent_payment_address, derive_silent_payment_outputs, SilentPaymentInputKey,
    SilentPaymentOutpoint, SilentPaymentRecipient,
};
use crate::taproot::{NipBcTaprootKey, NipBcTaprootWatchOnly};
use crate::{BtcError, BtcResult};

/// Standard Bitcoin dust floor for P2WPKH (`bc1q…`).
pub const DUST_P2WPKH_SATS: u64 = 294;
/// Standard Bitcoin dust floor for P2TR (`bc1p…`).
pub const DUST_P2TR_SATS: u64 = 330;
/// Standard Bitcoin dust floor for P2WSH (`bc1q…`, 32-byte witness program).
pub const DUST_P2WSH_SATS: u64 = 330;
/// Standard Bitcoin dust floor for P2PKH (`1…`).
pub const DUST_P2PKH_SATS: u64 = 546;
/// Standard Bitcoin dust floor for P2SH (`3…`).
pub const DUST_P2SH_SATS: u64 = 546;

/// Active Bitcoin L1 sub-wallet mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalletMode {
    /// Unified Funding Key BIP-84 Native SegWit v0 (`bc1q…`).
    FundingKeySegwit,
    /// Deterministic Nostr-Key BIP-341 Taproot (`bc1p…`).
    NipBcTaproot,
}

impl WalletMode {
    pub const fn change_dust_floor_sats(self) -> u64 {
        match self {
            Self::FundingKeySegwit => DUST_P2WPKH_SATS,
            Self::NipBcTaproot => DUST_P2TR_SATS,
        }
    }
}

/// Derivation metadata tagging every UTXO tracked by the dual Bitcoin L1 engine.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UtxoDerivation {
    Bip84 { chain: Bip84Chain, index: u32 },
    NipBcTaproot,
}

/// Tracked Bitcoin L1 unspent transaction output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtcUtxo {
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
    pub script_pubkey_hex: String,
    pub address: String,
    pub confirmed: bool,
    pub block_height: Option<u64>,
    pub derivation: UtxoDerivation,
    #[serde(default)]
    pub frozen: bool,
    #[serde(default)]
    pub label: Option<String>,
}

impl BtcUtxo {
    pub fn outpoint_key(&self) -> String {
        format!("{}:{}", self.txid.to_ascii_lowercase(), self.vout)
    }

    pub fn to_outpoint(&self) -> BtcResult<OutPoint> {
        let txid = Txid::from_str(self.txid.trim())
            .map_err(|e| BtcError::InvalidTransaction(format!("invalid UTXO txid: {e}")))?;
        Ok(OutPoint::new(txid, self.vout))
    }

    pub fn to_txout(&self) -> BtcResult<TxOut> {
        let bytes = hex::decode(self.script_pubkey_hex.trim())
            .map_err(|e| BtcError::InvalidTransaction(format!("invalid UTXO script hex: {e}")))?;
        Ok(TxOut {
            value: Amount::from_sat(self.value_sats),
            script_pubkey: ScriptBuf::from_bytes(bytes),
        })
    }
}

/// Write-ahead lock entry preventing double-spend of UTXOs committed to an in-flight broadcast.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendLockEntry {
    pub txid: String,
    pub outpoints: Vec<String>,
    pub locked_at_secs: u64,
    pub ambiguous: bool,
}

/// Write-ahead spend-lock table persisting active UTXO reservations across syncs/restarts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendLockTable {
    #[serde(default)]
    pub entries: BTreeMap<String, SpendLockEntry>,
}

impl SpendLockTable {
    /// Atomically reserve `outpoints` for `txid`; rejects if any outpoint is already locked by another tx.
    pub fn lock_outpoints(
        &mut self,
        txid: &str,
        outpoints: Vec<String>,
        now_secs: u64,
    ) -> BtcResult<()> {
        let norm_txid = txid.trim().to_ascii_lowercase();
        for op in &outpoints {
            if let Some(holder) = self.entries.values().find(|e| {
                e.txid != norm_txid && e.outpoints.iter().any(|existing| existing == op)
            }) {
                return Err(BtcError::UtxoLocked(format!(
                    "outpoint {op} is already reserved by pending tx {}",
                    holder.txid
                )));
            }
        }
        self.entries.insert(
            norm_txid.clone(),
            SpendLockEntry {
                txid: norm_txid,
                outpoints,
                locked_at_secs: now_secs,
                ambiguous: false,
            },
        );
        Ok(())
    }

    /// Atomically transfer a spend lock from an unconfirmed RBF transaction (`old_txid`) to its
    /// replacement (`new_txid`), permitting outpoints currently owned by `old_txid` while still
    /// rejecting any outpoint locked by an unrelated transaction.
    pub fn replace_tx_lock(
        &mut self,
        old_txid: &str,
        new_txid: &str,
        outpoints: Vec<String>,
        now_secs: u64,
    ) -> BtcResult<()> {
        let norm_old = old_txid.trim().to_ascii_lowercase();
        let norm_new = new_txid.trim().to_ascii_lowercase();
        for op in &outpoints {
            if let Some(holder) = self.entries.values().find(|e| {
                e.txid != norm_old
                    && e.txid != norm_new
                    && e.outpoints.iter().any(|existing| existing == op)
            }) {
                return Err(BtcError::UtxoLocked(format!(
                    "outpoint {op} is already reserved by pending tx {}",
                    holder.txid
                )));
            }
        }
        if norm_old != norm_new {
            self.entries.remove(&norm_old);
        }
        self.entries.insert(
            norm_new.clone(),
            SpendLockEntry {
                txid: norm_new,
                outpoints,
                locked_at_secs: now_secs,
                ambiguous: false,
            },
        );
        Ok(())
    }

    pub fn mark_ambiguous(&mut self, txid: &str) {
        let norm = txid.trim().to_ascii_lowercase();
        if let Some(entry) = self.entries.get_mut(&norm) {
            entry.ambiguous = true;
        }
    }

    pub fn release_tx(&mut self, txid: &str) {
        self.entries.remove(&txid.trim().to_ascii_lowercase());
    }

    pub fn is_locked(&self, outpoint_key: &str) -> bool {
        self.entries
            .values()
            .any(|e| e.outpoints.iter().any(|op| op == outpoint_key))
    }

    pub fn locked_outpoints(&self) -> HashSet<String> {
        self.entries
            .values()
            .flat_map(|e| e.outpoints.iter().cloned())
            .collect()
    }
}

/// Recipient entry passed to [`build_send_plan`].
///
/// Supports standard mainnet addresses (`bc1q…`, `bc1p…`, `1…`, `3…`) AND BIP-352 Silent Payment
/// addresses (`sp1…`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendRecipient {
    pub address: String,
    pub amount_sats: u64,
}

/// Resolved recipient output inside a [`SendPlanPreview`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedOutput {
    pub original_target: String,
    pub resolved_address: String,
    pub script_pubkey_hex: String,
    pub amount_sats: u64,
    pub is_silent_payment: bool,
}

/// Deterministic pre-send preview consumed by `PreSendReviewModal` and validated against
/// `FEE_ABOVE_PREVIEW` during signing/finalization.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SendPlanPreview {
    pub wallet_mode: WalletMode,
    pub selected_inputs: Vec<BtcUtxo>,
    pub resolved_outputs: Vec<PlannedOutput>,
    pub total_input_sats: u64,
    pub recipient_total_sats: u64,
    pub change_sats: u64,
    pub change_address: Option<String>,
    pub change_index: Option<u32>,
    pub fee_sats: u64,
    pub vbytes: usize,
    pub effective_fee_rate: f64,
    pub absorbed_dust_sats: u64,
    pub is_rbf_enabled: bool,
    pub uses_silent_payment: bool,
    pub unsigned_psbt_base64: String,
}

/// Finalized, signed, broadcast-ready Bitcoin transaction.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignedBtcTx {
    pub txid: String,
    pub raw_hex: String,
    pub fee_sats: u64,
    pub vbytes: usize,
    pub effective_fee_rate: f64,
    pub spent_outpoints: Vec<String>,
}

/// Compute Bitcoin Core's standard script-aware dust floor in satoshis.
pub fn dust_floor_for_script(script: &Script) -> u64 {
    if script.is_p2wpkh() {
        DUST_P2WPKH_SATS
    } else if script.is_p2tr() || script.is_p2wsh() {
        DUST_P2TR_SATS
    } else {
        DUST_P2PKH_SATS
    }
}

enum ParsedRecipientTarget {
    Standard {
        canonical: String,
        script_pubkey: ScriptBuf,
        dust_floor: u64,
    },
    SilentPayment {
        canonical: String,
        scan_pubkey: [u8; 33],
        spend_pubkey: [u8; 33],
    },
}

fn parse_recipient_target(addr: &str) -> BtcResult<ParsedRecipientTarget> {
    let trimmed = addr.trim();
    if trimmed.to_ascii_lowercase().starts_with("sp1") {
        let sp = decode_silent_payment_address(trimmed)?;
        return Ok(ParsedRecipientTarget::SilentPayment {
            canonical: sp.canonical,
            scan_pubkey: sp.scan_pubkey,
            spend_pubkey: sp.spend_pubkey,
        });
    }
    let parsed = Address::from_str(trimmed)
        .map_err(|e| BtcError::InvalidAddress(format!("invalid Bitcoin address '{trimmed}': {e}")))?
        .require_network(Network::Bitcoin)
        .map_err(|e| BtcError::InvalidAddress(format!("non-mainnet Bitcoin address: {e}")))?;
    let spk = parsed.script_pubkey();
    let dust_floor = dust_floor_for_script(&spk);
    Ok(ParsedRecipientTarget::Standard {
        canonical: parsed.to_string(),
        script_pubkey: spk,
        dust_floor,
    })
}

/// Measure exact finalized virtual size (`tx.vsize()`) by constructing a realistic
/// dummy-signed copy of the transaction (72-byte DER+sighash + 33-byte pubkey for P2WPKH;
/// 64-byte Schnorr signature for P2TR key-path).
fn measure_exact_dummy_vsize(
    inputs: &[BtcUtxo],
    outputs: &[TxOut],
    enable_rbf: bool,
) -> BtcResult<usize> {
    let seq = if enable_rbf {
        Sequence::ENABLE_RBF_NO_LOCKTIME
    } else {
        Sequence::MAX
    };
    let mut dummy_inputs = Vec::with_capacity(inputs.len());
    for u in inputs {
        let dummy_witness = match u.derivation {
            UtxoDerivation::Bip84 { .. } => {
                // Worst-case Low-S DER signature (72 bytes incl. sighash byte) + 33-byte compressed pubkey
                Witness::from_slice(&[&[0x30u8; 72][..], &[0x02u8; 33][..]])
            }
            UtxoDerivation::NipBcTaproot => {
                // Exact 64-byte BIP-340 Schnorr signature (`TapSighashType::Default`)
                Witness::from_slice(&[&[0x11u8; 64][..]])
            }
        };
        dummy_inputs.push(TxIn {
            previous_output: u.to_outpoint()?,
            script_sig: ScriptBuf::new(),
            sequence: seq,
            witness: dummy_witness,
        });
    }
    let dummy_tx = Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: dummy_inputs,
        output: outputs.to_vec(),
    };
    Ok(dummy_tx.vsize())
}

fn fee_for_vbytes(vbytes: usize, fee_rate_sat_vb: f64) -> u64 {
    let rate = fee_rate_sat_vb.max(1.0);
    let computed = ((vbytes as f64) * rate).ceil() as u64;
    computed.max(vbytes as u64)
}

fn resolve_outputs_for_inputs(
    parsed_targets: &[(ParsedRecipientTarget, u64)],
    selected_inputs: &[BtcUtxo],
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_key: Option<&NipBcTaprootKey>,
) -> BtcResult<(Vec<PlannedOutput>, Vec<TxOut>)> {
    let has_sp = parsed_targets
        .iter()
        .any(|(t, _)| matches!(t, ParsedRecipientTarget::SilentPayment { .. }));

    let sp_outputs = if has_sp {
        let all_ops: Vec<SilentPaymentOutpoint> = selected_inputs
            .iter()
            .map(|u| SilentPaymentOutpoint {
                txid_display_hex: u.txid.clone(),
                vout: u.vout,
            })
            .collect();
        let mut eligible_keys = Vec::with_capacity(selected_inputs.len());
        for u in selected_inputs {
            match u.derivation {
                UtxoDerivation::Bip84 { chain, index } => {
                    let fk = funding_keys.ok_or(BtcError::WatchOnlyCannotSign)?;
                    let (sk, _) = fk.derive_signing_key(chain, index)?;
                    eligible_keys.push(SilentPaymentInputKey::p2wpkh(&u.txid, u.vout, *sk));
                }
                UtxoDerivation::NipBcTaproot => {
                    let nk = nipbc_key.ok_or(BtcError::WatchOnlyCannotSign)?;
                    eligible_keys.push(SilentPaymentInputKey::p2tr_internal(
                        &u.txid,
                        u.vout,
                        *nk.internal_secret_bytes(),
                    ));
                }
            }
        }
        let sp_recipients: Vec<SilentPaymentRecipient> = parsed_targets
            .iter()
            .filter_map(|(t, amt)| match t {
                ParsedRecipientTarget::SilentPayment {
                    canonical,
                    scan_pubkey,
                    spend_pubkey,
                } => Some(SilentPaymentRecipient {
                    address: canonical.clone(),
                    scan_pubkey: *scan_pubkey,
                    spend_pubkey: *spend_pubkey,
                    amount_sats: *amt,
                }),
                ParsedRecipientTarget::Standard { .. } => None,
            })
            .collect();
        derive_silent_payment_outputs(&all_ops, &eligible_keys, &sp_recipients)?
    } else {
        Vec::new()
    };

    let mut sp_iter = sp_outputs.into_iter();
    let mut planned = Vec::with_capacity(parsed_targets.len());
    let mut tx_outs = Vec::with_capacity(parsed_targets.len() + 1);

    for (target, amount_sats) in parsed_targets {
        match target {
            ParsedRecipientTarget::Standard {
                canonical,
                script_pubkey,
                ..
            } => {
                planned.push(PlannedOutput {
                    original_target: canonical.clone(),
                    resolved_address: canonical.clone(),
                    script_pubkey_hex: hex::encode(script_pubkey.as_bytes()),
                    amount_sats: *amount_sats,
                    is_silent_payment: false,
                });
                tx_outs.push(TxOut {
                    value: Amount::from_sat(*amount_sats),
                    script_pubkey: script_pubkey.clone(),
                });
            }
            ParsedRecipientTarget::SilentPayment { canonical, .. } => {
                let derived = sp_iter.next().ok_or_else(|| {
                    BtcError::SilentPayment("Silent Payment output count mismatch".into())
                })?;
                let spk = ScriptBuf::from_bytes(derived.script_pubkey.to_vec());
                planned.push(PlannedOutput {
                    original_target: canonical.clone(),
                    resolved_address: derived.taproot_address,
                    script_pubkey_hex: hex::encode(spk.as_bytes()),
                    amount_sats: *amount_sats,
                    is_silent_payment: true,
                });
                tx_outs.push(TxOut {
                    value: Amount::from_sat(*amount_sats),
                    script_pubkey: spk,
                });
            }
        }
    }

    Ok((planned, tx_outs))
}

#[allow(clippy::too_many_arguments)]
fn build_unsigned_psbt_for_plan(
    selected_inputs: &[BtcUtxo],
    outputs: &[TxOut],
    change_output_pos: Option<(usize, Bip84Chain, u32)>,
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_watch: Option<&NipBcTaprootWatchOnly>,
    enable_rbf: bool,
) -> BtcResult<Psbt> {
    let seq = if enable_rbf {
        Sequence::ENABLE_RBF_NO_LOCKTIME
    } else {
        Sequence::MAX
    };
    let tx_inputs: Vec<TxIn> = selected_inputs
        .iter()
        .map(|u| {
            Ok(TxIn {
                previous_output: u.to_outpoint()?,
                script_sig: ScriptBuf::new(),
                sequence: seq,
                witness: Witness::new(),
            })
        })
        .collect::<BtcResult<Vec<_>>>()?;

    let unsigned_tx = Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: tx_inputs,
        output: outputs.to_vec(),
    };
    let mut psbt = Psbt::from_unsigned_tx(unsigned_tx)
        .map_err(|e| BtcError::InvalidPsbt(format!("failed creating PSBT: {e}")))?;

    for (idx, u) in selected_inputs.iter().enumerate() {
        psbt.inputs[idx].witness_utxo = Some(u.to_txout()?);
        match u.derivation {
            UtxoDerivation::Bip84 { chain, index } => {
                if let Some(fk) = funding_keys {
                    let pk = fk.derive_pubkey(chain, index)?;
                    let path = Bip84WalletKeys::derivation_path(chain, index)?;
                    psbt.inputs[idx]
                        .bip32_derivation
                        .insert(pk, (fk.fingerprint(), path));
                }
            }
            UtxoDerivation::NipBcTaproot => {
                if let Some(watch) = nipbc_watch {
                    psbt.inputs[idx].tap_internal_key = Some(watch.internal_pubkey);
                }
            }
        }
    }

    if let Some((out_idx, chain, change_idx)) = change_output_pos
        && let Some(fk) = funding_keys
    {
        let pk = fk.derive_pubkey(chain, change_idx)?;
        let path = Bip84WalletKeys::derivation_path(chain, change_idx)?;
        psbt.outputs[out_idx]
            .bip32_derivation
            .insert(pk, (fk.fingerprint(), path));
    }

    Ok(psbt)
}

/// Filter spendable UTXOs (unfrozen, unlocked, matching wallet mode) and sort deterministically
/// (confirmed first, largest value first, deterministic outpoint tie-breaker).
fn collect_spendable_utxos(
    utxos: &[BtcUtxo],
    wallet_mode: WalletMode,
    spend_locks: &SpendLockTable,
) -> Vec<BtcUtxo> {
    let mut candidates: Vec<BtcUtxo> = utxos
        .iter()
        .filter(|u| !u.frozen && !spend_locks.is_locked(&u.outpoint_key()))
        .filter(|u| {
            matches!(
                (wallet_mode, &u.derivation),
                (WalletMode::FundingKeySegwit, UtxoDerivation::Bip84 { .. })
                    | (WalletMode::NipBcTaproot, UtxoDerivation::NipBcTaproot)
            )
        })
        .cloned()
        .collect();
    candidates.sort_by(|a, b| {
        b.confirmed
            .cmp(&a.confirmed)
            .then_with(|| b.value_sats.cmp(&a.value_sats))
            .then_with(|| a.txid.cmp(&b.txid))
            .then_with(|| a.vout.cmp(&b.vout))
    });
    candidates
}

/// Build a complete, exact-`vsize()` [`SendPlanPreview`] (including BIP-352 Silent Payment
/// output derivation, sub-dust change absorption, and an unsigned BIP-174 PSBT).
#[allow(clippy::too_many_arguments)]
pub fn build_send_plan(
    wallet_mode: WalletMode,
    utxos: &[BtcUtxo],
    spend_locks: &SpendLockTable,
    recipients: &[SendRecipient],
    fee_rate_sat_vb: f64,
    enable_rbf: bool,
    change_index: u32,
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_watch: Option<&NipBcTaprootWatchOnly>,
    nipbc_key: Option<&NipBcTaprootKey>,
) -> BtcResult<SendPlanPreview> {
    if recipients.is_empty() {
        return Err(BtcError::InvalidArgument(
            "At least one recipient is required".into(),
        ));
    }
    if !fee_rate_sat_vb.is_finite() || fee_rate_sat_vb < 1.0 {
        return Err(BtcError::InvalidArgument(
            "Fee rate must be a finite number >= 1.0 sat/vB".into(),
        ));
    }

    let mut parsed_targets = Vec::with_capacity(recipients.len());
    let mut recipient_total_sats: u64 = 0;
    let mut uses_silent_payment = false;

    for r in recipients {
        let parsed = parse_recipient_target(&r.address)?;
        let dust_floor = match &parsed {
            ParsedRecipientTarget::Standard { dust_floor, .. } => *dust_floor,
            ParsedRecipientTarget::SilentPayment { .. } => {
                uses_silent_payment = true;
                DUST_P2TR_SATS
            }
        };
        if r.amount_sats < dust_floor {
            return Err(BtcError::DustOutput {
                amount_sats: r.amount_sats,
                dust_floor_sats: dust_floor,
            });
        }
        recipient_total_sats = recipient_total_sats
            .checked_add(r.amount_sats)
            .ok_or_else(|| BtcError::InvalidArgument("recipient total overflow".into()))?;
        parsed_targets.push((parsed, r.amount_sats));
    }

    // Determine change script/address according to wallet mode
    let (change_addr_str, change_script, change_meta): (
        String,
        ScriptBuf,
        Option<(Bip84Chain, u32)>,
    ) = match wallet_mode {
        WalletMode::FundingKeySegwit => {
            let fk = funding_keys.ok_or_else(|| {
                BtcError::InvalidArgument(
                    "FundingKeySegwit send requires Bip84WalletKeys".into(),
                )
            })?;
            let derived = fk.derive_address(Bip84Chain::Change, change_index)?;
            let spk = fk.derive_script_pubkey(Bip84Chain::Change, change_index)?;
            (
                derived.address,
                spk,
                Some((Bip84Chain::Change, change_index)),
            )
        }
        WalletMode::NipBcTaproot => {
            let watch = nipbc_watch
                .or_else(|| nipbc_key.map(NipBcTaprootKey::watch_only))
                .ok_or_else(|| {
                    BtcError::InvalidArgument(
                        "NipBcTaproot send requires NipBcTaprootWatchOnly or NipBcTaprootKey".into(),
                    )
                })?;
            (watch.address().to_string(), watch.script_pubkey().clone(), None)
        }
    };

    let candidates = collect_spendable_utxos(utxos, wallet_mode, spend_locks);
    let total_available: u64 = candidates.iter().map(|u| u.value_sats).sum();
    if candidates.is_empty() || total_available < recipient_total_sats {
        return Err(BtcError::InsufficientFunds {
            needed_sats: recipient_total_sats,
            available_sats: total_available,
        });
    }

    let change_dust_floor = wallet_mode.change_dust_floor_sats();

    // Dummy TxOuts matching exact output script lengths for coin selection vsize measurement
    let dummy_recipient_outs: Vec<TxOut> = parsed_targets
        .iter()
        .map(|(t, amt)| {
            let spk = match t {
                ParsedRecipientTarget::Standard { script_pubkey, .. } => script_pubkey.clone(),
                ParsedRecipientTarget::SilentPayment { .. } => {
                    // Exact 34-byte P2TR script length
                    let mut b = [0u8; 34];
                    b[0] = 0x51;
                    b[1] = 0x20;
                    ScriptBuf::from_bytes(b.to_vec())
                }
            };
            TxOut {
                value: Amount::from_sat(*amt),
                script_pubkey: spk,
            }
        })
        .collect();

    // Accumulate inputs until we cover recipient_total + exact dummy-signed vsize fee.
    let mut selected = Vec::new();
    let mut total_in: u64 = 0;
    let mut final_fee: u64 = 0;
    let mut final_change: u64 = 0;
    let mut absorbed_dust: u64 = 0;
    let mut funded = false;

    for utxo in &candidates {
        selected.push(utxo.clone());
        total_in = total_in.saturating_add(utxo.value_sats);

        let vbytes_no_change =
            measure_exact_dummy_vsize(&selected, &dummy_recipient_outs, enable_rbf)?;
        let fee_no_change = fee_for_vbytes(vbytes_no_change, fee_rate_sat_vb);

        let mut outs_with_change = dummy_recipient_outs.clone();
        outs_with_change.push(TxOut {
            value: Amount::from_sat(change_dust_floor),
            script_pubkey: change_script.clone(),
        });
        let vbytes_with_change =
            measure_exact_dummy_vsize(&selected, &outs_with_change, enable_rbf)?;
        let fee_with_change = fee_for_vbytes(vbytes_with_change, fee_rate_sat_vb);

        if let Some(rem_with_change) =
            total_in.checked_sub(recipient_total_sats.saturating_add(fee_with_change))
            && rem_with_change >= change_dust_floor
        {
            final_fee = fee_with_change;
            final_change = rem_with_change;
            absorbed_dust = 0;
            funded = true;
            break;
        } else if let Some(rem_no_change) =
            total_in.checked_sub(recipient_total_sats.saturating_add(fee_no_change))
        {
            // Sub-dust change absorbed cleanly into transaction fee (no unspendable dust output!).
            final_fee = fee_no_change.saturating_add(rem_no_change);
            final_change = 0;
            absorbed_dust = rem_no_change;
            funded = true;
            break;
        }
    }

    if !funded {
        let min_vbytes = measure_exact_dummy_vsize(&selected, &dummy_recipient_outs, enable_rbf)?;
        let min_fee = fee_for_vbytes(min_vbytes, fee_rate_sat_vb);
        return Err(BtcError::InsufficientFunds {
            needed_sats: recipient_total_sats.saturating_add(min_fee),
            available_sats: total_available,
        });
    }

    // Now resolve real recipient scripts (deriving BIP-352 Silent Payment outputs from `selected`!)
    let (resolved_outputs, mut tx_outs) =
        resolve_outputs_for_inputs(&parsed_targets, &selected, funding_keys, nipbc_key)?;

    let change_output_pos = if final_change > 0 {
        let pos = tx_outs.len();
        tx_outs.push(TxOut {
            value: Amount::from_sat(final_change),
            script_pubkey: change_script,
        });
        change_meta.map(|(chain, idx)| (pos, chain, idx))
    } else {
        None
    };

    // Re-measure exact dummy vsize with real resolved outputs (guarantees identical byte count)
    let final_vbytes = measure_exact_dummy_vsize(&selected, &tx_outs, enable_rbf)?;

    let psbt = build_unsigned_psbt_for_plan(
        &selected,
        &tx_outs,
        change_output_pos,
        funding_keys,
        nipbc_watch.or_else(|| nipbc_key.map(NipBcTaprootKey::watch_only)),
        enable_rbf,
    )?;

    let effective_fee_rate = (final_fee as f64) / (final_vbytes.max(1) as f64);

    Ok(SendPlanPreview {
        wallet_mode,
        selected_inputs: selected,
        resolved_outputs,
        total_input_sats: total_in,
        recipient_total_sats,
        change_sats: final_change,
        change_address: (final_change > 0).then_some(change_addr_str),
        change_index: if final_change > 0 && wallet_mode == WalletMode::FundingKeySegwit {
            Some(change_index)
        } else {
            None
        },
        fee_sats: final_fee,
        vbytes: final_vbytes,
        effective_fee_rate,
        absorbed_dust_sats: absorbed_dust,
        is_rbf_enabled: enable_rbf,
        uses_silent_payment,
        unsigned_psbt_base64: encode_psbt_base64(&psbt),
    })
}

/// Sign and finalize an approved [`SendPlanPreview`], enforcing the strict `FEE_ABOVE_PREVIEW`
/// spike guard so a transaction can NEVER sign/broadcast a higher fee than the user approved.
pub fn sign_and_finalize_send_plan(
    preview: &SendPlanPreview,
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_key: Option<&NipBcTaprootKey>,
    policy: &PsbtVerifyPolicy,
) -> BtcResult<SignedBtcTx> {
    let mut psbt = decode_psbt_any(&preview.unsigned_psbt_base64)?;

    // Check watch-only guard before signing
    match preview.wallet_mode {
        WalletMode::FundingKeySegwit if funding_keys.is_none() => {
            return Err(BtcError::WatchOnlyCannotSign);
        }
        WalletMode::NipBcTaproot if nipbc_key.is_none() => {
            return Err(BtcError::WatchOnlyCannotSign);
        }
        _ => {}
    }

    let summary = inspect_and_verify_psbt(
        &mut psbt,
        funding_keys,
        nipbc_key.map(NipBcTaprootKey::watch_only),
        policy,
    )?;

    if summary.fee_sats > preview.fee_sats {
        return Err(BtcError::FeeAbovePreview {
            preview_fee_sats: preview.fee_sats,
            actual_fee_sats: summary.fee_sats,
        });
    }

    sign_psbt(&mut psbt, funding_keys, nipbc_key, policy)?;
    let tx = finalize_psbt(&mut psbt)?;
    let actual_vbytes = tx.vsize();
    let txid = tx.compute_txid().to_string();
    let raw_hex = consensus_encode::serialize_hex(&tx);
    let spent_outpoints = preview
        .selected_inputs
        .iter()
        .map(BtcUtxo::outpoint_key)
        .collect();

    Ok(SignedBtcTx {
        txid,
        raw_hex,
        fee_sats: summary.fee_sats,
        vbytes: actual_vbytes,
        effective_fee_rate: (summary.fee_sats as f64) / (actual_vbytes.max(1) as f64),
        spent_outpoints,
    })
}

/// Build a 1-click sweep preview draining ALL spendable UTXOs of `source_mode`
/// (e.g., `NIP-BC Taproot bc1p… → Funding Key SegWit bc1q…`) into `destination_address`.
pub fn build_sweep_plan(
    source_mode: WalletMode,
    utxos: &[BtcUtxo],
    spend_locks: &SpendLockTable,
    destination_address: &str,
    fee_rate_sat_vb: f64,
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_watch: Option<&NipBcTaprootWatchOnly>,
) -> BtcResult<SendPlanPreview> {
    if !fee_rate_sat_vb.is_finite() || fee_rate_sat_vb < 1.0 {
        return Err(BtcError::InvalidArgument(
            "Fee rate must be a finite number >= 1.0 sat/vB".into(),
        ));
    }
    let parsed_dest = parse_recipient_target(destination_address)?;
    let (dest_canonical, dest_spk, dest_dust) = match parsed_dest {
        ParsedRecipientTarget::Standard {
            canonical,
            script_pubkey,
            dust_floor,
        } => (canonical, script_pubkey, dust_floor),
        ParsedRecipientTarget::SilentPayment { .. } => {
            return Err(BtcError::InvalidAddress(
                "Sweep destination must be a standard on-chain address (e.g. Funding Key bc1q…)"
                    .into(),
            ));
        }
    };

    let selected = collect_spendable_utxos(utxos, source_mode, spend_locks);
    if selected.is_empty() {
        return Err(BtcError::InsufficientFunds {
            needed_sats: dest_dust,
            available_sats: 0,
        });
    }
    let total_in: u64 = selected.iter().map(|u| u.value_sats).sum();
    let probe_out = vec![TxOut {
        value: Amount::from_sat(total_in),
        script_pubkey: dest_spk.clone(),
    }];
    let vbytes = measure_exact_dummy_vsize(&selected, &probe_out, true)?;
    let fee_sats = fee_for_vbytes(vbytes, fee_rate_sat_vb);
    let sweep_sats = total_in
        .checked_sub(fee_sats)
        .ok_or(BtcError::InsufficientFunds {
            needed_sats: fee_sats.saturating_add(dest_dust),
            available_sats: total_in,
        })?;
    if sweep_sats < dest_dust {
        return Err(BtcError::DustOutput {
            amount_sats: sweep_sats,
            dust_floor_sats: dest_dust,
        });
    }

    let final_outs = vec![TxOut {
        value: Amount::from_sat(sweep_sats),
        script_pubkey: dest_spk.clone(),
    }];
    let psbt = build_unsigned_psbt_for_plan(
        &selected,
        &final_outs,
        None,
        funding_keys,
        nipbc_watch,
        true,
    )?;

    Ok(SendPlanPreview {
        wallet_mode: source_mode,
        selected_inputs: selected,
        resolved_outputs: vec![PlannedOutput {
            original_target: dest_canonical.clone(),
            resolved_address: dest_canonical,
            script_pubkey_hex: hex::encode(dest_spk.as_bytes()),
            amount_sats: sweep_sats,
            is_silent_payment: false,
        }],
        total_input_sats: total_in,
        recipient_total_sats: sweep_sats,
        change_sats: 0,
        change_address: None,
        change_index: None,
        fee_sats,
        vbytes,
        effective_fee_rate: (fee_sats as f64) / (vbytes.max(1) as f64),
        absorbed_dust_sats: 0,
        is_rbf_enabled: true,
        uses_silent_payment: false,
        unsigned_psbt_base64: encode_psbt_base64(&psbt),
    })
}

/// Convenience 1-click sweep helper that builds, signs, and finalizes a sweep transaction.
#[allow(clippy::too_many_arguments)]
pub fn build_sweep_tx(
    source_mode: WalletMode,
    utxos: &[BtcUtxo],
    spend_locks: &SpendLockTable,
    destination_address: &str,
    fee_rate_sat_vb: f64,
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_key: Option<&NipBcTaprootKey>,
    policy: &PsbtVerifyPolicy,
) -> BtcResult<(SendPlanPreview, SignedBtcTx)> {
    let preview = build_sweep_plan(
        source_mode,
        utxos,
        spend_locks,
        destination_address,
        fee_rate_sat_vb,
        funding_keys,
        nipbc_key.map(NipBcTaprootKey::watch_only),
    )?;
    let signed = sign_and_finalize_send_plan(&preview, funding_keys, nipbc_key, policy)?;
    Ok((preview, signed))
}

/// Build an opt-in BIP-125 Replace-By-Fee (RBF) fee-bump preview for an unconfirmed transaction.
///
/// Enforces:
/// - Original transaction MUST signal RBF (`sequence <= 0xfffffffd` on at least one input).
/// - `new_fee_rate_sat_vb` MUST strictly exceed the original effective fee rate.
/// - New fee MUST satisfy BIP-125 Rule 4 (`new_fee_sats >= old_fee_sats + new_vbytes`).
/// - When `uses_silent_payment == true`, strictly forbids adding `extra_utxos` (changing the input
///   set invalidates BIP-352 derived outputs); only deducting from an existing change output is
///   permitted, otherwise fails closed guiding the user to CPFP.
/// - When `change_output_index` is `None`, derives a fresh fallback change script from
///   `funding_keys` + `fallback_change_index` (BIP-84) or `nipbc_watch` (NIP-BC) and propagates
///   its `change_index` into PSBT derivation metadata; enforces the hard invariant
///   `absorbed_dust < change_dust_floor` fail-closed so extra-UTXO surplus is never burned as fees.
#[allow(clippy::too_many_arguments)]
pub fn build_rbf_bump(
    original_tx_hex: &str,
    original_inputs: &[BtcUtxo],
    wallet_mode: WalletMode,
    new_fee_rate_sat_vb: f64,
    change_output_index: Option<usize>,
    change_index: Option<u32>,
    fallback_change_index: Option<u32>,
    uses_silent_payment: bool,
    extra_utxos: &[BtcUtxo],
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_watch: Option<&NipBcTaprootWatchOnly>,
) -> BtcResult<SendPlanPreview> {
    if !new_fee_rate_sat_vb.is_finite() || new_fee_rate_sat_vb < 1.0 {
        return Err(BtcError::InvalidArgument(
            "RBF new fee rate must be >= 1.0 sat/vB".into(),
        ));
    }
    let raw_bytes = hex::decode(original_tx_hex.trim())
        .map_err(|e| BtcError::InvalidTransaction(format!("invalid original tx hex: {e}")))?;
    let orig_tx: Transaction = consensus_encode::deserialize(&raw_bytes)
        .map_err(|e| BtcError::InvalidTransaction(format!("invalid original tx: {e}")))?;

    if !orig_tx.input.iter().any(|i| i.sequence.is_rbf()) {
        return Err(BtcError::InvalidTransaction(
            "Original transaction does not signal BIP-125 RBF (sequence > 0xfffffffd)".into(),
        ));
    }
    if original_inputs.len() != orig_tx.input.len() {
        return Err(BtcError::InvalidArgument(
            "original_inputs length must match original transaction inputs".into(),
        ));
    }

    let orig_in_total: u64 = original_inputs.iter().map(|u| u.value_sats).sum();
    let orig_out_total: u64 = orig_tx.output.iter().map(|o| o.value.to_sat()).sum();
    let orig_fee_sats = orig_in_total
        .checked_sub(orig_out_total)
        .ok_or_else(|| BtcError::InvalidTransaction("original tx outputs exceed inputs".into()))?;
    let orig_vbytes = orig_tx.vsize().max(1);
    let orig_rate = (orig_fee_sats as f64) / (orig_vbytes as f64);
    if new_fee_rate_sat_vb <= orig_rate {
        return Err(BtcError::InvalidArgument(format!(
            "RBF new fee rate ({new_fee_rate_sat_vb:.2} sat/vB) must exceed original ({orig_rate:.2} sat/vB)"
        )));
    }

    if uses_silent_payment && change_output_index.is_none() {
        return Err(BtcError::InvalidTransaction(
            "Cannot RBF-bump a BIP-352 Silent Payment transaction without a change output: adding extra inputs invalidates derived Silent Payment outputs. Use CPFP (Child-Pays-For-Parent) instead.".into(),
        ));
    }

    let change_dust_floor = wallet_mode.change_dust_floor_sats();
    let mut selected_inputs = original_inputs.to_vec();
    let mut outputs = orig_tx.output.clone();

    let (mut current_change_idx, change_script_opt, effective_change_index): (
        Option<usize>,
        Option<ScriptBuf>,
        Option<u32>,
    ) = match change_output_index {
        Some(idx) if idx < outputs.len() => (
            Some(idx),
            Some(outputs[idx].script_pubkey.clone()),
            change_index,
        ),
        Some(_) => {
            return Err(BtcError::InvalidArgument(
                "change_output_index out of bounds".into(),
            ));
        }
        None => match wallet_mode {
            WalletMode::FundingKeySegwit => {
                if let (Some(fk), Some(fb_idx)) =
                    (funding_keys, fallback_change_index.or(change_index))
                {
                    let spk = fk.derive_script_pubkey(Bip84Chain::Change, fb_idx)?;
                    (None, Some(spk), Some(fb_idx))
                } else {
                    (None, None, None)
                }
            }
            WalletMode::NipBcTaproot => {
                if let Some(watch) = nipbc_watch {
                    (None, Some(watch.script_pubkey().clone()), None)
                } else {
                    (None, None, None)
                }
            }
        },
    };

    // Determine fixed recipient outputs (all outputs except optional change output)
    let recipient_outputs: Vec<TxOut> = outputs
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != current_change_idx)
        .map(|(_, o)| o.clone())
        .collect();
    let recipient_total: u64 = recipient_outputs.iter().map(|o| o.value.to_sat()).sum();

    // Filter eligible extra UTXOs defensively:
    // - Strictly forbidden (empty) when `uses_silent_payment == true`!
    // - Never pull frozen UTXOs, mismatched wallet-mode UTXOs, or already-selected outpoints.
    let existing_ops: HashSet<String> = selected_inputs.iter().map(BtcUtxo::outpoint_key).collect();
    let mut eligible_extras: Vec<BtcUtxo> = if uses_silent_payment {
        Vec::new()
    } else {
        extra_utxos
            .iter()
            .filter(|u| !u.frozen && !existing_ops.contains(&u.outpoint_key()))
            .filter(|u| {
                matches!(
                    (wallet_mode, &u.derivation),
                    (WalletMode::FundingKeySegwit, UtxoDerivation::Bip84 { .. })
                        | (WalletMode::NipBcTaproot, UtxoDerivation::NipBcTaproot)
                )
            })
            .cloned()
            .collect()
    };
    eligible_extras.sort_by(|a, b| {
        b.confirmed
            .cmp(&a.confirmed)
            .then_with(|| b.value_sats.cmp(&a.value_sats))
            .then_with(|| a.txid.cmp(&b.txid))
            .then_with(|| a.vout.cmp(&b.vout))
    });

    let mut extra_iter = eligible_extras.into_iter();
    let final_fee: u64;
    let final_vbytes: usize;
    let final_change: u64;
    let absorbed_dust: u64;

    loop {
        let total_in: u64 = selected_inputs.iter().map(|u| u.value_sats).sum();

        // Try keeping or synthesizing a change output whenever we have a change script
        if let Some(ref chg_spk) = change_script_opt {
            let mut probe_with_chg = recipient_outputs.clone();
            probe_with_chg.push(TxOut {
                value: Amount::from_sat(change_dust_floor),
                script_pubkey: chg_spk.clone(),
            });
            let vb_chg = measure_exact_dummy_vsize(&selected_inputs, &probe_with_chg, true)?;
            let req_fee_chg = fee_for_vbytes(vb_chg, new_fee_rate_sat_vb)
                .max(orig_fee_sats.saturating_add(vb_chg as u64));
            if let Some(rem) = total_in.checked_sub(recipient_total.saturating_add(req_fee_chg))
                && rem >= change_dust_floor
            {
                outputs = recipient_outputs.clone();
                current_change_idx = Some(outputs.len());
                outputs.push(TxOut {
                    value: Amount::from_sat(rem),
                    script_pubkey: chg_spk.clone(),
                });
                final_fee = req_fee_chg;
                final_vbytes = vb_chg;
                final_change = rem;
                absorbed_dust = 0;
                break;
            }
        }

        // Try without change output, enforcing hard invariant `absorbed_dust < change_dust_floor` fail-closed
        let vb_no_chg = measure_exact_dummy_vsize(&selected_inputs, &recipient_outputs, true)?;
        let req_fee_no_chg = fee_for_vbytes(vb_no_chg, new_fee_rate_sat_vb)
            .max(orig_fee_sats.saturating_add(vb_no_chg as u64));
        if let Some(rem) = total_in.checked_sub(recipient_total.saturating_add(req_fee_no_chg)) {
            if rem < change_dust_floor {
                outputs = recipient_outputs.clone();
                current_change_idx = None;
                final_fee = req_fee_no_chg.saturating_add(rem);
                final_vbytes = vb_no_chg;
                final_change = 0;
                absorbed_dust = rem;
                break;
            }
            if change_script_opt.is_none() {
                return Err(BtcError::InvalidTransaction(format!(
                    "RBF bump refused to burn {rem} surplus sats (>= dust floor {change_dust_floor} sats) into fees because no fallback change script could be derived"
                )));
            }
            if let Some(extra) = extra_iter.next() {
                selected_inputs.push(extra);
                continue;
            }
            if uses_silent_payment {
                return Err(BtcError::InvalidTransaction(
                    "Cannot RBF-bump BIP-352 Silent Payment transaction at this fee rate without adding inputs (which invalidates derived Silent Payment outputs) or burning non-dust change. Adjust the fee rate or use CPFP (Child-Pays-For-Parent) instead.".into(),
                ));
            }
            return Err(BtcError::InvalidTransaction(format!(
                "RBF bump refused to burn {rem} surplus sats (>= dust floor {change_dust_floor} sats) into fees without a change output; add spendable UTXOs or adjust the fee rate"
            )));
        }

        // Otherwise pull an extra UTXO if available (strictly prohibited when `uses_silent_payment`)
        if let Some(extra) = extra_iter.next() {
            selected_inputs.push(extra);
            continue;
        }
        if uses_silent_payment {
            return Err(BtcError::InvalidTransaction(
                "Cannot add extra inputs when RBF-bumping a BIP-352 Silent Payment transaction (changing the input set invalidates derived Silent Payment outputs). Existing change is insufficient; use CPFP (Child-Pays-For-Parent) instead.".into(),
            ));
        }
        return Err(BtcError::InsufficientFunds {
            needed_sats: recipient_total.saturating_add(req_fee_no_chg),
            available_sats: total_in,
        });
    }

    let change_meta = current_change_idx.and_then(|pos| {
        if wallet_mode == WalletMode::FundingKeySegwit {
            effective_change_index.map(|ci| (pos, Bip84Chain::Change, ci))
        } else {
            None
        }
    });

    let psbt = build_unsigned_psbt_for_plan(
        &selected_inputs,
        &outputs,
        change_meta,
        funding_keys,
        nipbc_watch,
        true,
    )?;

    let resolved_outputs: Vec<PlannedOutput> = recipient_outputs
        .iter()
        .map(|o| {
            let addr = Address::from_script(&o.script_pubkey, Network::Bitcoin)
                .map(|a| a.to_string())
                .unwrap_or_default();
            PlannedOutput {
                original_target: addr.clone(),
                resolved_address: addr,
                script_pubkey_hex: hex::encode(o.script_pubkey.as_bytes()),
                amount_sats: o.value.to_sat(),
                is_silent_payment: false,
            }
        })
        .collect();

    let change_address = current_change_idx.and_then(|pos| {
        Address::from_script(&outputs[pos].script_pubkey, Network::Bitcoin)
            .ok()
            .map(|a| a.to_string())
    });

    let total_in: u64 = selected_inputs.iter().map(|u| u.value_sats).sum();
    Ok(SendPlanPreview {
        wallet_mode,
        selected_inputs,
        resolved_outputs,
        total_input_sats: total_in,
        recipient_total_sats: recipient_total,
        change_sats: final_change,
        change_address,
        change_index: if final_change > 0 && wallet_mode == WalletMode::FundingKeySegwit {
            effective_change_index
        } else {
            None
        },
        fee_sats: final_fee,
        vbytes: final_vbytes,
        effective_fee_rate: (final_fee as f64) / (final_vbytes.max(1) as f64),
        absorbed_dust_sats: absorbed_dust,
        is_rbf_enabled: true,
        uses_silent_payment,
        unsigned_psbt_base64: encode_psbt_base64(&psbt),
    })
}

/// Outcome of scanning and optionally sweeping an archived legacy BIP-39 Funding Key
/// (`m/84'/0'/0'/{0|1}/{i}`) into the active wallet's BIP-84 SegWit address.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LegacyMnemonicSweepResult {
    pub master_fingerprint: String,
    pub utxo_count: usize,
    pub total_found_sats: u64,
    pub sweepable_sats: u64,
    pub fee_sats: u64,
    pub destination_address: String,
    #[serde(default)]
    pub preview: Option<SendPlanPreview>,
    #[serde(default)]
    pub signed: Option<SignedBtcTx>,
    #[serde(default)]
    pub outcome: Option<BroadcastOutcome>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Discover BIP-84 external + change UTXOs on an archived legacy BIP-39 mnemonic via Esplora,
/// build a sweep transaction to `destination_address`, and (when `execute == true`) sign,
/// verify (`FEE_ABOVE_PREVIEW` + fee ceiling), and broadcast it.
#[allow(clippy::too_many_arguments)]
pub async fn scan_and_sweep_legacy_mnemonic<T: EsploraHttpTransport>(
    client: &EsploraClient<T>,
    legacy_mnemonic: &str,
    destination_address: &str,
    fee_rate_sat_vb: f64,
    gap_limit: u32,
    execute: bool,
    max_fee_sats: Option<u64>,
) -> BtcResult<LegacyMnemonicSweepResult> {
    let legacy_keys = Bip84WalletKeys::from_mnemonic(legacy_mnemonic)?;
    let fp = legacy_keys.master_fingerprint_hex();
    let disc = client.discover_bip84_wallet(&legacy_keys, gap_limit).await?;
    let utxo_count = disc.utxos.len();
    let total_found_sats: u64 = disc
        .utxos
        .iter()
        .fold(0u64, |acc, u| acc.saturating_add(u.value_sats));

    if disc.utxos.is_empty() {
        return Ok(LegacyMnemonicSweepResult {
            master_fingerprint: fp,
            utxo_count: 0,
            total_found_sats: 0,
            sweepable_sats: 0,
            fee_sats: 0,
            destination_address: destination_address.trim().to_string(),
            preview: None,
            signed: None,
            outcome: None,
            note: Some("No spendable BIP-84 UTXOs found on this archived phrase.".into()),
        });
    }

    let empty_locks = SpendLockTable::default();
    let preview = match build_sweep_plan(
        WalletMode::FundingKeySegwit,
        &disc.utxos,
        &empty_locks,
        destination_address,
        fee_rate_sat_vb,
        Some(&legacy_keys),
        None,
    ) {
        Ok(p) => p,
        Err(BtcError::DustOutput { .. } | BtcError::InsufficientFunds { .. }) => {
            return Ok(LegacyMnemonicSweepResult {
                master_fingerprint: fp,
                utxo_count,
                total_found_sats,
                sweepable_sats: 0,
                fee_sats: 0,
                destination_address: destination_address.trim().to_string(),
                preview: None,
                signed: None,
                outcome: None,
                note: Some(format!(
                    "Found {total_found_sats} sats across {utxo_count} UTXO(s), below the sweep fee + dust floor at {fee_rate_sat_vb:.1} sat/vB."
                )),
            });
        }
        Err(e) => return Err(e),
    };

    let sweepable_sats = preview.recipient_total_sats;
    let fee_sats = preview.fee_sats;

    if !execute {
        return Ok(LegacyMnemonicSweepResult {
            master_fingerprint: fp,
            utxo_count,
            total_found_sats,
            sweepable_sats,
            fee_sats,
            destination_address: destination_address.trim().to_string(),
            preview: Some(preview),
            signed: None,
            outcome: None,
            note: None,
        });
    }

    let mut policy = PsbtVerifyPolicy {
        next_receive_index: disc.next_receive_index,
        next_change_index: disc.next_change_index,
        ..PsbtVerifyPolicy::default()
    };
    if let Some(ceiling) = max_fee_sats {
        policy.max_fee_sats = ceiling;
    }
    let signed = sign_and_finalize_send_plan(&preview, Some(&legacy_keys), None, &policy)?;
    let outcome = client.broadcast_tx(&signed.raw_hex, &signed.txid).await?;

    Ok(LegacyMnemonicSweepResult {
        master_fingerprint: fp,
        utxo_count,
        total_found_sats,
        sweepable_sats,
        fee_sats: signed.fee_sats,
        destination_address: destination_address.trim().to_string(),
        preview: Some(preview),
        signed: Some(signed),
        outcome: Some(outcome),
        note: None,
    })
}

/// Build a Child-Pays-For-Parent (CPFP) child transaction preview spending an unconfirmed
/// parent UTXO so `(parent_fee + child_fee) / (parent_vbytes + child_vbytes) >= target_package_fee_rate`.
#[allow(clippy::too_many_arguments)]
pub fn build_cpfp_bump(
    parent_utxo: BtcUtxo,
    parent_vbytes: usize,
    parent_fee_sats: u64,
    target_package_fee_rate_sat_vb: f64,
    destination_address: &str,
    extra_utxos: &[BtcUtxo],
    funding_keys: Option<&Bip84WalletKeys>,
    nipbc_watch: Option<&NipBcTaprootWatchOnly>,
) -> BtcResult<SendPlanPreview> {
    if parent_vbytes == 0 {
        return Err(BtcError::InvalidArgument(
            "parent_vbytes must be > 0".into(),
        ));
    }
    if !target_package_fee_rate_sat_vb.is_finite() || target_package_fee_rate_sat_vb < 1.0 {
        return Err(BtcError::InvalidArgument(
            "target_package_fee_rate_sat_vb must be >= 1.0".into(),
        ));
    }

    let wallet_mode = match parent_utxo.derivation {
        UtxoDerivation::Bip84 { .. } => WalletMode::FundingKeySegwit,
        UtxoDerivation::NipBcTaproot => WalletMode::NipBcTaproot,
    };

    let parsed_dest = parse_recipient_target(destination_address)?;
    let (dest_canonical, dest_spk, dest_dust) = match parsed_dest {
        ParsedRecipientTarget::Standard {
            canonical,
            script_pubkey,
            dust_floor,
        } => (canonical, script_pubkey, dust_floor),
        ParsedRecipientTarget::SilentPayment { .. } => {
            return Err(BtcError::InvalidAddress(
                "CPFP destination must be a standard on-chain address".into(),
            ));
        }
    };

    let mut selected = vec![parent_utxo];
    let mut extra_iter = extra_utxos.iter();

    let (child_vbytes, child_fee_sats, out_sats) = loop {
        let total_in: u64 = selected.iter().map(|u| u.value_sats).sum();
        let probe = vec![TxOut {
            value: Amount::from_sat(total_in),
            script_pubkey: dest_spk.clone(),
        }];
        let c_vb = measure_exact_dummy_vsize(&selected, &probe, true)?;
        let pkg_vbytes = parent_vbytes.saturating_add(c_vb);
        let pkg_fee_target = fee_for_vbytes(pkg_vbytes, target_package_fee_rate_sat_vb);
        let min_child_fee = fee_for_vbytes(c_vb, target_package_fee_rate_sat_vb);
        let needed_child_fee = pkg_fee_target
            .saturating_sub(parent_fee_sats)
            .max(min_child_fee);

        if let Some(rem) = total_in.checked_sub(needed_child_fee)
            && rem >= dest_dust
        {
            break (c_vb, needed_child_fee, rem);
        }

        if let Some(extra) = extra_iter.next() {
            if !selected
                .iter()
                .any(|u| u.outpoint_key() == extra.outpoint_key())
            {
                selected.push(extra.clone());
            }
            continue;
        } else {
            return Err(BtcError::InsufficientFunds {
                needed_sats: needed_child_fee.saturating_add(dest_dust),
                available_sats: total_in,
            });
        }
    };

    let final_outs = vec![TxOut {
        value: Amount::from_sat(out_sats),
        script_pubkey: dest_spk.clone(),
    }];
    let psbt = build_unsigned_psbt_for_plan(
        &selected,
        &final_outs,
        None,
        funding_keys,
        nipbc_watch,
        true,
    )?;

    let total_in: u64 = selected.iter().map(|u| u.value_sats).sum();
    Ok(SendPlanPreview {
        wallet_mode,
        selected_inputs: selected,
        resolved_outputs: vec![PlannedOutput {
            original_target: dest_canonical.clone(),
            resolved_address: dest_canonical,
            script_pubkey_hex: hex::encode(dest_spk.as_bytes()),
            amount_sats: out_sats,
            is_silent_payment: false,
        }],
        total_input_sats: total_in,
        recipient_total_sats: out_sats,
        change_sats: 0,
        change_address: None,
        change_index: None,
        fee_sats: child_fee_sats,
        vbytes: child_vbytes,
        effective_fee_rate: (child_fee_sats as f64) / (child_vbytes.max(1) as f64),
        absorbed_dust_sats: 0,
        is_rbf_enabled: true,
        uses_silent_payment: false,
        unsigned_psbt_base64: encode_psbt_base64(&psbt),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    const OFFICIAL_SP_ADDR: &str = "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv";

    fn sample_bip84_utxo(keys: &Bip84WalletKeys, index: u32, value_sats: u64, tx_byte: u8) -> BtcUtxo {
        let addr = keys.derive_address(Bip84Chain::External, index).unwrap();
        BtcUtxo {
            txid: format!("{:02x}", tx_byte).repeat(32),
            vout: 0,
            value_sats,
            script_pubkey_hex: addr.script_pubkey_hex,
            address: addr.address,
            confirmed: true,
            block_height: Some(880_000),
            derivation: UtxoDerivation::Bip84 {
                chain: Bip84Chain::External,
                index,
            },
            frozen: false,
            label: None,
        }
    }

    #[test]
    fn exact_vsize_fee_dust_absorption_and_fee_above_preview_guard() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let dest = keys.derive_address(Bip84Chain::External, 9).unwrap().address;
        let locks = SpendLockTable::default();

        // Case 1: Normal send with change
        let utxo = sample_bip84_utxo(&keys, 0, 50_000, 0x11);
        let preview = build_send_plan(
            WalletMode::FundingKeySegwit,
            std::slice::from_ref(&utxo),
            &locks,
            &[SendRecipient {
                address: dest.clone(),
                amount_sats: 20_000,
            }],
            10.0,
            true,
            0,
            Some(&keys),
            None,
            None,
        )
        .unwrap();
        assert!(preview.change_sats >= DUST_P2WPKH_SATS);
        assert_eq!(preview.absorbed_dust_sats, 0);
        assert_eq!(
            preview.total_input_sats,
            preview.recipient_total_sats + preview.change_sats + preview.fee_sats
        );

        let signed =
            sign_and_finalize_send_plan(&preview, Some(&keys), None, &PsbtVerifyPolicy::default())
                .unwrap();
        // Finalized vsize must be within 1 vB of exact dummy-signed vsize
        assert!(signed.vbytes <= preview.vbytes);
        assert_eq!(signed.fee_sats, preview.fee_sats);

        // Case 2: FEE_ABOVE_PREVIEW spike guard triggers if approved fee is artificially lower than PSBT fee
        let mut tampered_preview = preview.clone();
        tampered_preview.fee_sats = preview.fee_sats - 1;
        let err = sign_and_finalize_send_plan(
            &tampered_preview,
            Some(&keys),
            None,
            &PsbtVerifyPolicy::default(),
        )
        .expect_err("FEE_ABOVE_PREVIEW must reject fee higher than approved preview");
        assert!(matches!(err, BtcError::FeeAbovePreview { .. }));

        // Case 3: Sub-dust change (< 294 sats) is absorbed cleanly into fee without emitting dust output!
        // With 1 P2WPKH in + 1 P2WPKH out at 10 sat/vB, vbytes ~ 110 -> fee ~ 1100 sats.
        let small_utxo = sample_bip84_utxo(&keys, 1, 21_250, 0x22);
        let dust_preview = build_send_plan(
            WalletMode::FundingKeySegwit,
            &[small_utxo],
            &locks,
            &[SendRecipient {
                address: dest,
                amount_sats: 20_000,
            }],
            10.0,
            true,
            0,
            Some(&keys),
            None,
            None,
        )
        .unwrap();
        assert_eq!(dust_preview.change_sats, 0);
        assert!(dust_preview.absorbed_dust_sats > 0 && dust_preview.absorbed_dust_sats < DUST_P2WPKH_SATS + 350);
    }

    #[test]
    fn silent_payment_send_sweep_rbf_and_cpfp_all_sign_cleanly() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let mut nsec = [0u8; 32];
        nsec[31] = 6; // double odd-y Taproot secret key!
        let nipbc_key = NipBcTaprootKey::from_nostr_secret_key(&nsec).unwrap();
        let locks = SpendLockTable::default();

        // 1. Send to BIP-352 Silent Payment address from Funding Key SegWit
        let utxo = sample_bip84_utxo(&keys, 0, 100_000, 0x33);
        let sp_preview = build_send_plan(
            WalletMode::FundingKeySegwit,
            std::slice::from_ref(&utxo),
            &locks,
            &[SendRecipient {
                address: OFFICIAL_SP_ADDR.to_string(),
                amount_sats: 25_000,
            }],
            5.0,
            true,
            0,
            Some(&keys),
            None,
            None,
        )
        .unwrap();
        assert!(sp_preview.uses_silent_payment);
        assert!(sp_preview.resolved_outputs[0].resolved_address.starts_with("bc1p"));
        let sp_signed = sign_and_finalize_send_plan(
            &sp_preview,
            Some(&keys),
            None,
            &PsbtVerifyPolicy::default(),
        )
        .unwrap();
        assert_eq!(sp_signed.txid.len(), 64);

        // 2. RBF bump of the signed SP tx from 5 sat/vB -> 20 sat/vB (change-only: safe!)
        let rbf_preview = build_rbf_bump(
            &sp_signed.raw_hex,
            &sp_preview.selected_inputs,
            WalletMode::FundingKeySegwit,
            20.0,
            Some(1),
            Some(0),
            None,
            true,
            &[],
            Some(&keys),
            None,
        )
        .unwrap();
        assert!(rbf_preview.uses_silent_payment);
        assert!(rbf_preview.fee_sats >= sp_signed.fee_sats + rbf_preview.vbytes as u64);
        let rbf_signed = sign_and_finalize_send_plan(
            &rbf_preview,
            Some(&keys),
            None,
            &PsbtVerifyPolicy::default(),
        )
        .unwrap();
        assert_ne!(rbf_signed.txid, sp_signed.txid);

        // 3. CPFP bump targeting 25 sat/vB package rate on unconfirmed parent
        let parent_utxo = sample_bip84_utxo(&keys, 2, 40_000, 0x44);
        let dest_self = keys.derive_address(Bip84Chain::External, 3).unwrap().address;
        let cpfp_preview = build_cpfp_bump(
            parent_utxo,
            150,
            300, // low 2 sat/vB parent
            25.0,
            &dest_self,
            &[],
            Some(&keys),
            None,
        )
        .unwrap();
        let pkg_rate = (300 + cpfp_preview.fee_sats) as f64 / (150 + cpfp_preview.vbytes) as f64;
        assert!(pkg_rate >= 25.0);
        let _cpfp_signed = sign_and_finalize_send_plan(
            &cpfp_preview,
            Some(&keys),
            None,
            &PsbtVerifyPolicy::default(),
        )
        .unwrap();

        // 4. 1-click Sweep NIP-BC Taproot -> Funding Key SegWit bc1q...
        let taproot_utxo = BtcUtxo {
            txid: "55".repeat(32),
            vout: 0,
            value_sats: 30_000,
            script_pubkey_hex: hex::encode(nipbc_key.script_pubkey().as_bytes()),
            address: nipbc_key.address().to_string(),
            confirmed: true,
            block_height: Some(885_000),
            derivation: UtxoDerivation::NipBcTaproot,
            frozen: false,
            label: Some("NIP-BC Zap".into()),
        };
        let (sweep_preview, sweep_signed) = build_sweep_tx(
            WalletMode::NipBcTaproot,
            &[taproot_utxo],
            &locks,
            &dest_self,
            10.0,
            None,
            Some(&nipbc_key),
            &PsbtVerifyPolicy::default(),
        )
        .unwrap();
        assert_eq!(sweep_preview.change_sats, 0);
        assert_eq!(sweep_preview.total_input_sats, sweep_preview.recipient_total_sats + sweep_preview.fee_sats);
        assert_eq!(sweep_signed.fee_sats, sweep_preview.fee_sats);
    }

    #[test]
    fn spend_lock_table_blocks_double_spend() {
        let mut locks = SpendLockTable::default();
        let op = format!("{}:0", "aa".repeat(32));
        locks.lock_outpoints(&"11".repeat(32), vec![op.clone()], 1_700_000_000).unwrap();
        assert!(locks.is_locked(&op));
        assert!(locks.lock_outpoints(&"22".repeat(32), vec![op.clone()], 1_700_000_001).is_err());
        locks.release_tx(&"11".repeat(32));
        assert!(!locks.is_locked(&op));
    }

    #[test]
    fn spend_lock_table_replace_tx_lock_permits_rbf_and_blocks_unrelated_conflict() {
        let mut locks = SpendLockTable::default();
        let tx_orig = "11".repeat(32);
        let tx_rbf = "22".repeat(32);
        let tx_other = "33".repeat(32);
        let op1 = format!("{}:0", "aa".repeat(32));
        let op2 = format!("{}:1", "bb".repeat(32));
        let op3 = format!("{}:0", "cc".repeat(32));

        locks
            .lock_outpoints(&tx_orig, vec![op1.clone()], 1_700_000_000)
            .unwrap();
        locks
            .lock_outpoints(&tx_other, vec![op2.clone()], 1_700_000_001)
            .unwrap();

        // Standard lock_outpoints rejects re-spending op1 under tx_rbf
        assert!(matches!(
            locks.lock_outpoints(&tx_rbf, vec![op1.clone(), op3.clone()], 1_700_000_002),
            Err(BtcError::UtxoLocked(_))
        ));

        // replace_tx_lock allows transferring tx_orig -> tx_rbf while adding free op3
        locks
            .replace_tx_lock(
                &tx_orig,
                &tx_rbf,
                vec![op1.clone(), op3.clone()],
                1_700_000_003,
            )
            .unwrap();
        assert!(!locks.entries.contains_key(&tx_orig));
        assert!(locks.entries.contains_key(&tx_rbf));
        assert!(locks.is_locked(&op1));
        assert!(locks.is_locked(&op3));

        // Still rejects pulling op2 which belongs to unrelated tx_other
        let tx_rbf2 = "44".repeat(32);
        assert!(matches!(
            locks.replace_tx_lock(&tx_rbf, &tx_rbf2, vec![op1, op2], 1_700_000_004),
            Err(BtcError::UtxoLocked(_))
        ));
        // Original tx_rbf lock remains intact on failure
        assert!(locks.entries.contains_key(&tx_rbf));
    }

    #[test]
    fn rbf_no_change_with_large_extra_utxo_derives_fallback_change_and_enforces_dust_invariant() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let dest = keys.derive_address(Bip84Chain::External, 9).unwrap().address;
        let locks = SpendLockTable::default();

        // Build a no-change sweep tx (change_output_index == None) from a 30,000 sat UTXO at 5 sat/vB
        let small_utxo = sample_bip84_utxo(&keys, 0, 30_000, 0x11);
        let (orig_preview, orig_signed) = build_sweep_tx(
            WalletMode::FundingKeySegwit,
            std::slice::from_ref(&small_utxo),
            &locks,
            &dest,
            5.0,
            Some(&keys),
            None,
            &PsbtVerifyPolicy::default(),
        )
        .unwrap();
        assert_eq!(orig_preview.change_sats, 0);
        assert!(orig_preview.change_address.is_none());

        // Large 500,000-sat extra UTXO + a frozen 900,000-sat UTXO (frozen MUST be skipped!)
        let large_extra = sample_bip84_utxo(&keys, 1, 500_000, 0x22);
        let mut frozen_extra = sample_bip84_utxo(&keys, 2, 900_000, 0x33);
        frozen_extra.frozen = true;

        // 1. With fallback_change_index = Some(7) + funding_keys: synthesizes real change output!
        let rbf_preview = build_rbf_bump(
            &orig_signed.raw_hex,
            &orig_preview.selected_inputs,
            WalletMode::FundingKeySegwit,
            25.0,
            None,
            None,
            Some(7),
            false,
            &[frozen_extra.clone(), large_extra.clone()],
            Some(&keys),
            None,
        )
        .unwrap();
        assert_eq!(rbf_preview.selected_inputs.len(), 2);
        assert!(!rbf_preview.selected_inputs.iter().any(|u| u.frozen));
        assert!(
            rbf_preview.change_sats > 490_000,
            "extra UTXO surplus must go to change, not miner fees (got change={})",
            rbf_preview.change_sats
        );
        assert_eq!(rbf_preview.absorbed_dust_sats, 0);
        assert_eq!(rbf_preview.change_index, Some(7));
        let expected_chg_addr = keys.derive_address(Bip84Chain::Change, 7).unwrap().address;
        assert_eq!(rbf_preview.change_address.as_deref(), Some(expected_chg_addr.as_str()));

        // Verify synthesized change output carries valid BIP-32 derivation metadata and signs cleanly
        let policy = PsbtVerifyPolicy {
            next_change_index: 7,
            ..PsbtVerifyPolicy::default()
        };
        let mut psbt = decode_psbt_any(&rbf_preview.unsigned_psbt_base64).unwrap();
        let summary = inspect_and_verify_psbt(&mut psbt, Some(&keys), None, &policy).unwrap();
        assert_eq!(summary.verified_change_sats, rbf_preview.change_sats);
        assert!(summary.outputs.iter().any(|o| o.verified_is_change));
        let _signed = sign_and_finalize_send_plan(&rbf_preview, Some(&keys), None, &policy).unwrap();

        // 2. Without any derivable change script (funding_keys = None, fallback_change_index = None),
        //    no-change RBF + large extra UTXO MUST fail closed instead of burning surplus!
        let err = build_rbf_bump(
            &orig_signed.raw_hex,
            &orig_preview.selected_inputs,
            WalletMode::FundingKeySegwit,
            25.0,
            None,
            None,
            None,
            false,
            &[large_extra],
            None,
            None,
        )
        .expect_err("no-change RBF with surplus >= dust floor and no change script must fail closed");
        assert!(matches!(err, BtcError::InvalidTransaction(_)));
    }

    #[test]
    fn rbf_silent_payment_forbids_adding_extra_inputs_and_guides_to_cpfp() {
        let keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let locks = SpendLockTable::default();

        // Silent Payment tx with small change (~3,000 sats) at 5 sat/vB
        let utxo = sample_bip84_utxo(&keys, 0, 29_000, 0x44);
        let sp_preview = build_send_plan(
            WalletMode::FundingKeySegwit,
            std::slice::from_ref(&utxo),
            &locks,
            &[SendRecipient {
                address: OFFICIAL_SP_ADDR.to_string(),
                amount_sats: 25_000,
            }],
            5.0,
            true,
            0,
            Some(&keys),
            None,
            None,
        )
        .unwrap();
        assert!(sp_preview.uses_silent_payment);
        let sp_signed =
            sign_and_finalize_send_plan(&sp_preview, Some(&keys), None, &PsbtVerifyPolicy::default())
                .unwrap();

        // Attempt RBF to 50 sat/vB (~5,500+ sats fee > 4,000 sats headroom) with a large extra UTXO:
        // MUST fail closed forbidding extra inputs and guiding user to CPFP!
        let big_extra = sample_bip84_utxo(&keys, 1, 500_000, 0x55);
        let err = build_rbf_bump(
            &sp_signed.raw_hex,
            &sp_preview.selected_inputs,
            WalletMode::FundingKeySegwit,
            50.0,
            sp_preview.change_address.as_ref().map(|_| sp_preview.resolved_outputs.len()),
            sp_preview.change_index,
            Some(1),
            true,
            &[big_extra.clone()],
            Some(&keys),
            None,
        )
        .expect_err("Silent Payment RBF requiring extra inputs must fail closed");
        assert!(
            err.to_string().contains("CPFP"),
            "error should guide user to CPFP, got: {err}"
        );

        // No-change Silent Payment tx must also fail closed immediately
        let err_no_chg = build_rbf_bump(
            &sp_signed.raw_hex,
            &sp_preview.selected_inputs,
            WalletMode::FundingKeySegwit,
            10.0,
            None,
            None,
            Some(1),
            true,
            &[big_extra],
            Some(&keys),
            None,
        )
        .expect_err("no-change Silent Payment RBF must fail closed");
        assert!(err_no_chg.to_string().contains("CPFP"));
    }

    #[tokio::test]
    async fn scan_and_sweep_legacy_mnemonic_discovers_and_broadcasts() {
        use std::collections::HashMap;
        use std::sync::Mutex;

        struct LegacyMockTransport {
            gets: HashMap<String, BtcResult<String>>,
            last_post: Mutex<Option<String>>,
        }

        #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
        #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
        impl EsploraHttpTransport for LegacyMockTransport {
            async fn get_text(&self, url: &str) -> BtcResult<String> {
                self.gets
                    .get(url)
                    .cloned()
                    .unwrap_or_else(|| Ok("[]".to_string()))
            }

            async fn post_text(&self, _url: &str, body: &str) -> BtcResult<String> {
                *self.last_post.lock().unwrap() = Some(body.to_string());
                let raw = hex::decode(body).unwrap();
                let tx: Transaction = consensus_encode::deserialize(&raw).unwrap();
                Ok(tx.compute_txid().to_string())
            }
        }

        let legacy_keys = Bip84WalletKeys::from_mnemonic(MNEMONIC).unwrap();
        let active_keys = Bip84WalletKeys::from_mnemonic(
            "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong",
        )
        .unwrap();
        let legacy_ext0 = legacy_keys.derive_address(Bip84Chain::External, 0).unwrap();
        let dest = active_keys.derive_address(Bip84Chain::External, 0).unwrap().address;
        let base = "https://esplora.example/api";
        let funding_txid = "aa".repeat(32);

        let mut gets = HashMap::new();
        gets.insert(format!("{base}/blocks/tip/height"), Ok("890000".into()));
        gets.insert(
            format!("{base}/address/{}/utxo", legacy_ext0.address),
            Ok(format!(
                r#"[{{"txid":"{funding_txid}","vout":0,"value":50000,"status":{{"confirmed":true,"block_height":889990}}}}]"#
            )),
        );
        gets.insert(
            format!("{base}/address/{}/txs", legacy_ext0.address),
            Ok(format!(
                r#"[{{"txid":"{funding_txid}","version":2,"locktime":0,"vin":[],"vout":[{{"scriptpubkey":"{}","value":50000}}],"size":140,"weight":560,"fee":200,"status":{{"confirmed":true,"block_height":889990}}}}]"#,
                legacy_ext0.script_pubkey_hex
            )),
        );

        let client = EsploraClient::new(
            LegacyMockTransport {
                gets,
                last_post: Mutex::new(None),
            },
            Some(base.to_string()),
        )
        .unwrap();

        // 1. Dry-run scan (execute = false)
        let preview_res = scan_and_sweep_legacy_mnemonic(
            &client,
            MNEMONIC,
            &dest,
            10.0,
            2,
            false,
            None,
        )
        .await
        .unwrap();
        assert_eq!(preview_res.utxo_count, 1);
        assert_eq!(preview_res.total_found_sats, 50_000);
        assert!(preview_res.sweepable_sats > 48_000);
        assert!(preview_res.preview.is_some());
        assert!(preview_res.signed.is_none());

        // 2. Execute sweep (execute = true)
        let exec_res = scan_and_sweep_legacy_mnemonic(
            &client,
            MNEMONIC,
            &dest,
            10.0,
            2,
            true,
            None,
        )
        .await
        .unwrap();
        assert!(exec_res.signed.is_some());
        assert!(matches!(
            exec_res.outcome,
            Some(BroadcastOutcome::ConfirmedBroadcast { .. })
        ));
    }
}
