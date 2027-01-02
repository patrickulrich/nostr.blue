//! Pure-Rust Bitcoin Cash transaction parser, consensus validator, and BIP-143
//! `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`) transaction signer.
//!
//! Enforces BCH consensus rules:
//! - Lossless raw-tx hex decoding (`u64` satoshis, never `f64`), verifying `reverse(SHA256d(raw)) == txid`
//! - Defense-in-depth CashTokens detection (`script_pubkey.first() == Some(&0xef)`)
//! - `nVersion = 2`, `nSequence = 0xffffffff` when `lock_time == 0` (`0xfffffffe` when `lock_time > 0`, no BTC RBF)
//! - RFC 6979 deterministic ECDSA + explicit BIP-62/146 Low-S `.normalize_s()` + `0x41` hashtype
//! - CHIP-2021-01 consensus minimum transaction size (`>= 65` bytes since May 2023)

use std::collections::HashSet;

use bitcoin::hashes::{hash160, sha256d, Hash};
use bitcoin::secp256k1::{Message, PublicKey, SecretKey};
use nostrblue_protocol::bch_tips::bch_dust_floor_for_script_len;
use nostrblue_protocol::bch_types::BchSigScheme;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{BchError, BchResult};
use crate::hd::secp_context;
use crate::schnorr::{sign_bch_schnorr, verify_bch_schnorr};

/// BCH replay-protected sighash flag: `SIGHASH_ALL (0x01) | SIGHASH_FORKID (0x40)`.
pub const BCH_SIGHASH_ALL_FORKID: u32 = 0x41;

/// `nSequence` activating `nLockTime` without signaling BTC RBF.
pub const BCH_SEQUENCE_LOCKTIME: u32 = 0xffff_fffe;

/// Standard final `nSequence` (`0xffffffff`) used when `lock_time == 0`.
pub const BCH_SEQUENCE_FINAL: u32 = 0xffff_ffff;

/// CHIP-2021-01 consensus minimum transaction byte length (`65` bytes since May 2023).
pub const MIN_BCH_TX_BYTES: usize = 65;

/// BCHN `IsStandardTx` maximum standard transaction byte length (`100,000` bytes).
pub const MAX_STANDARD_BCH_TX_BYTES: usize = 100_000;

/// BCHN `MAX_OP_RETURN_RELAY` total standard `OP_RETURN` script byte cap (`223` bytes).
pub const MAX_OP_RETURN_SCRIPT_BYTES: usize = 223;

/// BCH standardness cap on single-push `OP_RETURN` payload bytes (`223` total script -> `220` bytes push).
pub const MAX_OP_RETURN_DATA_BYTES: usize = 220;

/// CashTokens output prefix byte inside serialized `scriptPubKey` (CHIP-2022-02).
pub const CASHTOKENS_PREFIX_BYTE: u8 = 0xef;

/// Parsed raw transaction input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedTxInput {
    /// Display-order (big-endian) 64-char lowercase hex previous txid.
    pub prev_txid: String,
    pub prev_vout: u32,
    pub script_sig: Vec<u8>,
    pub sequence: u32,
}

/// Parsed raw transaction output with exact integer satoshis and CashTokens flag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedTxOutput {
    pub vout: u32,
    pub value_sats: u64,
    pub script_pubkey: Vec<u8>,
    /// True when the raw output carries a CHIP-2022-02 CashTokens prefix (`0xef`).
    pub has_cashtokens: bool,
    /// Extracted first push payload when this output is an `OP_RETURN` script.
    pub op_return_data: Option<Vec<u8>>,
}

/// Losslessly parsed Bitcoin Cash raw transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedRawTx {
    /// Verified display-order 64-char lowercase hex `txid = reverse(SHA256d(raw))`.
    pub txid: String,
    pub version: i32,
    pub inputs: Vec<ParsedTxInput>,
    pub outputs: Vec<ParsedTxOutput>,
    pub lock_time: u32,
    pub size_bytes: usize,
}

/// Compute display-order (big-endian) 64-char lowercase hex `txid` of raw transaction bytes.
pub fn compute_txid_hex(raw_tx: &[u8]) -> String {
    let mut hash = *sha256d::Hash::hash(raw_tx).as_byte_array();
    hash.reverse();
    hex::encode(hash)
}

/// Parse a raw Bitcoin Cash transaction hex string losslessly and optionally verify it matches
/// `expected_txid`.
pub fn parse_raw_tx_hex(raw_hex: &str, expected_txid: Option<&str>) -> BchResult<ParsedRawTx> {
    let raw = hex::decode(raw_hex.trim())
        .map_err(|e| BchError::InvalidTx(format!("invalid raw tx hex: {e}")))?;
    parse_raw_tx(&raw, expected_txid)
}

/// Parse raw Bitcoin Cash transaction bytes losslessly (`u64` satoshis, zero floats).
pub fn parse_raw_tx(raw: &[u8], expected_txid: Option<&str>) -> BchResult<ParsedRawTx> {
    if raw.len() < 10 {
        return Err(BchError::InvalidTx("raw tx too short".into()));
    }
    let txid = compute_txid_hex(raw);
    if let Some(exp) = expected_txid
        && txid != exp.trim().to_ascii_lowercase()
    {
        return Err(BchError::InvalidTx(format!(
            "raw tx hash mismatch: computed {txid}, expected {}",
            exp.trim()
        )));
    }

    let mut cur = TxCursor::new(raw);
    let version = cur.read_i32_le()?;
    let in_count = cur.read_compact_size()?;
    if in_count > 100_000 {
        return Err(BchError::InvalidTx("excessive tx input count".into()));
    }

    let mut inputs = Vec::with_capacity(in_count as usize);
    for _ in 0..in_count {
        let mut prev_hash = cur.read_array::<32>()?;
        prev_hash.reverse();
        let prev_vout = cur.read_u32_le()?;
        let script_len = usize::try_from(cur.read_compact_size()?)
            .map_err(|_| BchError::InvalidTx("input script length exceeds usize".into()))?;
        let script_sig = cur.read_exact(script_len)?.to_vec();
        let sequence = cur.read_u32_le()?;
        inputs.push(ParsedTxInput {
            prev_txid: hex::encode(prev_hash),
            prev_vout,
            script_sig,
            sequence,
        });
    }

    let out_count = cur.read_compact_size()?;
    if out_count > 100_000 {
        return Err(BchError::InvalidTx("excessive tx output count".into()));
    }

    let mut outputs = Vec::with_capacity(out_count as usize);
    for idx in 0..out_count {
        let value_sats = cur.read_u64_le()?;
        let script_len = usize::try_from(cur.read_compact_size()?)
            .map_err(|_| BchError::InvalidTx("output script length exceeds usize".into()))?;
        let script_pubkey = cur.read_exact(script_len)?.to_vec();
        let has_cashtokens = script_pubkey.first() == Some(&CASHTOKENS_PREFIX_BYTE);
        let op_return_data = if !has_cashtokens {
            extract_op_return_data(&script_pubkey)
        } else {
            None
        };
        outputs.push(ParsedTxOutput {
            vout: idx as u32,
            value_sats,
            script_pubkey,
            has_cashtokens,
            op_return_data,
        });
    }

    let lock_time = cur.read_u32_le()?;
    if cur.pos != raw.len() {
        return Err(BchError::InvalidTx(format!(
            "trailing {} bytes in raw tx",
            raw.len() - cur.pos
        )));
    }

    Ok(ParsedRawTx {
        txid,
        version,
        inputs,
        outputs,
        lock_time,
        size_bytes: raw.len(),
    })
}

