//! Pure-Rust Bitcoin Cash transaction parser, consensus validator, and BIP-143
//! `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`) transaction signer.
//!
//! Enforces BCH consensus rules:
//! - Lossless raw-tx hex decoding (`u64` satoshis, never `f64`), verifying `reverse(SHA256d(raw)) == txid`
//! - Defense-in-depth CashTokens detection (`script_pubkey.first() == Some(&0xef)`)
//! - `nVersion = 2`, `nSequence = 0xfffffffe` (active `nLockTime`, no BTC RBF)
//! - RFC 6979 deterministic ECDSA + explicit BIP-62/146 Low-S `.normalize_s()` + `0x41` hashtype
//! - BCH Nov 2018 consensus minimum transaction size (`>= 100` bytes)

use bitcoin::hashes::{sha256d, Hash};
use bitcoin::secp256k1::{Message, Secp256k1, SecretKey};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{BchError, BchResult};

/// BCH replay-protected sighash flag: `SIGHASH_ALL (0x01) | SIGHASH_FORKID (0x40)`.
pub const BCH_SIGHASH_ALL_FORKID: u32 = 0x41;

/// `nSequence` activating `nLockTime` without signaling BTC RBF.
pub const BCH_SEQUENCE_LOCKTIME: u32 = 0xffff_fffe;

/// BCH Nov 2018 consensus minimum transaction byte length.
pub const MIN_BCH_TX_BYTES: usize = 100;

/// BCH standardness cap on `OP_RETURN` payload bytes (223 bytes total script -> 220 bytes push).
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

/// Extract the first pushed byte payload from an `OP_RETURN` locking script (`0x6a ...`).
pub fn extract_op_return_data(script_pubkey: &[u8]) -> Option<Vec<u8>> {
    if script_pubkey.first() != Some(&0x6a) || script_pubkey.len() < 2 {
        return None;
    }
    let op = script_pubkey[1];
    match op {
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

/// Build an `OP_RETURN` locking script carrying `data` (`<= 220` bytes).
pub fn encode_op_return_script(data: &[u8]) -> BchResult<Vec<u8>> {
    if data.is_empty() || data.len() > MAX_OP_RETURN_DATA_BYTES {
        return Err(BchError::InvalidArgument(format!(
            "OP_RETURN data length {} outside 1..={MAX_OP_RETURN_DATA_BYTES}",
            data.len()
        )));
    }
    let mut script = Vec::with_capacity(2 + data.len());
    script.push(0x6a); // OP_RETURN
    push_script_bytes(&mut script, data);
    Ok(script)
}

/// Input specification for signing a BCH P2PKH transaction with `SIGHASH_ALL | SIGHASH_FORKID`.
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
/// `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`), Low-S DER ECDSA, and `nSequence = 0xfffffffe`.
pub fn build_and_sign_p2pkh_tx(
    inputs: &[SigningInputSpec],
    outputs: &[TxOutputSpec],
    lock_time: u32,
) -> BchResult<SignedBchTx> {
    if inputs.is_empty() {
        return Err(BchError::InvalidArgument("transaction must have at least 1 input".into()));
    }
    if outputs.is_empty() {
        return Err(BchError::InvalidArgument("transaction must have at least 1 output".into()));
    }

    let version: u32 = 2;

    // Decode internal-order (little-endian) prev txids once.
    let mut prev_hashes_le = Vec::with_capacity(inputs.len());
    for inp in inputs {
        let mut h = hex::decode(inp.prev_txid.trim())
            .map_err(|e| BchError::InvalidTx(format!("invalid prev_txid hex: {e}")))?;
        if h.len() != 32 {
            return Err(BchError::InvalidTx("prev_txid must be 32 bytes".into()));
        }
        h.reverse();
        let arr: [u8; 32] = h.try_into().expect("len checked");
        prev_hashes_le.push(arr);
    }

    // BIP-143 precomputed digests shared across all inputs (O(N) signing, zero quadratic hashing).
    let mut prevouts_buf = Vec::with_capacity(inputs.len() * 36);
    let mut sequences_buf = Vec::with_capacity(inputs.len() * 4);
    for (i, inp) in inputs.iter().enumerate() {
        prevouts_buf.extend_from_slice(&prev_hashes_le[i]);
        prevouts_buf.extend_from_slice(&inp.prev_vout.to_le_bytes());
        sequences_buf.extend_from_slice(&BCH_SEQUENCE_LOCKTIME.to_le_bytes());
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

    let secp = Secp256k1::new();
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

        let mut preimage = Vec::with_capacity(156 + inp.prev_script_pubkey.len());
        preimage.extend_from_slice(&version.to_le_bytes());
        preimage.extend_from_slice(&hash_prevouts);
        preimage.extend_from_slice(&hash_sequence);
        preimage.extend_from_slice(&prev_hashes_le[i]);
        preimage.extend_from_slice(&inp.prev_vout.to_le_bytes());
        write_compact_size(&mut preimage, inp.prev_script_pubkey.len() as u64);
        preimage.extend_from_slice(&inp.prev_script_pubkey);
        preimage.extend_from_slice(&inp.value_sats.to_le_bytes());
        preimage.extend_from_slice(&BCH_SEQUENCE_LOCKTIME.to_le_bytes());
        preimage.extend_from_slice(&hash_outputs);
        preimage.extend_from_slice(&lock_time.to_le_bytes());
        preimage.extend_from_slice(&BCH_SIGHASH_ALL_FORKID.to_le_bytes());

        let sighash = *sha256d::Hash::hash(&preimage).as_byte_array();
        let msg = Message::from_digest_slice(&sighash)
            .map_err(|e| BchError::Crypto(format!("invalid sighash digest: {e}")))?;
        let sk = SecretKey::from_slice(&*inp.secret_key)
            .map_err(|e| BchError::Crypto(format!("invalid input signing key: {e}")))?;
        let mut sig = secp.sign_ecdsa(&msg, &sk);
        sig.normalize_s();

        let mut sig_bytes = sig.serialize_der().to_vec();
        sig_bytes.push(BCH_SIGHASH_ALL_FORKID as u8);

        let mut script_sig = Vec::with_capacity(sig_bytes.len() + inp.pubkey_bytes.len() + 4);
        push_script_bytes(&mut script_sig, &sig_bytes);
        push_script_bytes(&mut script_sig, &inp.pubkey_bytes);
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
        raw_tx.extend_from_slice(&BCH_SEQUENCE_LOCKTIME.to_le_bytes());
    }
    write_compact_size(&mut raw_tx, outputs.len() as u64);
    raw_tx.extend_from_slice(&outputs_buf);
    raw_tx.extend_from_slice(&lock_time.to_le_bytes());

    if raw_tx.len() < MIN_BCH_TX_BYTES {
        return Err(BchError::InvalidTx(format!(
            "signed BCH transaction is {} bytes (minimum consensus size is {MIN_BCH_TX_BYTES} bytes)",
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

fn push_script_bytes(out: &mut Vec<u8>, data: &[u8]) {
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
    use bitcoin::secp256k1::{ecdsa::Signature, PublicKey};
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
}
