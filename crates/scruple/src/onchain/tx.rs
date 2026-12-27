//! Scruple L1 canonical transaction binary codec, non-malleable txid/wtxid,
//! reorg-safe sighash, consensus-equivalent single-sig/multisig verification,
//! and Ownership-Proven FSS-RBF (`TxBump`).

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;

use scruple_cash_core::{
    address_hash_from_pubkey, blake3_domain, check_signature_hints_fast, is_supported_addr_version,
    multisig_address_hash, sign_message, validate_public_key_curve, verify_signature, Decoder,
    Encoder, Hash32, Network, ADDR_VERSION_MULTISIG_SQISIGN_L1, ADDR_VERSION_SQISIGN_L1,
    MAX_MULTISIG_KEYS, PK_LEN, SIG_LEN,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub const MAX_TX_IO: usize = 1_024;
pub const MAX_TX_SIZE: usize = 100_000;
pub const MIN_TX_AUTH_BYTES: usize = 1 + PK_LEN + SIG_LEN;
pub const MAX_RBF_SHRINK_PROOFS: usize = 4;
pub const BLOCK_VERSION: u8 = 1;
pub const BLOCK_HEADER_BYTES: usize = 85;
pub const MAX_SIGN_ATTEMPTS: usize = 4;

/// Sign a message with an SQIsign Level 1 secret key, retrying up to [`MAX_SIGN_ATTEMPTS`]
/// times on probabilistic rejection events and verifying canonical fast-path signature hints.
pub fn sign_message_checked(
    pubkey: &[u8; PK_LEN],
    sk: &[u8],
    msg: &[u8],
) -> Result<[u8; SIG_LEN], String> {
    let mut last_err = String::from("SQIsign signing failed");
    for _ in 0..MAX_SIGN_ATTEMPTS {
        match sign_message(sk, msg) {
            Ok(sig) => match check_signature_hints_fast(pubkey, &sig) {
                Ok(()) => return Ok(sig),
                Err(e) => last_err = format!("SQIsign fast hint check failed: {e}"),
            },
            Err(e) => last_err = format!("SQIsign sign failed: {e}"),
        }
    }
    Err(last_err)
}

/// Deterministic genesis block hash (`BLAKE3("scruple-header-v1", header_85_bytes)`) for
/// Scruple Mainnet, Testnet, and Devnet — matching consensus `genesis_block` bit-for-bit.
pub fn expected_genesis_hash(network: Network) -> Hash32 {
    let (seed, timestamp, initial_target_bits): (&[u8], u64, u32) = match network {
        Network::Mainnet => (b"scruple-mainnet-genesis-v1", 1_796_421_600, 0x1e0f_ffff),
        Network::Testnet => (b"scruple-testnet-genesis-v1", 1_796_256_000, 0x1f0f_ffff),
        Network::Devnet => (b"scruple-devnet-genesis-v1", 1_796_256_000, 0x200f_ffff),
    };
    let mut commit_data = Vec::with_capacity(seed.len() + 8);
    commit_data.extend_from_slice(seed);
    commit_data.extend_from_slice(&timestamp.to_le_bytes());
    let commitment = blake3_domain(b"scruple-genesis-v1", &commit_data);

    let coinbase = Transaction::new_coinbase(0, commitment, crate::GRAINS_PER_SCRUPLE);
    let tx_root = blake3_domain(b"scruple-merkle-leaf", &coinbase.txid());
    let wt_root = blake3_domain(b"scruple-merkle-leaf", &coinbase.wtxid());
    let mut combined = [0u8; 64];
    combined[..32].copy_from_slice(&tx_root);
    combined[32..].copy_from_slice(&wt_root);
    let merkle_root = blake3_domain(b"scruple-block-root-v1", &combined);

    let mut header = [0u8; BLOCK_HEADER_BYTES];
    header[0] = BLOCK_VERSION;
    header[1..33].copy_from_slice(&commitment);
    header[33..65].copy_from_slice(&merkle_root);
    header[65..73].copy_from_slice(&timestamp.to_le_bytes());
    header[73..77].copy_from_slice(&initial_target_bits.to_le_bytes());
    header[77..85].copy_from_slice(&0u64.to_le_bytes());
    blake3_domain(b"scruple-header-v1", &header)
}

/// Validate compact PoW `target_bits` (Bitcoin nBits style) encodes a non-zero positive 256-bit target.
pub fn validate_compact_target_bits(bits: u32) -> bool {
    let exp = (bits >> 24) as usize;
    let mant = bits & 0x00ff_ffff;
    if exp == 0 || exp > 32 || mant == 0 || (mant & 0x0080_0000) != 0 {
        return false;
    }
    let mut bytes = [0u8; 32];
    let mant_bytes = [(mant >> 16) as u8, (mant >> 8) as u8, mant as u8];
    let start = 32usize.saturating_sub(exp);
    for (i, &b) in mant_bytes.iter().enumerate() {
        let idx = start + i;
        if idx < 32 {
            bytes[idx] = b;
        }
    }
    bytes.iter().any(|&b| b != 0)
}

/// Cryptographically verify a serialized 85-byte Scruple block header hex against its reported
/// `hash`, `prev_hash`, `merkle_root`, `timestamp`, `target_bits`, and `nonce`.
pub fn verify_block_header_hex(
    hex_str: &str,
    expected_hash_hex: &str,
    expected_prev_hash_hex: &str,
    expected_merkle_root_hex: &str,
    expected_timestamp: u64,
    expected_target_bits: Option<u32>,
    expected_nonce: Option<u64>,
) -> Result<(), String> {
    let raw = hex::decode(hex_str.trim()).map_err(|e| format!("invalid header hex: {e}"))?;
    if raw.len() != BLOCK_HEADER_BYTES {
        return Err(format!(
            "block header length {} != expected {BLOCK_HEADER_BYTES} bytes",
            raw.len()
        ));
    }
    if raw[0] != BLOCK_VERSION {
        return Err(format!("unsupported block header version {}", raw[0]));
    }
    let computed_hash = hex::encode(blake3_domain(b"scruple-header-v1", &raw));
    if !computed_hash.eq_ignore_ascii_case(expected_hash_hex.trim()) {
        return Err("block header BLAKE3 hash mismatch".into());
    }
    let prev_hex = hex::encode(&raw[1..33]);
    if !prev_hex.eq_ignore_ascii_case(expected_prev_hash_hex.trim()) {
        return Err("block header prev_hash mismatch".into());
    }
    let merkle_hex = hex::encode(&raw[33..65]);
    if !merkle_hex.eq_ignore_ascii_case(expected_merkle_root_hex.trim()) {
        return Err("block header merkle_root mismatch".into());
    }
    let ts = u64::from_le_bytes(
        raw[65..73]
            .try_into()
            .map_err(|_| "header timestamp slice error")?,
    );
    if ts != expected_timestamp {
        return Err(format!(
            "block header timestamp {ts} != reported {expected_timestamp}"
        ));
    }
    let target_bits = u32::from_le_bytes(
        raw[73..77]
            .try_into()
            .map_err(|_| "header target_bits slice error")?,
    );
    if !validate_compact_target_bits(target_bits) {
        return Err(format!(
            "block header has invalid compact target_bits 0x{target_bits:08x}"
        ));
    }
    if let Some(exp_bits) = expected_target_bits
        && exp_bits != target_bits
    {
        return Err(format!(
            "block header target_bits 0x{target_bits:08x} != reported 0x{exp_bits:08x}"
        ));
    }
    let nonce = u64::from_le_bytes(
        raw[77..85]
            .try_into()
            .map_err(|_| "header nonce slice error")?,
    );
    if let Some(exp_nonce) = expected_nonce
        && exp_nonce != nonce
    {
        return Err(format!(
            "block header nonce {nonce} != reported {exp_nonce}"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OutPoint {
    pub height: u64,
    pub tx_index: u32,
    pub out_index: u32,
}

impl OutPoint {
    pub fn encode(&self, enc: &mut Encoder) {
        enc.write_varint(self.height);
        enc.write_varint(self.tx_index as u64);
        enc.write_varint(self.out_index as u64);
    }

    pub fn decode(dec: &mut Decoder<'_>) -> Result<Self, String> {
        let height = dec.read_varint().map_err(|e| e.to_string())?;
        let tx_index = dec
            .read_varint_usize(u32::MAX as usize)
            .map_err(|e| e.to_string())? as u32;
        let out_index = dec
            .read_varint_usize(u32::MAX as usize)
            .map_err(|e| e.to_string())? as u32;
        Ok(Self {
            height,
            tx_index,
            out_index,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Output {
    pub addr_version: u8,
    pub addr_hash: Hash32,
    pub amount: u64,
}

impl Output {
    pub fn encode(&self, enc: &mut Encoder) {
        enc.write_u8(self.addr_version);
        enc.write_bytes(&self.addr_hash);
        enc.write_varint(self.amount);
    }

    pub fn decode(dec: &mut Decoder<'_>) -> Result<Self, String> {
        let addr_version = dec.read_u8().map_err(|e| e.to_string())?;
        let addr_hash = dec.read_array::<32>().map_err(|e| e.to_string())?;
        let amount = dec.read_varint().map_err(|e| e.to_string())?;
        Ok(Self {
            addr_version,
            addr_hash,
            amount,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum TxAuth {
    SingleSig {
        pubkey: [u8; PK_LEN],
        sig: [u8; SIG_LEN],
    },
    Multisig {
        threshold: u8,
        pubkeys: Vec<[u8; PK_LEN]>,
        sigs: Vec<(u8, [u8; SIG_LEN])>,
    },
}

impl TxAuth {
    pub fn addr_version(&self) -> u8 {
        match self {
            Self::SingleSig { .. } => ADDR_VERSION_SQISIGN_L1,
            Self::Multisig { .. } => ADDR_VERSION_MULTISIG_SQISIGN_L1,
        }
    }

    pub fn addr_hash(&self) -> Result<Hash32, String> {
        match self {
            Self::SingleSig { pubkey, .. } => Ok(address_hash_from_pubkey(pubkey)),
            Self::Multisig {
                threshold, pubkeys, ..
            } => multisig_address_hash(*threshold, pubkeys).map_err(|e| e.to_string()),
        }
    }

    pub fn validate_structure(&self) -> Result<(), String> {
        match self {
            Self::SingleSig { .. } => Ok(()),
            Self::Multisig {
                threshold,
                pubkeys,
                sigs,
            } => {
                if pubkeys.is_empty() || pubkeys.len() > MAX_MULTISIG_KEYS {
                    return Err(format!(
                        "multisig key count {} out of range 1..={MAX_MULTISIG_KEYS}",
                        pubkeys.len()
                    ));
                }
                if *threshold == 0 || (*threshold as usize) > pubkeys.len() {
                    return Err(format!(
                        "multisig threshold {threshold} out of range 1..={}",
                        pubkeys.len()
                    ));
                }
                for w in pubkeys.windows(2) {
                    if w[0] >= w[1] {
                        return Err(
                            "multisig pubkeys must be strictly sorted ascending without duplicates"
                                .into(),
                        );
                    }
                }
                if sigs.len() != *threshold as usize {
                    return Err(format!(
                        "multisig signature count {} != threshold {threshold}",
                        sigs.len()
                    ));
                }
                let n = pubkeys.len() as u8;
                for (i, (signer_idx, _)) in sigs.iter().enumerate() {
                    if *signer_idx >= n {
                        return Err(format!(
                            "multisig signer index {signer_idx} >= key count {n}"
                        ));
                    }
                    if i > 0 && sigs[i - 1].0 >= *signer_idx {
                        return Err(
                            "multisig signer indices must be strictly sorted ascending without duplicates"
                                .into(),
                        );
                    }
                }
                Ok(())
            }
        }
    }

    pub fn encode(&self, enc: &mut Encoder) {
        match self {
            Self::SingleSig { pubkey, sig } => {
                enc.write_u8(ADDR_VERSION_SQISIGN_L1);
                enc.write_bytes(pubkey);
                enc.write_bytes(sig);
            }
            Self::Multisig {
                threshold,
                pubkeys,
                sigs,
            } => {
                enc.write_u8(ADDR_VERSION_MULTISIG_SQISIGN_L1);
                enc.write_u8(*threshold);
                enc.write_u8(u8::try_from(pubkeys.len()).unwrap_or(u8::MAX));
                for pk in pubkeys {
                    enc.write_bytes(pk);
                }
                enc.write_u8(u8::try_from(sigs.len()).unwrap_or(u8::MAX));
                for (signer_idx, sig) in sigs {
                    enc.write_u8(*signer_idx);
                    enc.write_bytes(sig);
                }
            }
        }
    }

    pub fn decode(dec: &mut Decoder<'_>) -> Result<Self, String> {
        let tag = dec.read_u8().map_err(|e| e.to_string())?;
        match tag {
            ADDR_VERSION_SQISIGN_L1 => {
                let pubkey = dec.read_array::<PK_LEN>().map_err(|e| e.to_string())?;
                let sig = dec.read_array::<SIG_LEN>().map_err(|e| e.to_string())?;
                Ok(Self::SingleSig { pubkey, sig })
            }
            ADDR_VERSION_MULTISIG_SQISIGN_L1 => {
                let threshold = dec.read_u8().map_err(|e| e.to_string())?;
                let n = dec.read_u8().map_err(|e| e.to_string())?;
                if threshold == 0 {
                    return Err("multisig threshold cannot be 0".into());
                }
                if n == 0 || (n as usize) > MAX_MULTISIG_KEYS {
                    return Err(format!(
                        "multisig key count {n} out of range 1..={MAX_MULTISIG_KEYS}"
                    ));
                }
                if threshold > n {
                    return Err(format!(
                        "multisig threshold {threshold} exceeds key count {n}"
                    ));
                }
                let min_needed = (n as usize) * PK_LEN + 1 + (threshold as usize) * (1 + SIG_LEN);
                if dec.remaining() < min_needed {
                    return Err("unexpected EOF decoding multisig auth".into());
                }
                let mut pubkeys = Vec::with_capacity(n as usize);
                for i in 0..(n as usize) {
                    let pk = dec.read_array::<PK_LEN>().map_err(|e| e.to_string())?;
                    if i > 0 && pubkeys[i - 1] >= pk {
                        return Err("multisig pubkeys must be strictly sorted ascending".into());
                    }
                    pubkeys.push(pk);
                }
                let m = dec.read_u8().map_err(|e| e.to_string())?;
                if m != threshold {
                    return Err(format!(
                        "multisig signature count {m} != threshold {threshold}"
                    ));
                }
                if dec.remaining() < (m as usize) * (1 + SIG_LEN) {
                    return Err("unexpected EOF decoding multisig signatures".into());
                }
                let mut sigs: Vec<(u8, [u8; SIG_LEN])> = Vec::with_capacity(m as usize);
                for i in 0..(m as usize) {
                    let signer_idx = dec.read_u8().map_err(|e| e.to_string())?;
                    if signer_idx >= n {
                        return Err(format!(
                            "multisig signer index {signer_idx} >= key count {n}"
                        ));
                    }
                    if i > 0 && sigs[i - 1].0 >= signer_idx {
                        return Err(
                            "multisig signer indices must be strictly sorted ascending".into(),
                        );
                    }
                    let sig = dec.read_array::<SIG_LEN>().map_err(|e| e.to_string())?;
                    sigs.push((signer_idx, sig));
                }
                Ok(Self::Multisig {
                    threshold,
                    pubkeys,
                    sigs,
                })
            }
            _ => Err(format!("unsupported TxAuth tag {tag}")),
        }
    }

    pub fn verify(&self, message: &[u8]) -> Result<(), String> {
        self.validate_structure()?;
        match self {
            Self::SingleSig { pubkey, sig } => {
                check_signature_hints_fast(pubkey, sig).map_err(|e| e.to_string())?;
                verify_signature(pubkey, message, sig).map_err(|e| e.to_string())
            }
            Self::Multisig {
                threshold,
                pubkeys,
                sigs,
            } => {
                if sigs.len() != *threshold as usize {
                    return Err(format!(
                        "multisig sig count {} != threshold {threshold}",
                        sigs.len()
                    ));
                }
                for pk in pubkeys {
                    validate_public_key_curve(pk).map_err(|e| e.to_string())?;
                }
                for (idx, sig) in sigs {
                    let pk = pubkeys
                        .get(*idx as usize)
                        .ok_or_else(|| format!("multisig signer index {idx} out of bounds"))?;
                    check_signature_hints_fast(pk, sig).map_err(|e| e.to_string())?;
                    verify_signature(pk, message, sig).map_err(|e| e.to_string())?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Utxo {
    pub txid: Hash32,
    pub output: Output,
    pub is_coinbase: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    pub coinbase_height: Option<u64>,
    pub inputs: Vec<OutPoint>,
    pub outputs: Vec<Output>,
    pub auth: Vec<TxAuth>,
}

impl Transaction {
    pub fn is_coinbase(&self) -> bool {
        self.coinbase_height.is_some()
    }

    pub fn new_coinbase(height: u64, reward_addr: Hash32, amount: u64) -> Self {
        Self {
            coinbase_height: Some(height),
            inputs: Vec::new(),
            outputs: vec![Output {
                addr_version: ADDR_VERSION_SQISIGN_L1,
                addr_hash: reward_addr,
                amount,
            }],
            auth: Vec::new(),
        }
    }

    pub fn encode_body(&self, enc: &mut Encoder) {
        match self.coinbase_height {
            Some(h) => {
                enc.write_u8(1);
                enc.write_varint(h);
            }
            None => {
                enc.write_u8(0);
                enc.write_varint(self.inputs.len() as u64);
                for inp in &self.inputs {
                    inp.encode(enc);
                }
            }
        }
        enc.write_varint(self.outputs.len() as u64);
        for out in &self.outputs {
            out.encode(enc);
        }
    }

    pub fn encode(&self, enc: &mut Encoder) {
        self.encode_body(enc);
        if !self.is_coinbase() {
            enc.write_varint(self.auth.len() as u64);
            for a in &self.auth {
                a.encode(enc);
            }
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut enc = Encoder::with_capacity(320);
        self.encode(&mut enc);
        enc.into_bytes()
    }

    pub fn decode(dec: &mut Decoder<'_>) -> Result<Self, String> {
        let flag = dec.read_u8().map_err(|e| e.to_string())?;
        let (coinbase_height, inputs) = match flag {
            1 => {
                let h = dec.read_varint().map_err(|e| e.to_string())?;
                (Some(h), Vec::new())
            }
            0 => {
                let in_len = dec
                    .read_varint_usize(MAX_TX_IO)
                    .map_err(|e| e.to_string())?;
                let mut inputs = Vec::with_capacity(in_len.min(dec.remaining() / 3));
                for _ in 0..in_len {
                    inputs.push(OutPoint::decode(dec)?);
                }
                (None, inputs)
            }
            _ => return Err(format!("invalid tx type flag {flag}")),
        };

        let out_len = dec
            .read_varint_usize(MAX_TX_IO)
            .map_err(|e| e.to_string())?;
        let mut outputs = Vec::with_capacity(out_len.min(dec.remaining() / 34));
        for _ in 0..out_len {
            outputs.push(Output::decode(dec)?);
        }

        let auth = if coinbase_height.is_some() {
            Vec::new()
        } else {
            let auth_len = dec
                .read_varint_usize(MAX_TX_IO)
                .map_err(|e| e.to_string())?;
            let mut auth = Vec::with_capacity(auth_len.min(dec.remaining() / MIN_TX_AUTH_BYTES));
            for _ in 0..auth_len {
                auth.push(TxAuth::decode(dec)?);
            }
            auth
        };

        Ok(Self {
            coinbase_height,
            inputs,
            outputs,
            auth,
        })
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut dec = Decoder::new(bytes);
        let tx = Self::decode(&mut dec)?;
        dec.ensure_eof().map_err(|e| e.to_string())?;
        Ok(tx)
    }

    pub fn txid(&self) -> Hash32 {
        let mut enc = Encoder::with_capacity(128);
        self.encode_body(&mut enc);
        blake3_domain(b"scruple-txid-v1", enc.as_slice())
    }

    pub fn wtxid(&self) -> Hash32 {
        blake3_domain(b"scruple-wtxid-v1", &self.to_bytes())
    }

    pub fn sighash(&self, spent_utxos: &[Utxo]) -> Result<Hash32, String> {
        if self.inputs.len() != spent_utxos.len() {
            return Err(format!(
                "input count {} != spent_utxos count {}",
                self.inputs.len(),
                spent_utxos.len()
            ));
        }
        let mut enc = Encoder::with_capacity(64 + spent_utxos.len() * 48);
        enc.write_bytes(&self.txid());
        for u in spent_utxos {
            enc.write_bytes(&u.txid);
            u.output.encode(&mut enc);
        }
        Ok(blake3_domain(b"scruple-sighash-v1", enc.as_slice()))
    }

    #[cfg(test)]
    pub fn verify_consensus_signatures(&self, spent_utxos: &[Utxo]) -> Result<(), String> {
        let raw_len = self.to_bytes().len();
        if raw_len > MAX_TX_SIZE {
            return Err(format!(
                "tx size {raw_len} exceeds MAX_TX_SIZE ({MAX_TX_SIZE})"
            ));
        }
        if self.outputs.is_empty() || self.outputs.len() > MAX_TX_IO {
            return Err(format!(
                "invalid output count {} (expected 1..={MAX_TX_IO})",
                self.outputs.len()
            ));
        }

        let mut total_out: u64 = 0;
        for (i, out) in self.outputs.iter().enumerate() {
            if !is_supported_addr_version(out.addr_version) {
                return Err(format!(
                    "unsupported output addr_version {}",
                    out.addr_version
                ));
            }
            if out.amount == 0 {
                return Err("output amount must be > 0".into());
            }
            if i > 0 && self.outputs[i - 1] > *out {
                return Err("outputs must be canonically sorted non-decreasing".into());
            }
            total_out = total_out
                .checked_add(out.amount)
                .ok_or_else(|| "output sum overflow".to_string())?;
        }

        if self.is_coinbase() {
            if !self.inputs.is_empty() || !self.auth.is_empty() || !spent_utxos.is_empty() {
                return Err(
                    "coinbase transaction must not carry inputs, auth, or spent UTXOs".into(),
                );
            }
            return Ok(());
        }

        if self.inputs.is_empty() || self.inputs.len() > MAX_TX_IO {
            return Err(format!(
                "invalid input count {} (expected 1..={MAX_TX_IO})",
                self.inputs.len()
            ));
        }
        for w in self.inputs.windows(2) {
            if w[0] >= w[1] {
                return Err("inputs must be strictly sorted ascending without duplicates".into());
            }
        }
        if self.inputs.len() != spent_utxos.len() {
            return Err(format!(
                "input count {} != spent_utxos count {}",
                self.inputs.len(),
                spent_utxos.len()
            ));
        }

        let mut required_addrs: BTreeSet<(u8, Hash32)> = BTreeSet::new();
        let mut total_in: u64 = 0;
        for u in spent_utxos {
            if !is_supported_addr_version(u.output.addr_version) {
                return Err(format!(
                    "unsupported spent UTXO addr_version {}",
                    u.output.addr_version
                ));
            }
            total_in = total_in
                .checked_add(u.output.amount)
                .ok_or_else(|| "input sum overflow".to_string())?;
            required_addrs.insert((u.output.addr_version, u.output.addr_hash));
        }

        if total_in < total_out {
            return Err(format!(
                "insufficient input value ({total_in} < {total_out})"
            ));
        }
        if self.auth.is_empty() {
            return Err("non-coinbase transaction must contain at least one auth entry".into());
        }

        let mut auth_addrs: Vec<(u8, Hash32)> = Vec::with_capacity(self.auth.len());
        for a in &self.auth {
            a.validate_structure()?;
            auth_addrs.push((a.addr_version(), a.addr_hash()?));
        }
        for w in auth_addrs.windows(2) {
            if w[0] >= w[1] {
                return Err(
                    "auth entries must be strictly sorted ascending by (addr_version, addr_hash)"
                        .into(),
                );
            }
        }
        let expected_addrs: Vec<(u8, Hash32)> = required_addrs.into_iter().collect();
        if auth_addrs != expected_addrs {
            return Err("auth entries do not match spent UTXO addresses 1-to-1".into());
        }

        let sighash = self.sighash(spent_utxos)?;
        for a in &self.auth {
            a.verify(&sighash)?;
        }
        Ok(())
    }
}

/// Ownership-Proven FSS-RBF shrink authorization digest:
/// `BLAKE3("scruple-rbf-shrink-v1" || old_txid || new_txid)`.
pub fn rbf_shrink_sighash(old_txid: &Hash32, new_txid: &Hash32) -> Hash32 {
    let mut data = [0u8; 64];
    data[..32].copy_from_slice(old_txid);
    data[32..].copy_from_slice(new_txid);
    blake3_domain(b"scruple-rbf-shrink-v1", &data)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RbfShrinkProof {
    pub old_txid: Hash32,
    pub auth: TxAuth,
}

impl RbfShrinkProof {
    pub fn encode(&self, enc: &mut Encoder) {
        enc.write_bytes(&self.old_txid);
        self.auth.encode(enc);
    }

    pub fn decode(dec: &mut Decoder<'_>) -> Result<Self, String> {
        let old_txid = dec.read_array::<32>().map_err(|e| e.to_string())?;
        let auth = TxAuth::decode(dec)?;
        Ok(Self { old_txid, auth })
    }
}

/// Maximum serialized wire size of an Ownership-Proven FSS-RBF `TxBump` envelope (116,384 B).
pub const MAX_TX_BUMP_LEN: usize = 116_384;

/// Compute the minimum valid Ownership-Proven FSS-RBF fee for a replacement transaction of
/// `new_size` bytes replacing `old_fee` / `old_size` at `new_fee_rate` and `min_relay_fee_per_byte`.
///
/// Enforces ALL THREE Scruple mempool RBF rules using exact `u128` cross-multiplication:
/// 1. Target rate: `new_fee >= new_size * max(new_fee_rate, min_relay)`
/// 2. Absolute fee bump: `new_fee >= old_fee + new_size * min_relay`
/// 3. Strict fee-rate bump: `new_fee * old_size >= old_fee * new_size + min_relay * new_size * old_size`
pub fn rbf_required_fee(
    old_fee: u64,
    old_size: usize,
    new_size: usize,
    new_fee_rate: u64,
    min_relay_fee_per_byte: u64,
) -> Result<u64, String> {
    let min_relay = min_relay_fee_per_byte.max(1);
    let rate = new_fee_rate.max(min_relay);
    let old_sz = old_size.max(1) as u128;
    let new_sz = new_size.max(1) as u128;

    let by_rate = (new_size as u64)
        .checked_mul(rate)
        .ok_or_else(|| "RBF target fee overflow".to_string())?;
    let by_abs = old_fee.saturating_add((new_size as u64).saturating_mul(min_relay));
    let min_by_old_rate_num = (old_fee as u128)
        .saturating_mul(new_sz)
        .saturating_add((min_relay as u128).saturating_mul(new_sz).saturating_mul(old_sz));
    let by_old_rate_u128 = min_by_old_rate_num.div_ceil(old_sz);
    let by_old_rate = u64::try_from(by_old_rate_u128)
        .map_err(|_| "RBF fee-rate calculation overflow".to_string())?;
    Ok(by_rate.max(by_abs).max(by_old_rate))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxBump {
    pub tx: Transaction,
    pub shrink_proofs: Vec<RbfShrinkProof>,
}

impl TxBump {
    pub fn encode(&self, enc: &mut Encoder) {
        self.tx.encode(enc);
        enc.write_varint(self.shrink_proofs.len() as u64);
        for p in &self.shrink_proofs {
            p.encode(enc);
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut enc = Encoder::with_capacity(512);
        self.encode(&mut enc);
        enc.into_bytes()
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut dec = Decoder::new(bytes);
        let tx = Transaction::decode(&mut dec)?;
        let count = dec
            .read_varint_usize(MAX_RBF_SHRINK_PROOFS)
            .map_err(|e| e.to_string())?;
        let mut shrink_proofs =
            Vec::with_capacity(count.min(dec.remaining() / (32 + MIN_TX_AUTH_BYTES)));
        for _ in 0..count {
            shrink_proofs.push(RbfShrinkProof::decode(&mut dec)?);
        }
        dec.ensure_eof().map_err(|e| e.to_string())?;
        Ok(Self { tx, shrink_proofs })
    }
}

pub struct SingleSigInputSpec {
    pub outpoint: OutPoint,
    pub utxo: Utxo,
    pub pubkey: [u8; PK_LEN],
    pub secret_key: Zeroizing<Vec<u8>>,
}

/// Build, canonically sort, and sign a single-sig v1 Scruple transaction.
pub fn build_and_sign_single_sig_tx(
    mut inputs_spec: Vec<SingleSigInputSpec>,
    mut outputs: Vec<Output>,
) -> Result<(Transaction, u64), String> {
    if inputs_spec.is_empty() {
        return Err("transaction must have at least one input".into());
    }
    if outputs.is_empty() {
        return Err("transaction must have at least one output".into());
    }
    if inputs_spec.len() > MAX_TX_IO || outputs.len() > MAX_TX_IO {
        return Err("input or output count exceeds MAX_TX_IO".into());
    }

    inputs_spec.sort_by_key(|i| i.outpoint);
    for w in inputs_spec.windows(2) {
        if w[0].outpoint == w[1].outpoint {
            return Err("duplicate input outpoint".into());
        }
    }

    let mut total_out: u64 = 0;
    for o in &outputs {
        if !is_supported_addr_version(o.addr_version) {
            return Err(format!(
                "unsupported output addr_version {}",
                o.addr_version
            ));
        }
        if o.amount == 0 {
            return Err("output amount must be > 0".into());
        }
        total_out = total_out
            .checked_add(o.amount)
            .ok_or_else(|| "total output amount overflow".to_string())?;
    }
    outputs.sort();

    let mut total_in: u64 = 0;
    type UniqueSignerMap = BTreeMap<(u8, Hash32), ([u8; PK_LEN], Zeroizing<Vec<u8>>)>;
    let mut unique_signers: UniqueSignerMap = BTreeMap::new();
    for spec in &inputs_spec {
        if spec.utxo.output.addr_version != ADDR_VERSION_SQISIGN_L1 {
            return Err(format!(
                "single-sig builder cannot spend addr_version {}",
                spec.utxo.output.addr_version
            ));
        }
        let derived_hash = address_hash_from_pubkey(&spec.pubkey);
        if derived_hash != spec.utxo.output.addr_hash {
            return Err("input pubkey does not match spent UTXO addr_hash".into());
        }
        total_in = total_in
            .checked_add(spec.utxo.output.amount)
            .ok_or_else(|| "total input amount overflow".to_string())?;
        unique_signers
            .entry((ADDR_VERSION_SQISIGN_L1, derived_hash))
            .or_insert_with(|| (spec.pubkey, spec.secret_key.clone()));
    }

    let fee = total_in
        .checked_sub(total_out)
        .ok_or_else(|| format!("insufficient input value ({total_in} < {total_out})"))?;

    let inputs: Vec<OutPoint> = inputs_spec.iter().map(|s| s.outpoint).collect();
    let spent_utxos: Vec<Utxo> = inputs_spec.iter().map(|s| s.utxo.clone()).collect();

    let mut tx = Transaction {
        coinbase_height: None,
        inputs,
        outputs,
        auth: Vec::with_capacity(unique_signers.len()),
    };

    let sighash = tx.sighash(&spent_utxos)?;
    for ((_, _), (pubkey, sk)) in unique_signers {
        let sig = sign_message_checked(&pubkey, &sk, &sighash)?;
        tx.auth.push(TxAuth::SingleSig { pubkey, sig });
    }

    let raw = tx.to_bytes();
    if raw.len() > MAX_TX_SIZE {
        return Err(format!(
            "signed transaction size {} exceeds MAX_TX_SIZE ({MAX_TX_SIZE})",
            raw.len()
        ));
    }

    Ok((tx, fee))
}

/// Build and sign an Ownership-Proven FSS-RBF replacement (`TxBump`) for an unconfirmed
/// single-sig transaction by reducing (or dropping if below `dust_floor`) the wallet's own
/// change output and attaching an SQIsign `RbfShrinkProof` over `rbf_shrink_sighash(old_txid, new_txid)`.
pub fn build_and_sign_rbf_bump(
    old_tx: &Transaction,
    inputs_spec: Vec<SingleSigInputSpec>,
    change_addr_hash: Hash32,
    change_pubkey: [u8; PK_LEN],
    change_secret_key: &[u8],
    additional_fee_grains: u64,
    dust_floor: u64,
) -> Result<(TxBump, u64), String> {
    if additional_fee_grains == 0 {
        return Err("RBF additional fee must be > 0".into());
    }
    if address_hash_from_pubkey(&change_pubkey) != change_addr_hash {
        return Err("change_pubkey does not match change_addr_hash".into());
    }

    let mut new_outputs = old_tx.outputs.clone();
    let change_pos = new_outputs
        .iter()
        .position(|o| {
            o.addr_version == ADDR_VERSION_SQISIGN_L1 && o.addr_hash == change_addr_hash
        })
        .ok_or_else(|| "original transaction has no matching change output to shrink".to_string())?;

    let current_change = new_outputs[change_pos].amount;
    if current_change < additional_fee_grains {
        return Err(format!(
            "change output ({current_change} grains) is smaller than additional fee ({additional_fee_grains} grains)"
        ));
    }
    let remaining_change = current_change - additional_fee_grains;
    if remaining_change < dust_floor {
        if new_outputs.len() == 1 {
            return Err("cannot drop the only output in transaction during RBF bump".into());
        }
        new_outputs.remove(change_pos);
    } else {
        new_outputs[change_pos].amount = remaining_change;
    }

    let (new_tx, new_fee) = build_and_sign_single_sig_tx(inputs_spec, new_outputs)?;
    let old_txid = old_tx.txid();
    let new_txid = new_tx.txid();
    let shrink_digest = rbf_shrink_sighash(&old_txid, &new_txid);
    let shrink_sig = sign_message_checked(&change_pubkey, change_secret_key, &shrink_digest)
        .map_err(|e| format!("SQIsign shrink proof sign failed: {e}"))?;

    let bump = TxBump {
        tx: new_tx,
        shrink_proofs: vec![RbfShrinkProof {
            old_txid,
            auth: TxAuth::SingleSig {
                pubkey: change_pubkey,
                sig: shrink_sig,
            },
        }],
    };
    let bump_len = bump.to_bytes().len();
    if bump_len > MAX_TX_BUMP_LEN {
        return Err(format!(
            "RBF TxBump size {bump_len} exceeds MAX_TX_BUMP_LEN ({MAX_TX_BUMP_LEN})"
        ));
    }
    Ok((bump, new_fee))
}

/// Build and sign a **Strategy 2 (Pure FSS-RBF Top-Up)** replacement (`TxBump`) with **zero**
/// shrink proofs (`P1-3`): preserves EVERY output of `old_tx` verbatim, adds extra confirmed
/// input(s) (+ optional new change output), and enforces exact `u128` fee-rate bump,
/// `MAX_TX_SIZE`, and `MAX_TX_BUMP_LEN`.
pub fn build_and_sign_rbf_topup_bump(
    old_tx: &Transaction,
    combined_inputs_spec: Vec<SingleSigInputSpec>,
    new_change_output: Option<Output>,
    old_fee: u64,
    min_relay_fee_per_byte: u64,
) -> Result<(TxBump, u64), String> {
    if old_tx.outputs.is_empty() {
        return Err("original transaction has no outputs".into());
    }
    let old_size = old_tx.to_bytes().len().max(1);
    let mut new_outputs = old_tx.outputs.clone();
    if let Some(chg) = new_change_output {
        new_outputs.push(chg);
    }

    let (new_tx, new_fee) = build_and_sign_single_sig_tx(combined_inputs_spec, new_outputs)?;
    let new_size = new_tx.to_bytes().len();
    let min_req = rbf_required_fee(old_fee, old_size, new_size, min_relay_fee_per_byte, min_relay_fee_per_byte)?;
    if new_fee < min_req {
        return Err(format!(
            "FSS-RBF Strategy 2 fee {new_fee} grains is below required {min_req} grains for {new_size} B (old {old_fee} grains / {old_size} B)"
        ));
    }

    let bump = TxBump {
        tx: new_tx,
        shrink_proofs: Vec::new(),
    };
    let bump_len = bump.to_bytes().len();
    if bump_len > MAX_TX_BUMP_LEN {
        return Err(format!(
            "RBF TxBump size {bump_len} exceeds MAX_TX_BUMP_LEN ({MAX_TX_BUMP_LEN})"
        ));
    }
    Ok((bump, new_fee))
}

#[cfg(test)]
mod tests {
    use super::*;
    use scruple_cash_core::{
        derive_child_seed, generate_keypair_from_seed, mnemonic_to_master_seed, parse_mnemonic_24,
    };

    const TEST_24W: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

    #[test]
    fn single_sig_tx_and_rbf_bump_roundtrip_and_verify() {
        let m = parse_mnemonic_24(TEST_24W).unwrap();
        let seed = mnemonic_to_master_seed(&m, "");
        let (in_pk, in_sk) = generate_keypair_from_seed(derive_child_seed(&seed, 0));
        let (chg_pk, chg_sk) = generate_keypair_from_seed(derive_child_seed(&seed, 1));
        let (dst_pk, _) = generate_keypair_from_seed(derive_child_seed(&seed, 2));

        let in_hash = address_hash_from_pubkey(&in_pk);
        let chg_hash = address_hash_from_pubkey(&chg_pk);
        let dst_hash = address_hash_from_pubkey(&dst_pk);

        let utxo = Utxo {
            txid: [0x11u8; 32],
            output: Output {
                addr_version: ADDR_VERSION_SQISIGN_L1,
                addr_hash: in_hash,
                amount: 100_000,
            },
            is_coinbase: false,
        };
        let outpoint = OutPoint {
            height: 42,
            tx_index: 1,
            out_index: 0,
        };

        let (tx, fee) = build_and_sign_single_sig_tx(
            vec![SingleSigInputSpec {
                outpoint,
                utxo: utxo.clone(),
                pubkey: in_pk,
                secret_key: Zeroizing::new(in_sk.to_vec()),
            }],
            vec![
                Output {
                    addr_version: ADDR_VERSION_SQISIGN_L1,
                    addr_hash: dst_hash,
                    amount: 50_000,
                },
                Output {
                    addr_version: ADDR_VERSION_SQISIGN_L1,
                    addr_hash: chg_hash,
                    amount: 49_000,
                },
            ],
        )
        .unwrap();
        assert_eq!(fee, 1_000);
        let raw = tx.to_bytes();
        let decoded = Transaction::from_bytes(&raw).unwrap();
        assert_eq!(decoded, tx);
        decoded.verify_consensus_signatures(std::slice::from_ref(&utxo)).unwrap();

        let (bump, bumped_fee) = build_and_sign_rbf_bump(
            &tx,
            vec![SingleSigInputSpec {
                outpoint,
                utxo: utxo.clone(),
                pubkey: in_pk,
                secret_key: Zeroizing::new(in_sk.to_vec()),
            }],
            chg_hash,
            chg_pk,
            &chg_sk,
            2_000,
            5_000,
        )
        .unwrap();
        assert_eq!(bumped_fee, 3_000);
        assert_eq!(bump.shrink_proofs.len(), 1);
        let bump_bytes = bump.to_bytes();
        let bump_dec = TxBump::from_bytes(&bump_bytes).unwrap();
        assert_eq!(bump_dec, bump);
        bump_dec.tx.verify_consensus_signatures(&[utxo]).unwrap();
        let shrink_msg = rbf_shrink_sighash(&tx.txid(), &bump_dec.tx.txid());
        bump_dec.shrink_proofs[0].auth.verify(&shrink_msg).unwrap();
    }

    #[test]
    fn tx_auth_decode_rejects_oom_varint_before_alloc() {
        // Claim 15-of-15 multisig with zero trailing pubkey/signature bytes.
        let truncated = [ADDR_VERSION_MULTISIG_SQISIGN_L1, 15, 15];
        let mut dec = Decoder::new(&truncated);
        let err = TxAuth::decode(&mut dec).unwrap_err();
        assert!(err.contains("EOF"), "expected EOF error, got: {err}");
    }

    #[test]
    fn expected_genesis_hashes_are_distinct_and_deterministic() {
        let main = expected_genesis_hash(Network::Mainnet);
        let test = expected_genesis_hash(Network::Testnet);
        let dev = expected_genesis_hash(Network::Devnet);
        assert_ne!(main, [0u8; 32]);
        assert_ne!(main, test);
        assert_ne!(main, dev);
        assert_ne!(test, dev);
        assert_eq!(main, expected_genesis_hash(Network::Mainnet));
    }

    #[test]
    fn verify_block_header_hex_validates_hash_and_target_bits() {
        let prev = [0x11u8; 32];
        let merkle = [0x22u8; 32];
        let ts = 1_796_421_600u64;
        let bits = 0x1e0f_ffffu32;
        let nonce = 42u64;
        let mut header = [0u8; BLOCK_HEADER_BYTES];
        header[0] = BLOCK_VERSION;
        header[1..33].copy_from_slice(&prev);
        header[33..65].copy_from_slice(&merkle);
        header[65..73].copy_from_slice(&ts.to_le_bytes());
        header[73..77].copy_from_slice(&bits.to_le_bytes());
        header[77..85].copy_from_slice(&nonce.to_le_bytes());
        let hash = hex::encode(blake3_domain(b"scruple-header-v1", &header));
        let hex_hdr = hex::encode(header);

        verify_block_header_hex(
            &hex_hdr,
            &hash,
            &hex::encode(prev),
            &hex::encode(merkle),
            ts,
            Some(bits),
            Some(nonce),
        )
        .unwrap();

        // Tampered hash fails closed.
        assert!(verify_block_header_hex(
            &hex_hdr,
            &"00".repeat(32),
            &hex::encode(prev),
            &hex::encode(merkle),
            ts,
            Some(bits),
            Some(nonce),
        )
        .is_err());

        // Invalid compact target_bits (0) fails closed.
        assert!(!validate_compact_target_bits(0));
        assert!(!validate_compact_target_bits(0x1e80_0000)); // negative mantissa bit set
        assert!(validate_compact_target_bits(0x1e0f_ffff));
    }
}