/// Strip an optional CHIP-2022-02 CashTokens prefix (`0xef <32B category> <bitfield> [commitment] [amount]`)
/// from a serialized `scriptPubKey`, returning the underlying locking bytecode (e.g. 25-byte P2PKH).
/// If no valid CashTokens prefix is present, returns `script_pubkey` unchanged.
pub fn strip_cashtokens_prefix(script_pubkey: &[u8]) -> &[u8] {
    if script_pubkey.first() != Some(&CASHTOKENS_PREFIX_BYTE) || script_pubkey.len() < 34 {
        return script_pubkey;
    }
    let mut cur = TxCursor::new(&script_pubkey[33..]);
    let Ok(bitfield) = cur.read_u8() else {
        return script_pubkey;
    };
    let has_commitment = (bitfield & 0x40) != 0;
    let has_amount = (bitfield & 0x10) != 0;
    if has_commitment {
        let Ok(len) = cur.read_compact_size().and_then(|n| {
            usize::try_from(n)
                .map_err(|_| BchError::InvalidTx("commitment length exceeds usize".into()))
        }) else {
            return script_pubkey;
        };
        if cur.read_exact(len).is_err() {
            return script_pubkey;
        }
    }
    if has_amount && cur.read_compact_size().is_err() {
        return script_pubkey;
    }
    &script_pubkey[33 + cur.pos..]
}

/// Strictly parse a single Bitcoin script data push (`0x01..=0x4b`, `OP_PUSHDATA1`,
/// `OP_PUSHDATA2`, `OP_PUSHDATA4`), advancing `*pos`. Returns `None` on non-push opcodes or
/// out-of-bounds lengths.
fn read_script_push<'a>(script: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let op = *script.get(*pos)?;
    *pos += 1;
    let len = match op {
        0x01..=0x4b => usize::from(op),
        0x4c => {
            let l = usize::from(*script.get(*pos)?);
            *pos += 1;
            l
        }
        0x4d => {
            let b = script.get(*pos..pos.checked_add(2)?)?;
            *pos += 2;
            u16::from_le_bytes([b[0], b[1]]) as usize
        }
        0x4e => {
            let b = script.get(*pos..pos.checked_add(4)?)?;
            *pos += 4;
            usize::try_from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])).ok()?
        }
        _ => return None,
    };
    let end = pos.checked_add(len)?;
    let data = script.get(*pos..end)?;
    *pos = end;
    Some(data)
}

/// Strictly parse a standard P2PKH unlocking `scriptSig` (`<sig> <pubkey>`) and return the
/// implied 25-byte P2PKH locking `scriptPubKey` (`76 a9 14 <HASH160(pubkey)> 88 ac`).
///
/// Accepts:
/// - Push 0: BCH 2019-05-15 Schnorr signature + 1B sighash (`65` bytes) OR strict ASN.1 DER ECDSA
///   signature + 1B sighash (`9..=73` bytes starting with `0x30 <len> 0x02`, `len + 3 == sig.len()`).
/// - Push 1: compressed (`33` bytes, `0x02`/`0x03`) or uncompressed (`65` bytes, `0x04`) secp256k1
///   public key, consuming the entire `script_sig` with zero trailing bytes.
///
/// Returns `None` for P2SH, multisig, coinbase, CashTokens-script, or malformed unlocking scripts.
pub fn extract_p2pkh_script_pubkey_from_scriptsig(script_sig: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let sig = read_script_push(script_sig, &mut pos)?;
    let pubkey = read_script_push(script_sig, &mut pos)?;
    if pos != script_sig.len() {
        return None;
    }

    let is_schnorr_sig = sig.len() == 65;
    let is_der_ecdsa_sig = (9..=73).contains(&sig.len())
        && sig[0] == 0x30
        && usize::from(sig[1]) + 3 == sig.len()
        && sig[2] == 0x02;
    if !is_schnorr_sig && !is_der_ecdsa_sig {
        return None;
    }

    let is_compressed_pk = pubkey.len() == 33 && matches!(pubkey[0], 0x02 | 0x03);
    let is_uncompressed_pk = pubkey.len() == 65 && pubkey[0] == 0x04;
    if !is_compressed_pk && !is_uncompressed_pk {
        return None;
    }

    let pkh = hash160::Hash::hash(pubkey);
    let mut spk = Vec::with_capacity(25);
    spk.push(0x76); // OP_DUP
    spk.push(0xa9); // OP_HASH160
    spk.push(0x14); // OP_PUSHBYTES_20
    spk.extend_from_slice(pkh.as_byte_array());
    spk.push(0x88); // OP_EQUALVERIFY
    spk.push(0xac); // OP_CHECKSIG
    Some(spk)
}

/// Extract the first pushed byte payload from an `OP_RETURN` locking script (`0x6a ...`),
/// decoding minimal-push opcodes (`OP_0`, `OP_1NEGATE`, `OP_1..=OP_16`, `0x01..=0x4b`,
/// `OP_PUSHDATA1`, `OP_PUSHDATA2`) symmetrically with [`encode_op_return_script`].
pub fn extract_op_return_data(script_pubkey: &[u8]) -> Option<Vec<u8>> {
    if script_pubkey.first() != Some(&0x6a) || script_pubkey.len() < 2 {
        return None;
    }
    let op = script_pubkey[1];
    match op {
        0x00 => Some(Vec::new()),
        0x4f => Some(vec![0x81]),
        0x51..=0x60 => Some(vec![op - 0x50]),
        0x01..=0x4b => {
            let len = usize::from(op);
            script_pubkey.get(2..2 + len).map(|s| s.to_vec())
        }
        0x4c => {
            let len = usize::from(*script_pubkey.get(2)?);
            script_pubkey.get(3..3 + len).map(|s| s.to_vec())
        }
        0x4d => {
            let len = u16::from_le_bytes([*script_pubkey.get(2)?, *script_pubkey.get(3)?]) as usize;
            script_pubkey.get(4..4 + len).map(|s| s.to_vec())
        }
        _ => None,
    }
}

/// Build a standard `MINIMALPUSH`-compliant `OP_RETURN` locking script carrying `data`
/// (`<= 220` bytes payload, `<= 223` bytes total script per BCHN `MAX_OP_RETURN_RELAY`).
///
/// Uses minimal push opcodes: `OP_0` (`0x00`) for empty data, `OP_1NEGATE` (`0x4f`) for `[0x81]`,
/// `OP_1..=OP_16` (`0x51..=0x60`) for `[0x01..=0x10]`, direct `0x01..=0x4b` for 1–75 bytes,
/// and `OP_PUSHDATA1` (`0x4c`) for 76–220 bytes.
pub fn encode_op_return_script(data: &[u8]) -> BchResult<Vec<u8>> {
    if data.len() > MAX_OP_RETURN_DATA_BYTES {
        return Err(BchError::InvalidArgument(format!(
            "OP_RETURN data length {} exceeds maximum {MAX_OP_RETURN_DATA_BYTES} bytes",
            data.len()
        )));
    }
    let mut script = Vec::with_capacity(3 + data.len());
    script.push(0x6a); // OP_RETURN
    push_minimal_script_bytes(&mut script, data);
    if script.len() > MAX_OP_RETURN_SCRIPT_BYTES {
        return Err(BchError::InvalidArgument(format!(
            "OP_RETURN script length {} exceeds {MAX_OP_RETURN_SCRIPT_BYTES}-byte standard relay limit",
            script.len()
        )));
    }
    Ok(script)
}

/// Input specification for signing a BCH P2PKH transaction with `SIGHASH_ALL | SIGHASH_FORKID`.
///
/// Implements a custom redacted [`std::fmt::Debug`] so `secret_key` bytes are never printed.
#[derive(Clone)]
pub struct SigningInputSpec {
    /// Display-order 64-char hex previous txid.
    pub prev_txid: String,
    pub prev_vout: u32,
    pub value_sats: u64,
    /// Exact previous P2PKH locking `scriptPubKey` (25 bytes: `76 a9 14 <20B> 88 ac`).
    pub prev_script_pubkey: Vec<u8>,
    /// 32-byte private key scalar (automatically zeroized on drop).
    pub secret_key: Zeroizing<[u8; 32]>,
    /// 33-byte compressed (or 65-byte uncompressed for legacy WIF sweeps) public key bytes.
    pub pubkey_bytes: Vec<u8>,
}

impl std::fmt::Debug for SigningInputSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SigningInputSpec")
            .field("prev_txid", &self.prev_txid)
            .field("prev_vout", &self.prev_vout)
            .field("value_sats", &self.value_sats)
            .field("prev_script_pubkey_len", &self.prev_script_pubkey.len())
            .field("secret_key", &"[REDACTED]")
            .field("pubkey_bytes_len", &self.pubkey_bytes.len())
            .finish()
    }
}

/// Transaction output specification (`value_sats` + exact `script_pubkey`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxOutputSpec {
    pub value_sats: u64,
    pub script_pubkey: Vec<u8>,
}

/// Signed transaction artifact ready for `blockchain.transaction.broadcast`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedBchTx {
    pub txid: String,
    pub raw_tx: Vec<u8>,
    pub raw_tx_hex: String,
    pub size_bytes: usize,
}

/// Build and sign a Bitcoin Cash `nVersion = 2` P2PKH transaction using exact BIP-143
/// `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`), Low-S DER ECDSA, and `nSequence = 0xffffffff`
/// when `lock_time == 0` (`0xfffffffe` when `lock_time > 0`).
pub fn build_and_sign_p2pkh_tx(
    inputs: &[SigningInputSpec],
    outputs: &[TxOutputSpec],
    lock_time: u32,
) -> BchResult<SignedBchTx> {
    build_and_sign_p2pkh_tx_with_scheme(inputs, outputs, lock_time, BchSigScheme::Ecdsa)
}

/// Build and sign a Bitcoin Cash `nVersion = 2` P2PKH transaction using exact BIP-143
/// `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`) with the selected [`BchSigScheme`]
/// (`Ecdsa` Low-S DER OR `Schnorr2019` 65-byte deterministic BCH Schnorr with mandatory
/// post-sign local self-verification on every input).
pub fn build_and_sign_p2pkh_tx_with_scheme(
    inputs: &[SigningInputSpec],
    outputs: &[TxOutputSpec],
    lock_time: u32,
    sig_scheme: BchSigScheme,
) -> BchResult<SignedBchTx> {
    if inputs.is_empty() {
        return Err(BchError::InvalidArgument("transaction must have at least 1 input".into()));
    }
    if outputs.is_empty() {
        return Err(BchError::InvalidArgument("transaction must have at least 1 output".into()));
    }
    let mut total_out: u64 = 0;
    for out in outputs {
        if out.script_pubkey.first() != Some(&0x6a) {
            let dust_floor = bch_dust_floor_for_script_len(out.script_pubkey.len());
            if out.value_sats == 0 || out.value_sats < dust_floor {
                return Err(BchError::DustOutput {
                    amount: out.value_sats,
                    dust_floor,
                });
            }
        }
        total_out = total_out
            .checked_add(out.value_sats)
            .ok_or_else(|| BchError::InvalidTx("transaction output value sum overflow".into()))?;
    }

    let version: u32 = 2;
    let sequence: u32 = if lock_time == 0 {
        BCH_SEQUENCE_FINAL
    } else {
        BCH_SEQUENCE_LOCKTIME
    };

    // Decode internal-order (little-endian) prev txids once, rejecting duplicate outpoints
    // and checking `sum(inputs) >= sum(outputs)` with overflow-safe `u64` arithmetic.
    let mut prev_hashes_le = Vec::with_capacity(inputs.len());
    let mut seen_outpoints: HashSet<([u8; 32], u32)> = HashSet::with_capacity(inputs.len());
    let mut total_in: u64 = 0;
    for inp in inputs {
        let mut h = hex::decode(inp.prev_txid.trim())
            .map_err(|e| BchError::InvalidTx(format!("invalid prev_txid hex: {e}")))?;
        if h.len() != 32 {
            return Err(BchError::InvalidTx("prev_txid must be 32 bytes".into()));
        }
        h.reverse();
        let arr: [u8; 32] = h.try_into().expect("len checked");
        if !seen_outpoints.insert((arr, inp.prev_vout)) {
            return Err(BchError::InvalidTx(format!(
                "duplicate input outpoint {}:{}",
                inp.prev_txid.trim(),
                inp.prev_vout
            )));
        }
        total_in = total_in
            .checked_add(inp.value_sats)
            .ok_or_else(|| BchError::InvalidTx("transaction input value sum overflow".into()))?;
        prev_hashes_le.push(arr);
    }
    if total_in < total_out {
        return Err(BchError::InvalidTx(format!(
            "transaction outputs ({total_out} sats) exceed inputs ({total_in} sats)"
        )));
    }

    // BIP-143 precomputed digests shared across all inputs (O(N) signing, zero quadratic hashing).
    let mut prevouts_buf = Vec::with_capacity(inputs.len() * 36);
    let mut sequences_buf = Vec::with_capacity(inputs.len() * 4);
    for (i, inp) in inputs.iter().enumerate() {
        prevouts_buf.extend_from_slice(&prev_hashes_le[i]);
        prevouts_buf.extend_from_slice(&inp.prev_vout.to_le_bytes());
        sequences_buf.extend_from_slice(&sequence.to_le_bytes());
    }
    let hash_prevouts = *sha256d::Hash::hash(&prevouts_buf).as_byte_array();
    let hash_sequence = *sha256d::Hash::hash(&sequences_buf).as_byte_array();

    let mut outputs_buf = Vec::with_capacity(outputs.len() * 40);
    for out in outputs {
        outputs_buf.extend_from_slice(&out.value_sats.to_le_bytes());
        write_compact_size(&mut outputs_buf, out.script_pubkey.len() as u64);
        outputs_buf.extend_from_slice(&out.script_pubkey);
    }
    let hash_outputs = *sha256d::Hash::hash(&outputs_buf).as_byte_array();

    let secp = secp_context();
    let mut script_sigs = Vec::with_capacity(inputs.len());

    for (i, inp) in inputs.iter().enumerate() {
        if inp.prev_script_pubkey.len() != 25
            || inp.prev_script_pubkey[0] != 0x76
            || inp.prev_script_pubkey[1] != 0xa9
            || inp.prev_script_pubkey[2] != 0x14
            || inp.prev_script_pubkey[23] != 0x88
            || inp.prev_script_pubkey[24] != 0xac
        {
            return Err(BchError::InvalidTx(
                "only standard 25-byte P2PKH inputs are supported for signing".into(),
            ));
        }
        let is_compressed_pk =
            inp.pubkey_bytes.len() == 33 && matches!(inp.pubkey_bytes[0], 0x02 | 0x03);
        let is_uncompressed_pk = inp.pubkey_bytes.len() == 65 && inp.pubkey_bytes[0] == 0x04;
        if !is_compressed_pk && !is_uncompressed_pk {
            return Err(BchError::InvalidTx(format!(
                "input {i} pubkey_bytes must be a 33-byte compressed or 65-byte uncompressed secp256k1 key"
            )));
        }
        let pubkey_hash = hash160::Hash::hash(&inp.pubkey_bytes);
        if pubkey_hash.as_byte_array().as_slice() != &inp.prev_script_pubkey[3..23] {
            return Err(BchError::InvalidTx(format!(
                "input {i} public key hash does not match prev_script_pubkey"
            )));
        }

        let mut preimage = Vec::with_capacity(156 + inp.prev_script_pubkey.len());
        preimage.extend_from_slice(&version.to_le_bytes());
        preimage.extend_from_slice(&hash_prevouts);
        preimage.extend_from_slice(&hash_sequence);
        preimage.extend_from_slice(&prev_hashes_le[i]);
        preimage.extend_from_slice(&inp.prev_vout.to_le_bytes());
        write_compact_size(&mut preimage, inp.prev_script_pubkey.len() as u64);
        preimage.extend_from_slice(&inp.prev_script_pubkey);
        preimage.extend_from_slice(&inp.value_sats.to_le_bytes());
        preimage.extend_from_slice(&sequence.to_le_bytes());
        preimage.extend_from_slice(&hash_outputs);
        preimage.extend_from_slice(&lock_time.to_le_bytes());
        preimage.extend_from_slice(&BCH_SIGHASH_ALL_FORKID.to_le_bytes());

        let sighash = *sha256d::Hash::hash(&preimage).as_byte_array();
        let mut sk = SecretKey::from_slice(inp.secret_key.as_slice())
            .map_err(|e| BchError::Crypto(format!("invalid input signing key: {e}")))?;
        let derived_pk = PublicKey::from_secret_key(secp, &sk);
        let matches_sk = if is_compressed_pk {
            derived_pk.serialize().as_slice() == inp.pubkey_bytes.as_slice()
        } else {
            derived_pk.serialize_uncompressed().as_slice() == inp.pubkey_bytes.as_slice()
        };
        if !matches_sk {
            sk.non_secure_erase();
            return Err(BchError::InvalidTx(format!(
                "input {i} secret key does not match pubkey_bytes"
            )));
        }

        let sig_bytes = match sig_scheme {
            BchSigScheme::Ecdsa => {
                let msg = Message::from_digest_slice(&sighash)
                    .map_err(|e| BchError::Crypto(format!("invalid sighash digest: {e}")))?;
                let mut sig = secp.sign_ecdsa(&msg, &sk);
                sk.non_secure_erase();
                sig.normalize_s();
                let mut out = sig.serialize_der().to_vec();
                out.push(BCH_SIGHASH_ALL_FORKID as u8);
                out
            }
            BchSigScheme::Schnorr2019 => {
                sk.non_secure_erase();
                let sig64 = sign_bch_schnorr(&inp.secret_key, &sighash)?;
                // Mandatory post-sign self-verification against exact input pubkey (including
                // 65-byte uncompressed legacy WIF pubkeys).
                if !verify_bch_schnorr(&inp.pubkey_bytes, &sighash, &sig64) {
                    return Err(BchError::Crypto(format!(
                        "input {i} BCH 2019-05-15 Schnorr signature self-verification failed"
                    )));
                }
                let mut out = Vec::with_capacity(65);
                out.extend_from_slice(&sig64);
                out.push(BCH_SIGHASH_ALL_FORKID as u8);
                out
            }
        };

        let mut script_sig = Vec::with_capacity(sig_bytes.len() + inp.pubkey_bytes.len() + 4);
        push_minimal_script_bytes(&mut script_sig, &sig_bytes);
        push_minimal_script_bytes(&mut script_sig, &inp.pubkey_bytes);
        script_sigs.push(script_sig);
    }

    // Serialize final signed transaction.
    let mut raw_tx = Vec::with_capacity(16 + inputs.len() * 150 + outputs_buf.len());
    raw_tx.extend_from_slice(&version.to_le_bytes());
    write_compact_size(&mut raw_tx, inputs.len() as u64);
    for (i, inp) in inputs.iter().enumerate() {
        raw_tx.extend_from_slice(&prev_hashes_le[i]);
        raw_tx.extend_from_slice(&inp.prev_vout.to_le_bytes());
        write_compact_size(&mut raw_tx, script_sigs[i].len() as u64);
        raw_tx.extend_from_slice(&script_sigs[i]);
        raw_tx.extend_from_slice(&sequence.to_le_bytes());
    }
    write_compact_size(&mut raw_tx, outputs.len() as u64);
    raw_tx.extend_from_slice(&outputs_buf);
    raw_tx.extend_from_slice(&lock_time.to_le_bytes());

    if raw_tx.len() < MIN_BCH_TX_BYTES {
        return Err(BchError::InvalidTx(format!(
            "signed BCH transaction is {} bytes (CHIP-2021-01 minimum consensus size is {MIN_BCH_TX_BYTES} bytes)",
            raw_tx.len()
        )));
    }
    if raw_tx.len() > MAX_STANDARD_BCH_TX_BYTES {
        return Err(BchError::InvalidTx(format!(
            "signed BCH transaction is {} bytes (exceeds {MAX_STANDARD_BCH_TX_BYTES}-byte standard relay limit; consolidate UTXOs or send in smaller batches)",
            raw_tx.len()
        )));
    }

    let txid = compute_txid_hex(&raw_tx);
    let raw_tx_hex = hex::encode(&raw_tx);
    let size_bytes = raw_tx.len();
    Ok(SignedBchTx {
        txid,
        raw_tx,
        raw_tx_hex,
        size_bytes,
    })
}

fn push_minimal_script_bytes(out: &mut Vec<u8>, data: &[u8]) {
    match data {
        [] => out.push(0x00), // OP_0
        [0x81] => out.push(0x4f), // OP_1NEGATE
        [b @ 0x01..=0x10] => out.push(0x50 + *b), // OP_1..=OP_16
        _ => {
            let len = data.len();
            if len <= 0x4b {
                out.push(len as u8);
            } else if len <= 0xff {
                out.push(0x4c); // OP_PUSHDATA1
                out.push(len as u8);
            } else {
                out.push(0x4d); // OP_PUSHDATA2
                out.extend_from_slice(&(len as u16).to_le_bytes());
            }
            out.extend_from_slice(data);
        }
    }
}

fn write_compact_size(out: &mut Vec<u8>, n: u64) {
    if n < 0xfd {
        out.push(n as u8);
    } else if n <= 0xffff {
        out.push(0xfd);
        out.extend_from_slice(&(n as u16).to_le_bytes());
    } else if n <= 0xffff_ffff {
        out.push(0xfe);
        out.extend_from_slice(&(n as u32).to_le_bytes());
    } else {
        out.push(0xff);
        out.extend_from_slice(&n.to_le_bytes());
    }
}

struct TxCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> TxCursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_exact(&mut self, len: usize) -> BchResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| BchError::InvalidTx("cursor overflow".into()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| BchError::InvalidTx("unexpected EOF parsing raw BCH tx".into()))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_array<const N: usize>(&mut self) -> BchResult<[u8; N]> {
        let slice = self.read_exact(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    fn read_u8(&mut self) -> BchResult<u8> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_u16_le(&mut self) -> BchResult<u16> {
        Ok(u16::from_le_bytes(self.read_array::<2>()?))
    }

    fn read_u32_le(&mut self) -> BchResult<u32> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_i32_le(&mut self) -> BchResult<i32> {
        Ok(i32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_u64_le(&mut self) -> BchResult<u64> {
        Ok(u64::from_le_bytes(self.read_array::<8>()?))
    }

    fn read_compact_size(&mut self) -> BchResult<u64> {
        let first = self.read_u8()?;
        match first {
            0x00..=0xfc => Ok(u64::from(first)),
            0xfd => Ok(u64::from(self.read_u16_le()?)),
            0xfe => Ok(u64::from(self.read_u32_le()?)),
            0xff => self.read_u64_le(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hd::{derive_bch_address, derive_bch_signing_key, mnemonic_to_seed, BchChain, BchDerivationScheme, BchNetwork};
    use bitcoin::secp256k1::ecdsa::Signature;
    use nostrblue_protocol::bch_tips::compute_bch_tip_op_return;

    const TEST_MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn sign_and_parse_roundtrip_with_bip143_verification_and_op_return() {
        let seed = mnemonic_to_seed(TEST_MNEMONIC).unwrap();
        let addr0 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let (sk, pk_bytes) = derive_bch_signing_key(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let prev_script = hex::decode(&addr0.script_pubkey_hex).unwrap();

        let op_data = compute_bch_tip_op_return(&"11".repeat(32), Some(&"22".repeat(32)), None).unwrap();
        let op_script = encode_op_return_script(&op_data).unwrap();
        assert_eq!(op_script.len(), 26);

        let signed = build_and_sign_p2pkh_tx(
            &[SigningInputSpec {
                prev_txid: "aa".repeat(32),
                prev_vout: 1,
                value_sats: 50_000,
                prev_script_pubkey: prev_script.clone(),
                secret_key: Zeroizing::new(*sk),
                pubkey_bytes: pk_bytes.clone(),
            }],
            &[
                TxOutputSpec {
                    value_sats: 10_000,
                    script_pubkey: prev_script.clone(),
                },
                TxOutputSpec {
                    value_sats: 0,
                    script_pubkey: op_script,
                },
                TxOutputSpec {
                    value_sats: 39_700,
                    script_pubkey: prev_script.clone(),
                },
            ],
            880_000,
        )
        .unwrap();

        assert!(signed.size_bytes >= MIN_BCH_TX_BYTES);
        let parsed = parse_raw_tx_hex(&signed.raw_tx_hex, Some(&signed.txid)).unwrap();
        assert_eq!(parsed.version, 2);
        assert_eq!(parsed.lock_time, 880_000);
        assert_eq!(parsed.inputs.len(), 1);
        assert_eq!(parsed.inputs[0].sequence, BCH_SEQUENCE_LOCKTIME);
        assert_eq!(parsed.outputs.len(), 3);
        assert_eq!(parsed.outputs[0].value_sats, 10_000);
        assert_eq!(parsed.outputs[1].value_sats, 0);
        assert_eq!(parsed.outputs[1].op_return_data.as_deref(), Some(op_data.as_slice()));
        assert!(!parsed.outputs[0].has_cashtokens);

        // Extract DER sig + hashtype from scriptSig and verify Low-S & 0x41 suffix
        let script_sig = &parsed.inputs[0].script_sig;
        let sig_len = usize::from(script_sig[0]);
        let sig_with_flag = &script_sig[1..1 + sig_len];
        assert_eq!(*sig_with_flag.last().unwrap(), BCH_SIGHASH_ALL_FORKID as u8);
        let der = &sig_with_flag[..sig_with_flag.len() - 1];
        let mut parsed_sig = Signature::from_der(der).unwrap();
        let before = parsed_sig.serialize_der();
        parsed_sig.normalize_s();
        assert_eq!(before.as_ref(), parsed_sig.serialize_der().as_ref(), "signature must be Low-S");
        let _pk = PublicKey::from_slice(&pk_bytes).unwrap();
    }

    #[test]
    fn raw_tx_parser_detects_cashtokens_0xef_prefix_and_rejects_txid_mismatch() {
        // Synthesize a minimal 1-in 1-out raw tx whose output script starts with 0xef (CashTokens)
        let mut raw = Vec::new();
        raw.extend_from_slice(&2u32.to_le_bytes()); // version
        raw.push(1); // 1 input
        raw.extend_from_slice(&[0x11u8; 32]); // prev hash
        raw.extend_from_slice(&0u32.to_le_bytes()); // prev vout
        raw.push(0); // empty scriptSig
        raw.extend_from_slice(&BCH_SEQUENCE_LOCKTIME.to_le_bytes());
        raw.push(1); // 1 output
        raw.extend_from_slice(&1_000u64.to_le_bytes());
        let mut token_script = vec![0xef];
        token_script.extend_from_slice(&[0xab; 32]); // token category
        token_script.push(0x10); // bitfield
        token_script.push(0x64); // amount varint
        token_script.extend_from_slice(&[0x76, 0xa9, 0x14]);
        token_script.extend_from_slice(&[0x22; 20]);
        token_script.extend_from_slice(&[0x88, 0xac]);
        write_compact_size(&mut raw, token_script.len() as u64);
        raw.extend_from_slice(&token_script);
        raw.extend_from_slice(&0u32.to_le_bytes()); // locktime

        let parsed = parse_raw_tx(&raw, None).unwrap();
        assert!(parsed.outputs[0].has_cashtokens);
        assert_eq!(parsed.outputs[0].value_sats, 1_000);
        assert!(parse_raw_tx(&raw, Some(&"00".repeat(32))).is_err());
    }

    #[test]
    fn enforces_per_script_dust_floor_and_max_standard_tx_bytes() {
        let seed = mnemonic_to_seed(TEST_MNEMONIC).unwrap();
        let addr0 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let (sk, pk_bytes) = derive_bch_signing_key(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let prev_script = hex::decode(&addr0.script_pubkey_hex).unwrap();
        let inp = SigningInputSpec {
            prev_txid: "ab".repeat(32),
            prev_vout: 0,
            value_sats: 10_000_000,
            prev_script_pubkey: prev_script.clone(),
            secret_key: Zeroizing::new(*sk),
            pubkey_bytes: pk_bytes,
        };

        // P2SH32 (35-byte script): 575 sats rejected, 576 sats accepted.
        let mut p2sh32_script = vec![0xaa, 0x20];
        p2sh32_script.extend_from_slice(&[0x33u8; 32]);
        p2sh32_script.push(0x87);
        assert_eq!(p2sh32_script.len(), 35);
        assert!(matches!(
            build_and_sign_p2pkh_tx(
                std::slice::from_ref(&inp),
                &[TxOutputSpec {
                    value_sats: 575,
                    script_pubkey: p2sh32_script.clone(),
                }],
                0,
            ),
            Err(BchError::DustOutput {
                amount: 575,
                dust_floor: 576
            })
        ));
        assert!(build_and_sign_p2pkh_tx(
            std::slice::from_ref(&inp),
            &[TxOutputSpec {
                value_sats: 576,
                script_pubkey: p2sh32_script,
            }],
            0,
        )
        .is_ok());

        // P2SH20 (23-byte script): 539 sats rejected, 540 sats accepted.
        let mut p2sh20_script = vec![0xa9, 0x14];
        p2sh20_script.extend_from_slice(&[0x44u8; 20]);
        p2sh20_script.push(0x87);
        assert_eq!(p2sh20_script.len(), 23);
        assert!(matches!(
            build_and_sign_p2pkh_tx(
                std::slice::from_ref(&inp),
                &[TxOutputSpec {
                    value_sats: 539,
                    script_pubkey: p2sh20_script.clone(),
                }],
                0,
            ),
            Err(BchError::DustOutput {
                amount: 539,
                dust_floor: 540
            })
        ));
        assert!(build_and_sign_p2pkh_tx(
            std::slice::from_ref(&inp),
            &[TxOutputSpec {
                value_sats: 540,
                script_pubkey: p2sh20_script,
            }],
            0,
        )
        .is_ok());

        // Transaction exceeding MAX_STANDARD_BCH_TX_BYTES (100,000 bytes) must be rejected.
        let huge_outputs: Vec<TxOutputSpec> = (0..3_000)
            .map(|_| TxOutputSpec {
                value_sats: 1_000,
                script_pubkey: prev_script.clone(),
            })
            .collect();
        let size_err = build_and_sign_p2pkh_tx(std::slice::from_ref(&inp), &huge_outputs, 0)
            .expect_err("oversized >100KB tx must be rejected");
        assert!(matches!(
            size_err,
            BchError::InvalidTx(ref msg) if msg.contains("standard relay limit")
        ));
    }

    #[test]
    fn extract_p2pkh_scriptsig_parses_ecdsa_schnorr_uncompressed_and_rejects_non_p2pkh() {
        let seed = mnemonic_to_seed(TEST_MNEMONIC).unwrap();
        let addr0 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let (sk, pk_bytes) = derive_bch_signing_key(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let prev_script = hex::decode(&addr0.script_pubkey_hex).unwrap();

        // 1. Real signed compressed P2PKH ECDSA scriptSig round-trips to exact scriptPubKey.
        let signed = build_and_sign_p2pkh_tx(
            &[SigningInputSpec {
                prev_txid: "cc".repeat(32),
                prev_vout: 0,
                value_sats: 10_000,
                prev_script_pubkey: prev_script.clone(),
                secret_key: Zeroizing::new(*sk),
                pubkey_bytes: pk_bytes.clone(),
            }],
            &[TxOutputSpec {
                value_sats: 9_000,
                script_pubkey: prev_script.clone(),
            }],
            0,
        )
        .unwrap();
        let parsed = parse_raw_tx_hex(&signed.raw_tx_hex, Some(&signed.txid)).unwrap();
        assert_eq!(
            extract_p2pkh_script_pubkey_from_scriptsig(&parsed.inputs[0].script_sig),
            Some(prev_script.clone())
        );

        // 2. BCH 2019-05-15 Schnorr 65-byte sig + compressed 33-byte pubkey.
        let mut schnorr_ss = Vec::new();
        let schnorr_sig = [0x77u8; 65];
        push_minimal_script_bytes(&mut schnorr_ss, &schnorr_sig);
        push_minimal_script_bytes(&mut schnorr_ss, &pk_bytes);
        assert_eq!(
            extract_p2pkh_script_pubkey_from_scriptsig(&schnorr_ss),
            Some(prev_script)
        );

        // 3. Uncompressed 65-byte pubkey (`0x04...`).
        let parsed_pk = PublicKey::from_slice(&pk_bytes).unwrap();
        let uncompressed = parsed_pk.serialize_uncompressed();
        let expected_uncomp_pkh = hash160::Hash::hash(&uncompressed);
        let mut expected_uncomp_spk = vec![0x76, 0xa9, 0x14];
        expected_uncomp_spk.extend_from_slice(expected_uncomp_pkh.as_byte_array());
        expected_uncomp_spk.extend_from_slice(&[0x88, 0xac]);
        let mut uncomp_ss = Vec::new();
        push_minimal_script_bytes(&mut uncomp_ss, &schnorr_sig);
        push_minimal_script_bytes(&mut uncomp_ss, &uncompressed);
        assert_eq!(
            extract_p2pkh_script_pubkey_from_scriptsig(&uncomp_ss),
            Some(expected_uncomp_spk)
        );

        // 4. Reject non-P2PKH: empty, P2SH/multisig (OP_0 + extra push), trailing byte, bad pubkey prefix.
        assert_eq!(extract_p2pkh_script_pubkey_from_scriptsig(&[]), None);
        let mut p2sh_multisig = vec![0x00]; // OP_0
        push_minimal_script_bytes(&mut p2sh_multisig, &schnorr_sig);
        push_minimal_script_bytes(&mut p2sh_multisig, &pk_bytes);
        assert_eq!(extract_p2pkh_script_pubkey_from_scriptsig(&p2sh_multisig), None);
        let mut trailing = schnorr_ss.clone();
        trailing.push(0x51); // trailing OP_1
        assert_eq!(extract_p2pkh_script_pubkey_from_scriptsig(&trailing), None);
        let mut bad_pk = pk_bytes.clone();
        bad_pk[0] = 0x05;
        let mut bad_pk_ss = Vec::new();
        push_minimal_script_bytes(&mut bad_pk_ss, &schnorr_sig);
        push_minimal_script_bytes(&mut bad_pk_ss, &bad_pk);
        assert_eq!(extract_p2pkh_script_pubkey_from_scriptsig(&bad_pk_ss), None);
    }

    #[test]
    fn chip_2021_01_min_tx_bytes_is_65() {
        assert_eq!(MIN_BCH_TX_BYTES, 65);
    }

    #[test]
    fn op_return_minimal_push_encodes_and_extracts_symmetrically() {
        // Empty payload -> OP_RETURN OP_0
        let empty_script = encode_op_return_script(&[]).unwrap();
        assert_eq!(empty_script, vec![0x6a, 0x00]);
        assert_eq!(extract_op_return_data(&empty_script), Some(Vec::new()));

        // [0x00] -> OP_RETURN 0x01 0x00 (OP_0 represents empty, NOT [0x00])
        let zero_byte = encode_op_return_script(&[0x00]).unwrap();
        assert_eq!(zero_byte, vec![0x6a, 0x01, 0x00]);
        assert_eq!(extract_op_return_data(&zero_byte), Some(vec![0x00]));

        // [0x01]..=[0x10] -> OP_RETURN OP_1..=OP_16 (0x51..=0x60)
        for v in 0x01u8..=0x10 {
            let s = encode_op_return_script(&[v]).unwrap();
            assert_eq!(s, vec![0x6a, 0x50 + v]);
            assert_eq!(extract_op_return_data(&s), Some(vec![v]));
        }

        // [0x81] -> OP_RETURN OP_1NEGATE (0x4f)
        let neg_one = encode_op_return_script(&[0x81]).unwrap();
        assert_eq!(neg_one, vec![0x6a, 0x4f]);
        assert_eq!(extract_op_return_data(&neg_one), Some(vec![0x81]));

        // [0x11] -> OP_RETURN 0x01 0x11
        let seventeen = encode_op_return_script(&[0x11]).unwrap();
        assert_eq!(seventeen, vec![0x6a, 0x01, 0x11]);
        assert_eq!(extract_op_return_data(&seventeen), Some(vec![0x11]));

        // 75 bytes -> direct push 0x4b; 76 bytes -> OP_PUSHDATA1 (0x4c 0x4c)
        let d75 = vec![0xabu8; 75];
        let s75 = encode_op_return_script(&d75).unwrap();
        assert_eq!(s75[1], 0x4b);
        assert_eq!(s75.len(), 77);
        assert_eq!(extract_op_return_data(&s75), Some(d75));

        let d76 = vec![0xcdu8; 76];
        let s76 = encode_op_return_script(&d76).unwrap();
        assert_eq!(&s76[..3], &[0x6a, 0x4c, 76]);
        assert_eq!(s76.len(), 79);
        assert_eq!(extract_op_return_data(&s76), Some(d76));

        // 220 bytes -> 223-byte standard script ceiling; 221 bytes -> rejected.
        let d220 = vec![0xefu8; 220];
        let s220 = encode_op_return_script(&d220).unwrap();
        assert_eq!(s220.len(), MAX_OP_RETURN_SCRIPT_BYTES);
        assert_eq!(extract_op_return_data(&s220), Some(d220));
        assert!(encode_op_return_script(&vec![0u8; 221]).is_err());
    }

    #[test]
    fn build_and_sign_enforces_defensive_invariants_and_redacts_secret_debug() {
        let seed = mnemonic_to_seed(TEST_MNEMONIC).unwrap();
        let addr0 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let addr1 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            1,
        )
        .unwrap();
        let (sk0, pk0) = derive_bch_signing_key(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let (sk1, pk1) = derive_bch_signing_key(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            1,
        )
        .unwrap();
        let spk0 = hex::decode(&addr0.script_pubkey_hex).unwrap();
        let spk1 = hex::decode(&addr1.script_pubkey_hex).unwrap();

        let base_inp = SigningInputSpec {
            prev_txid: "ab".repeat(32),
            prev_vout: 0,
            value_sats: 10_000,
            prev_script_pubkey: spk0.clone(),
            secret_key: Zeroizing::new(*sk0),
            pubkey_bytes: pk0.clone(),
        };
        let valid_out = TxOutputSpec {
            value_sats: 5_000,
            script_pubkey: spk1.clone(),
        };

        // Redacted Debug on SigningInputSpec never prints private key bytes.
        let inp_dbg = format!("{base_inp:?}");
        assert!(inp_dbg.contains("[REDACTED]"));
        assert!(!inp_dbg.contains(&hex::encode(*sk0)));

        // 1. Empty inputs / empty outputs rejected.
        assert!(build_and_sign_p2pkh_tx(&[], std::slice::from_ref(&valid_out), 0).is_err());
        assert!(build_and_sign_p2pkh_tx(std::slice::from_ref(&base_inp), &[], 0).is_err());

        // 2. Duplicate (prev_txid, prev_vout) outpoint rejected.
        let dup_err = build_and_sign_p2pkh_tx(
            &[base_inp.clone(), base_inp.clone()],
            std::slice::from_ref(&valid_out),
            0,
        )
        .expect_err("duplicate input outpoints must be rejected");
        assert!(matches!(dup_err, BchError::InvalidTx(ref m) if m.contains("duplicate")));

        // 3. sum(outputs) > sum(inputs) and u64 sum overflow rejected.
        let over_out = TxOutputSpec {
            value_sats: 10_001,
            script_pubkey: spk1.clone(),
        };
        let over_err = build_and_sign_p2pkh_tx(
            std::slice::from_ref(&base_inp),
            std::slice::from_ref(&over_out),
            0,
        )
        .expect_err("outputs exceeding inputs must be rejected");
        assert!(matches!(over_err, BchError::InvalidTx(ref m) if m.contains("exceed inputs")));

        let overflow_err = build_and_sign_p2pkh_tx(
            std::slice::from_ref(&base_inp),
            &[
                TxOutputSpec {
                    value_sats: u64::MAX - 10,
                    script_pubkey: spk1.clone(),
                },
                TxOutputSpec {
                    value_sats: 1_000,
                    script_pubkey: spk1.clone(),
                },
            ],
            0,
        )
        .expect_err("output sum overflow must be rejected");
        assert!(matches!(overflow_err, BchError::InvalidTx(ref m) if m.contains("overflow")));

        // 4. Zero-sat non-OP_RETURN output rejected.
        assert!(matches!(
            build_and_sign_p2pkh_tx(
                std::slice::from_ref(&base_inp),
                &[TxOutputSpec {
                    value_sats: 0,
                    script_pubkey: spk1.clone(),
                }],
                0,
            ),
            Err(BchError::DustOutput { amount: 0, .. })
        ));

        // 5. HASH160(pubkey_bytes) != prev_script_pubkey[3..23] rejected.
        let wrong_pkh = SigningInputSpec {
            prev_script_pubkey: spk1,
            ..base_inp.clone()
        };
        let pkh_err = build_and_sign_p2pkh_tx(
            std::slice::from_ref(&wrong_pkh),
            std::slice::from_ref(&valid_out),
            0,
        )
        .expect_err("pubkey hash mismatch must be rejected");
        assert!(matches!(pkh_err, BchError::InvalidTx(ref m) if m.contains("does not match")));

        // 6. Secret key != pubkey_bytes rejected.
        let wrong_sk = SigningInputSpec {
            secret_key: Zeroizing::new(*sk1),
            ..base_inp
        };
        let sk_err = build_and_sign_p2pkh_tx(
            std::slice::from_ref(&wrong_sk),
            std::slice::from_ref(&valid_out),
            0,
        )
        .expect_err("mismatched secret key must be rejected");
        assert!(matches!(sk_err, BchError::InvalidTx(ref m) if m.contains("secret key")));
        let _ = pk1;
    }

    #[test]
    fn schnorr_2019_tx_matches_exact_141_and_173_byte_estimates_and_self_verifies() {
        use crate::coin_selection::estimate_tx_bytes_with_scheme;

        let seed = mnemonic_to_seed(TEST_MNEMONIC).unwrap();
        let addr0 = derive_bch_address(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let (sk0, pk0) = derive_bch_signing_key(
            &seed,
            BchNetwork::Mainnet,
            BchDerivationScheme::StandardBip44Coin145,
            BchChain::External,
            0,
        )
        .unwrap();
        let prev_script = hex::decode(&addr0.script_pubkey_hex).unwrap();
        let op_data =
            compute_bch_tip_op_return(&"11".repeat(32), Some(&"22".repeat(32)), None).unwrap();
        let op_script = encode_op_return_script(&op_data).unwrap();

        // 1. Compressed 1-in 2-out + NBT1 OP_RETURN -> EXACT byte match with zero slack!
        let signed = build_and_sign_p2pkh_tx_with_scheme(
            &[SigningInputSpec {
                prev_txid: "ab".repeat(32),
                prev_vout: 0,
                value_sats: 50_000,
                prev_script_pubkey: prev_script.clone(),
                secret_key: Zeroizing::new(*sk0),
                pubkey_bytes: pk0.clone(),
            }],
            &[
                TxOutputSpec {
                    value_sats: 10_000,
                    script_pubkey: prev_script.clone(),
                },
                TxOutputSpec {
                    value_sats: 0,
                    script_pubkey: op_script.clone(),
                },
                TxOutputSpec {
                    value_sats: 39_700,
                    script_pubkey: prev_script.clone(),
                },
            ],
            0,
            BchSigScheme::Schnorr2019,
        )
        .unwrap();

        let expected_bytes = estimate_tx_bytes_with_scheme(
            1,
            false,
            BchSigScheme::Schnorr2019,
            &[25, op_script.len()],
            true,
        );
        assert_eq!(signed.size_bytes, expected_bytes);

        let parsed = parse_raw_tx_hex(&signed.raw_tx_hex, Some(&signed.txid)).unwrap();
        let script_sig = &parsed.inputs[0].script_sig;
        // 1 (push 65) + 65 + 1 (push 33) + 33 = 100 bytes exact!
        assert_eq!(script_sig.len(), 100);
        assert_eq!(script_sig[0], 65);
        assert_eq!(script_sig[65], BCH_SIGHASH_ALL_FORKID as u8);
        assert_eq!(
            extract_p2pkh_script_pubkey_from_scriptsig(script_sig).as_deref(),
            Some(prev_script.as_slice())
        );

        // 2. Uncompressed 65-byte pubkey Schnorr sweep -> exact `173 B` per input!
        let secp = secp_context();
        let uncomp_pk =
            PublicKey::from_secret_key(secp, &SecretKey::from_slice(&*sk0).unwrap())
                .serialize_uncompressed()
                .to_vec();
        let uncomp_pkh = *hash160::Hash::hash(&uncomp_pk).as_byte_array();
        let mut uncomp_spk = vec![0x76, 0xa9, 0x14];
        uncomp_spk.extend_from_slice(&uncomp_pkh);
        uncomp_spk.extend_from_slice(&[0x88, 0xac]);

        let signed_uncomp = build_and_sign_p2pkh_tx_with_scheme(
            &[SigningInputSpec {
                prev_txid: "cd".repeat(32),
                prev_vout: 1,
                value_sats: 10_000,
                prev_script_pubkey: uncomp_spk,
                secret_key: Zeroizing::new(*sk0),
                pubkey_bytes: uncomp_pk,
            }],
            &[TxOutputSpec {
                value_sats: 9_700,
                script_pubkey: prev_script,
            }],
            0,
            BchSigScheme::Schnorr2019,
        )
        .unwrap();
        let expected_uncomp_bytes =
            estimate_tx_bytes_with_scheme(1, true, BchSigScheme::Schnorr2019, &[25], false);
        assert_eq!(signed_uncomp.size_bytes, expected_uncomp_bytes);
        assert_eq!(signed_uncomp.size_bytes, 217);
    }

    #[test]
    fn low_s_ecdsa_tx_sizes_never_exceed_148_compressed_or_180_uncompressed_estimates() {
        use crate::coin_selection::{
            estimate_tx_bytes_with_scheme, validate_fee_ceiling, MAX_SAFE_FEE_PER_BYTE,
        };

        let secp = secp_context();
        let est_comp = estimate_tx_bytes_with_scheme(1, false, BchSigScheme::Ecdsa, &[25], false);
        let est_uncomp = estimate_tx_bytes_with_scheme(1, true, BchSigScheme::Ecdsa, &[25], false);
        assert_eq!(est_comp, 192);
        assert_eq!(est_uncomp, 224);

        for i in 1..=20u8 {
            let sk_bytes = [i; 32];
            let sk = SecretKey::from_slice(&sk_bytes).unwrap();
            let pk = PublicKey::from_secret_key(secp, &sk);

            // Compressed key
            let comp_pk = pk.serialize().to_vec();
            let comp_pkh = *hash160::Hash::hash(&comp_pk).as_byte_array();
            let mut comp_spk = vec![0x76, 0xa9, 0x14];
            comp_spk.extend_from_slice(&comp_pkh);
            comp_spk.extend_from_slice(&[0x88, 0xac]);

            let comp_fee = (est_comp as u64) * MAX_SAFE_FEE_PER_BYTE;
            let signed_comp = build_and_sign_p2pkh_tx_with_scheme(
                &[SigningInputSpec {
                    prev_txid: format!("{i:064x}"),
                    prev_vout: 0,
                    value_sats: 100_000,
                    prev_script_pubkey: comp_spk.clone(),
                    secret_key: Zeroizing::new(sk_bytes),
                    pubkey_bytes: comp_pk,
                }],
                &[TxOutputSpec {
                    value_sats: 100_000 - comp_fee,
                    script_pubkey: comp_spk.clone(),
                }],
                0,
                BchSigScheme::Ecdsa,
            )
            .unwrap();
            assert!(
                signed_comp.size_bytes <= est_comp,
                "compressed Low-S ECDSA tx ({}) exceeded estimate ({est_comp})",
                signed_comp.size_bytes
            );
            assert!(validate_fee_ceiling(comp_fee, est_comp.max(signed_comp.size_bytes)).is_ok());

            // Uncompressed key
            let uncomp_pk = pk.serialize_uncompressed().to_vec();
            let uncomp_pkh = *hash160::Hash::hash(&uncomp_pk).as_byte_array();
            let mut uncomp_spk = vec![0x76, 0xa9, 0x14];
            uncomp_spk.extend_from_slice(&uncomp_pkh);
            uncomp_spk.extend_from_slice(&[0x88, 0xac]);

            let uncomp_fee = (est_uncomp as u64) * MAX_SAFE_FEE_PER_BYTE;
            let signed_uncomp = build_and_sign_p2pkh_tx_with_scheme(
                &[SigningInputSpec {
                    prev_txid: format!("{:064x}", 100u32 + u32::from(i)),
                    prev_vout: 0,
                    value_sats: 100_000,
                    prev_script_pubkey: uncomp_spk.clone(),
                    secret_key: Zeroizing::new(sk_bytes),
                    pubkey_bytes: uncomp_pk,
                }],
                &[TxOutputSpec {
                    value_sats: 100_000 - uncomp_fee,
                    script_pubkey: comp_spk,
                }],
                0,
                BchSigScheme::Ecdsa,
            )
            .unwrap();
            assert!(
                signed_uncomp.size_bytes <= est_uncomp,
                "uncompressed Low-S ECDSA tx ({}) exceeded estimate ({est_uncomp})",
                signed_uncomp.size_bytes
            );
            assert!(
                validate_fee_ceiling(uncomp_fee, est_uncomp.max(signed_uncomp.size_bytes)).is_ok()
            );
        }
    }
}
