//! NIP-BC: Read-Only Offline Bitcoin On-Chain Protocol (`kind:8333` On-Chain Zaps,
//! deterministic BIP-341 Nostr-key Taproot `bc1p…` derivation, BIP-352 Silent Payment
//! `sp1…` address decoding, BIP-321 unified `bitcoin:` URI parsing, and offline SPV
//! Merkle proof verification).
//!
//! Pure-Rust, zero-wallet-signing, zero-network module so EVERY build flavor —
//! including Google Play AAB builds that omit `nostrblue-btc` — can derive a user's
//! deterministic NIP-BC Taproot address, validate Bitcoin/Silent Payment addresses
//! and BIP-321 URIs, parse/build `kind:8333` on-chain zap events, and verify SPV
//! Merkle proofs offline.

use std::sync::LazyLock;

use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32m, ByteIterExt, Fe32, Fe32IterExt, Hrp};
use nostr::event::{Event, EventBuilder, Kind, Tag};
use secp256k1::{PublicKey as SecpPublicKey, Scalar, Secp256k1, VerifyOnly, XOnlyPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::form_urlencoded;

use crate::event::tag_value;
use crate::wallet_uri::{parse_btc_decimal_to_sats, strip_ascii_prefix_ci};

/// NIP-BC on-chain Bitcoin zap receipt / announcement event kind.
pub const KIND_ONCHAIN_ZAP: u16 = 8333;

/// Number of satoshis in 1 BTC (`10^8`).
pub const BTC_SATS_PER_BTC: u64 = 100_000_000;

/// Standard Bitcoin dust floor for P2WPKH (`bc1q…`, 22-byte scriptPubKey).
pub const DUST_P2WPKH_SATS: u64 = 294;

/// Standard Bitcoin dust floor for P2TR (`bc1p…`, 34-byte scriptPubKey).
pub const DUST_P2TR_SATS: u64 = 330;

/// Standard Bitcoin dust floor for P2WSH (`bc1q…`, 34-byte scriptPubKey).
pub const DUST_P2WSH_SATS: u64 = 330;

/// Standard Bitcoin dust floor for legacy P2PKH (`1…`, 25-byte scriptPubKey).
pub const DUST_P2PKH_SATS: u64 = 546;

/// Standard Bitcoin dust floor for legacy P2SH (`3…`, 23-byte scriptPubKey).
pub const DUST_P2SH_SATS: u64 = 546;

/// Standard Bitcoin dust floor for BIP-352 Silent Payment outputs (P2TR, 34-byte scriptPubKey).
pub const DUST_SILENT_PAYMENT_SATS: u64 = 330;

const BASE58_ALPHABET: &[u8; 58] =
    b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
/// Explicit upper bound on Base58Check input length before O(N^2) big-int decoding.
const MAX_BASE58_INPUT_LEN: usize = 128;
/// Maximum character length of a mainnet P2PKH (`1...`) or P2SH (`3...`) 25-byte Base58Check address.
const MAX_BASE58_BTC_ADDR_LEN: usize = 35;

static SECP_VERIFY: LazyLock<Secp256k1<VerifyOnly>> =
    LazyLock::new(Secp256k1::verification_only);

fn is_64_lower_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_slice());
    out
}

fn sha256d_bytes(data: &[u8]) -> [u8; 32] {
    sha256_bytes(&sha256_bytes(data))
}

/// Compute BIP-340 / BIP-341 tagged hash: `SHA256(SHA256(tag) || SHA256(tag) || data)`.
pub fn bip340_tagged_hash(tag: &[u8], data: &[u8]) -> [u8; 32] {
    let tag_hash = sha256_bytes(tag);
    let mut hasher = Sha256::new();
    hasher.update(tag_hash);
    hasher.update(tag_hash);
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_slice());
    out
}

// ============================================================================
// BIP-341 Deterministic Nostr-Key Taproot (`bc1p…`)
// ============================================================================

mod serde_fixed_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<const N: usize, S>(bytes: &[u8; N], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&hex::encode(bytes))
    }

    pub fn deserialize<'de, const N: usize, D>(deserializer: D) -> Result<[u8; N], D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let decoded = hex::decode(s.trim()).map_err(serde::de::Error::custom)?;
        decoded.try_into().map_err(|v: Vec<u8>| {
            serde::de::Error::invalid_length(v.len(), &format!("{N} bytes").as_str())
        })
    }
}

/// Deterministic BIP-341 key-path-only Taproot address derived from a Nostr
/// x-only secp256k1 public key (`Q = lift_x(P) + tagged_hash("TapTweak", P)*G`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaprootAddress {
    /// Lowercase 64-hex Nostr internal x-only public key `P`.
    pub internal_pubkey_hex: String,
    /// Tweaked 32-byte x-only Taproot output key `Q`.
    pub output_key: [u8; 32],
    /// Mainnet Bech32m witness-v1 address (`bc1p…`).
    pub address: String,
    /// Exact 34-byte P2TR `scriptPubKey` (`OP_1 PUSH32 <Q>`).
    #[serde(with = "serde_fixed_bytes")]
    pub script_pubkey: [u8; 34],
}

impl TaprootAddress {
    /// Derive a deterministic mainnet BIP-341 Taproot address from a 64-hex Nostr public key.
    pub fn from_nostr_pubkey(pubkey_hex: &str) -> Result<Self, String> {
        let internal_pubkey_hex = pubkey_hex.trim().to_ascii_lowercase();
        let output_key = derive_nostr_taproot_output_key(&internal_pubkey_hex)?;
        let hrp = Hrp::parse_unchecked("bc");
        let address = bech32::segwit::encode_v1(hrp, &output_key)
            .map_err(|e| format!("Failed encoding Taproot bech32m address: {e}"))?;
        let mut script_pubkey = [0u8; 34];
        script_pubkey[0] = 0x51; // OP_1
        script_pubkey[1] = 0x20; // PUSHBYTES_32
        script_pubkey[2..34].copy_from_slice(&output_key);
        Ok(Self {
            internal_pubkey_hex,
            output_key,
            address,
            script_pubkey,
        })
    }
}

/// Derive the 32-byte BIP-341 key-path-only Taproot output key `Q` for a 64-hex Nostr pubkey.
///
/// Performs strict secp256k1 curve membership validation via
/// `secp256k1::XOnlyPublicKey::from_slice` before applying the BIP-341 `"TapTweak"` scalar.
pub fn derive_nostr_taproot_output_key(pubkey_hex: &str) -> Result<[u8; 32], String> {
    let trimmed = pubkey_hex.trim();
    let raw = hex::decode(trimmed).map_err(|e| format!("Invalid Nostr pubkey hex: {e}"))?;
    if raw.len() != 32 {
        return Err(format!(
            "Nostr pubkey must be 32 bytes (got {} bytes)",
            raw.len()
        ));
    }
    let internal = XOnlyPublicKey::from_slice(&raw)
        .map_err(|e| format!("Pubkey is not a valid secp256k1 x-only point: {e}"))?;
    let xonly_bytes = internal.serialize();
    let tweak_bytes = bip340_tagged_hash(b"TapTweak", &xonly_bytes);
    let tweak_scalar = Scalar::from_be_bytes(tweak_bytes)
        .map_err(|_| "TapTweak scalar out of secp256k1 order range".to_string())?;
    let (tweaked, _parity) = internal
        .add_tweak(&SECP_VERIFY, &tweak_scalar)
        .map_err(|e| format!("BIP-341 TapTweak point addition failed: {e}"))?;
    Ok(tweaked.serialize())
}

/// Derive the deterministic mainnet BIP-341 Taproot address (`bc1p…`) for a Nostr pubkey.
pub fn derive_nostr_taproot_address(pubkey_hex: &str) -> Result<String, String> {
    let output_key = derive_nostr_taproot_output_key(pubkey_hex)?;
    let hrp = Hrp::parse_unchecked("bc");
    bech32::segwit::encode_v1(hrp, &output_key)
        .map_err(|e| format!("Failed encoding Taproot bech32m address: {e}"))
}

/// Derive the exact 34-byte P2TR `scriptPubKey` (`[0x51, 0x20, Q[0..32]]`) for a Nostr pubkey.
pub fn derive_nostr_taproot_script_pubkey(pubkey_hex: &str) -> Result<[u8; 34], String> {
    let output_key = derive_nostr_taproot_output_key(pubkey_hex)?;
    let mut spk = [0u8; 34];
    spk[0] = 0x51;
    spk[1] = 0x20;
    spk[2..34].copy_from_slice(&output_key);
    Ok(spk)
}

// ============================================================================
// Address & BIP-352 Silent Payment & BIP-321 URI Parsers
// ============================================================================

/// Bitcoin mainnet on-chain address script classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BtcAddressKind {
    P2wpkh,
    P2tr,
    P2wsh,
    P2pkh,
    P2sh,
    SilentPayment,
}

impl BtcAddressKind {
    /// Script-aware standard Bitcoin Core dust limit in satoshis (`dustRelayFee = 3 sat/vB`).
    pub const fn dust_floor_sats(self) -> u64 {
        match self {
            Self::P2wpkh => DUST_P2WPKH_SATS,
            Self::P2tr => DUST_P2TR_SATS,
            Self::P2wsh => DUST_P2WSH_SATS,
            Self::P2pkh => DUST_P2PKH_SATS,
            Self::P2sh => DUST_P2SH_SATS,
            Self::SilentPayment => DUST_SILENT_PAYMENT_SATS,
        }
    }
}

/// Decoded and curve-validated BIP-352 mainnet Silent Payment address (`sp1…`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SilentPaymentAddress {
    /// Canonical lowercase `sp1…` Bech32m string.
    pub canonical: String,
    /// BIP-352 version field (currently `0`).
    pub version: u8,
    /// 33-byte compressed secp256k1 scan public key `B_scan`.
    #[serde(with = "serde_fixed_bytes")]
    pub scan_pubkey: [u8; 33],
    /// 33-byte compressed secp256k1 spend public key `B_spend`.
    #[serde(with = "serde_fixed_bytes")]
    pub spend_pubkey: [u8; 33],
}

/// Validated Bitcoin mainnet address (standard on-chain or BIP-352 Silent Payment).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ParsedBtcAddress {
    pub canonical: String,
    pub kind: BtcAddressKind,
    /// Static `scriptPubKey` for standard addresses (`None` for Silent Payment addresses,
    /// whose per-transaction P2TR output script depends on sender inputs).
    pub script_pubkey: Option<Vec<u8>>,
    /// Decoded BIP-352 Silent Payment keys when `kind == BtcAddressKind::SilentPayment`.
    pub silent_payment: Option<SilentPaymentAddress>,
}

impl ParsedBtcAddress {
    pub const fn dust_floor_sats(&self) -> u64 {
        self.kind.dust_floor_sats()
    }
}

fn convert_5bit_to_8bit_strict(fes: &[Fe32]) -> Result<Vec<u8>, String> {
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut out = Vec::with_capacity((fes.len() * 5) / 8);
    for fe in fes {
        acc = (acc << 5) | u32::from(fe.to_u8());
        bits += 5;
        while bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    if bits >= 5 {
        return Err("Excess padding bits in Bech32m payload".to_string());
    }
    let pad_mask = (1u32 << bits) - 1;
    if (acc & pad_mask) != 0 {
        return Err("Non-zero padding bits in Bech32m payload".to_string());
    }
    Ok(out)
}

/// Decode and strictly validate a mainnet BIP-352 Silent Payment address (`sp1…`).
///
/// Validates:
/// - Single-case Bech32m checksum with HRP `"sp"`
/// - 5-bit version field == `0`
/// - Exact 66-byte payload (`33`-byte compressed `B_scan` + `33`-byte compressed `B_spend`)
/// - Both `B_scan` and `B_spend` are valid compressed secp256k1 curve points (`0x02`/`0x03`)
pub fn parse_silent_payment_address(addr: &str) -> Result<SilentPaymentAddress, String> {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return Err("Silent Payment address is empty".to_string());
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("Silent Payment address contains whitespace or control characters".to_string());
    }
    let has_lower = trimmed.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = trimmed.bytes().any(|b| b.is_ascii_uppercase());
    if has_lower && has_upper {
        return Err("Silent Payment address must not mix upper and lower case".to_string());
    }

    let checked = CheckedHrpstring::new::<Bech32m>(trimmed)
        .map_err(|e| format!("Invalid Silent Payment Bech32m encoding: {e}"))?;
    if !checked.hrp().as_str().eq_ignore_ascii_case("sp") {
        return Err(format!(
            "Unsupported Silent Payment HRP '{}' (expected mainnet 'sp')",
            checked.hrp().as_str()
        ));
    }

    let fes: Vec<Fe32> = checked.fe32_iter().collect();
    if fes.is_empty() {
        return Err("Silent Payment payload is empty".to_string());
    }
    let version = fes[0].to_u8();
    if version != 0 {
        return Err(format!(
            "Unsupported BIP-352 Silent Payment version {version} (only v0 is supported)"
        ));
    }

    let payload = convert_5bit_to_8bit_strict(&fes[1..])?;
    if payload.len() != 66 {
        return Err(format!(
            "Invalid BIP-352 v0 payload length: expected 66 bytes, got {}",
            payload.len()
        ));
    }

    let mut scan_pubkey = [0u8; 33];
    let mut spend_pubkey = [0u8; 33];
    scan_pubkey.copy_from_slice(&payload[..33]);
    spend_pubkey.copy_from_slice(&payload[33..66]);

    if !matches!(scan_pubkey[0], 0x02 | 0x03) || SecpPublicKey::from_slice(&scan_pubkey).is_err() {
        return Err("Invalid BIP-352 scan public key (not a compressed secp256k1 point)".to_string());
    }
    if !matches!(spend_pubkey[0], 0x02 | 0x03) || SecpPublicKey::from_slice(&spend_pubkey).is_err()
    {
        return Err(
            "Invalid BIP-352 spend public key (not a compressed secp256k1 point)".to_string(),
        );
    }

    Ok(SilentPaymentAddress {
        canonical: trimmed.to_ascii_lowercase(),
        version,
        scan_pubkey,
        spend_pubkey,
    })
}

/// Encode validated compressed `(B_scan, B_spend)` keys into a canonical mainnet BIP-352 `sp1…` address.
pub fn encode_silent_payment_address(
    scan_pubkey: &[u8; 33],
    spend_pubkey: &[u8; 33],
) -> Result<String, String> {
    if !matches!(scan_pubkey[0], 0x02 | 0x03) || SecpPublicKey::from_slice(scan_pubkey).is_err() {
        return Err("Invalid BIP-352 scan public key".to_string());
    }
    if !matches!(spend_pubkey[0], 0x02 | 0x03) || SecpPublicKey::from_slice(spend_pubkey).is_err() {
        return Err("Invalid BIP-352 spend public key".to_string());
    }
    let mut payload = Vec::with_capacity(66);
    payload.extend_from_slice(scan_pubkey);
    payload.extend_from_slice(spend_pubkey);

    let mut fes = Vec::with_capacity(107);
    fes.push(Fe32::Q); // version 0
    fes.extend(payload.into_iter().bytes_to_fes());
    let hrp = Hrp::parse_unchecked("sp");
    let encoded: String = fes.into_iter().with_checksum::<Bech32m>(&hrp).chars().collect();
    Ok(encoded)
}

fn decode_base58_checked(raw: &str) -> Result<Vec<u8>, String> {
    if raw.is_empty() || raw.len() > MAX_BASE58_INPUT_LEN {
        return Err(format!(
            "Base58Check input length {} out of bounds (1..={MAX_BASE58_INPUT_LEN})",
            raw.len()
        ));
    }
    let zeros = raw.bytes().take_while(|&b| b == b'1').count();
    let mut digits: Vec<u8> = Vec::with_capacity(raw.len());
    for ch in raw.bytes() {
        let Some(val) = BASE58_ALPHABET.iter().position(|&b| b == ch) else {
            return Err(format!("Invalid Base58 character '{}'", ch as char));
        };
        let mut carry = val as u32;
        for d in &mut digits {
            carry += u32::from(*d) * 58;
            *d = (carry & 0xff) as u8;
            carry >>= 8;
        }
        while carry > 0 {
            digits.push((carry & 0xff) as u8);
            carry >>= 8;
        }
    }
    digits.reverse();
    let mut decoded = Vec::with_capacity(zeros + digits.len());
    decoded.extend(std::iter::repeat_n(0u8, zeros));
    decoded.extend_from_slice(&digits);
    if decoded.len() < 5 {
        return Err("Base58Check payload too short".to_string());
    }
    let (payload, checksum) = decoded.split_at(decoded.len() - 4);
    let hash = sha256d_bytes(payload);
    if checksum != &hash[..4] {
        return Err("Base58Check checksum mismatch".to_string());
    }
    Ok(payload.to_vec())
}

/// Parse and validate any Bitcoin mainnet address:
/// - Bech32 SegWit v0 (`bc1q…`: 20-byte P2WPKH or 32-byte P2WSH)
/// - Bech32m Taproot v1 (`bc1p…`: 32-byte x-only P2TR)
/// - Base58Check legacy P2PKH (`1…`) and P2SH (`3…`)
/// - BIP-352 Silent Payment (`sp1…`)
pub fn parse_btc_address(addr: &str) -> Result<ParsedBtcAddress, String> {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return Err("Bitcoin address is empty".to_string());
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || matches!(b, b'?' | b'#'))
    {
        return Err("Bitcoin address contains invalid characters".to_string());
    }

    if strip_ascii_prefix_ci(trimmed, "sp1").is_some() {
        let sp = parse_silent_payment_address(trimmed)?;
        return Ok(ParsedBtcAddress {
            canonical: sp.canonical.clone(),
            kind: BtcAddressKind::SilentPayment,
            script_pubkey: None,
            silent_payment: Some(sp),
        });
    }

    if strip_ascii_prefix_ci(trimmed, "bc1").is_some() {
        let has_lower = trimmed.bytes().any(|b| b.is_ascii_lowercase());
        let has_upper = trimmed.bytes().any(|b| b.is_ascii_uppercase());
        if has_lower && has_upper {
            return Err("Bech32/Bech32m Bitcoin address must not mix case".to_string());
        }
        let (hrp, version, program) = bech32::segwit::decode(trimmed)
            .map_err(|e| format!("Invalid Bech32/Bech32m SegWit address: {e}"))?;
        if !hrp.as_str().eq_ignore_ascii_case("bc") {
            return Err(format!(
                "Expected mainnet HRP 'bc', got '{}'",
                hrp.as_str()
            ));
        }
        let (kind, script_pubkey) = match (version.to_u8(), program.len()) {
            (0, 20) => {
                let mut spk = Vec::with_capacity(22);
                spk.push(0x00);
                spk.push(0x14);
                spk.extend_from_slice(&program);
                (BtcAddressKind::P2wpkh, spk)
            }
            (0, 32) => {
                let mut spk = Vec::with_capacity(34);
                spk.push(0x00);
                spk.push(0x20);
                spk.extend_from_slice(&program);
                (BtcAddressKind::P2wsh, spk)
            }
            (1, 32) => {
                XOnlyPublicKey::from_slice(&program)
                    .map_err(|e| format!("Invalid Taproot output key: {e}"))?;
                let mut spk = Vec::with_capacity(34);
                spk.push(0x51);
                spk.push(0x20);
                spk.extend_from_slice(&program);
                (BtcAddressKind::P2tr, spk)
            }
            (v, len) => {
                return Err(format!(
                    "Unsupported SegWit witness version {v} with program length {len}"
                ));
            }
        };
        return Ok(ParsedBtcAddress {
            canonical: trimmed.to_ascii_lowercase(),
            kind,
            script_pubkey: Some(script_pubkey),
            silent_payment: None,
        });
    }

    if trimmed.starts_with('1') || trimmed.starts_with('3') {
        if trimmed.len() > MAX_BASE58_BTC_ADDR_LEN {
            return Err(format!(
                "Legacy Bitcoin address exceeds maximum length ({} > {MAX_BASE58_BTC_ADDR_LEN})",
                trimmed.len()
            ));
        }
        let payload = decode_base58_checked(trimmed)?;
        if payload.len() != 21 {
            return Err(format!(
                "Invalid Base58Check address payload length {}",
                payload.len()
            ));
        }
        let (kind, script_pubkey) = match payload[0] {
            0x00 => {
                let mut spk = Vec::with_capacity(25);
                spk.push(0x76); // OP_DUP
                spk.push(0xa9); // OP_HASH160
                spk.push(0x14); // PUSHBYTES_20
                spk.extend_from_slice(&payload[1..21]);
                spk.push(0x88); // OP_EQUALVERIFY
                spk.push(0xac); // OP_CHECKSIG
                (BtcAddressKind::P2pkh, spk)
            }
            0x05 => {
                let mut spk = Vec::with_capacity(23);
                spk.push(0xa9); // OP_HASH160
                spk.push(0x14); // PUSHBYTES_20
                spk.extend_from_slice(&payload[1..21]);
                spk.push(0x87); // OP_EQUAL
                (BtcAddressKind::P2sh, spk)
            }
            v => {
                return Err(format!(
                    "Unsupported Base58Check version byte 0x{v:02x} (mainnet 0x00/0x05 required)"
                ));
            }
        };
        return Ok(ParsedBtcAddress {
            canonical: trimmed.to_string(),
            kind,
            script_pubkey: Some(script_pubkey),
            silent_payment: None,
        });
    }

    Err("Unrecognized mainnet Bitcoin address format".to_string())
}

/// Parsed BIP-321 unified Bitcoin payment URI (`bitcoin:[addr][?amount=&label=&message=&lno=&lightning=&sp=]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bip321Uri {
    pub raw: String,
    pub onchain_address: Option<ParsedBtcAddress>,
    pub amount_sats: Option<u64>,
    pub amount_msats: Option<u64>,
    pub label: Option<String>,
    pub message: Option<String>,
    pub lno: Option<String>,
    pub lightning: Option<String>,
    pub sp: Option<SilentPaymentAddress>,
}

fn percent_decode_rfc3986(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex_str, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse and validate a BIP-21 / BIP-321 `bitcoin:` URI including `sp=` (BIP-352 Silent Payments),
/// `lno=` / `b12=` (BOLT12 offers), and `lightning=` (BOLT11).
pub fn parse_bip321_bitcoin_uri(uri: &str) -> Result<Bip321Uri, String> {
    let trimmed = uri.trim();
    let rest = strip_ascii_prefix_ci(trimmed, "bitcoin:")
        .ok_or_else(|| "URI must start with 'bitcoin:' scheme".to_string())?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (addr_part, query_part) = match rest.split_once('?') {
        Some((a, q)) => (a.trim(), Some(q)),
        None => (rest.trim(), None),
    };

    let onchain_address = if addr_part.is_empty() {
        None
    } else {
        Some(parse_btc_address(addr_part)?)
    };

    let mut amount_sats: Option<u64> = None;
    let mut amount_msats: Option<u64> = None;
    let mut saw_amount = false;
    let mut label: Option<String> = None;
    let mut message: Option<String> = None;
    let mut lno: Option<String> = None;
    let mut lightning: Option<String> = None;
    let mut sp: Option<SilentPaymentAddress> = None;

    if let Some(q) = query_part {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (raw_k, raw_v) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            let k_decoded = percent_decode_rfc3986(raw_k);
            let k_lower = k_decoded.trim().to_ascii_lowercase();
            if k_lower.starts_with("req-") {
                return Err(format!(
                    "Unsupported mandatory BIP-321 parameter '{k_decoded}'"
                ));
            }
            match k_lower.as_str() {
                "amount" => {
                    if saw_amount {
                        return Err("Duplicate 'amount' parameter in bitcoin: URI".to_string());
                    }
                    saw_amount = true;
                    let val_str = percent_decode_rfc3986(raw_v);
                    let sats = parse_btc_decimal_to_sats(val_str.trim())
                        .ok_or_else(|| format!("Invalid BTC amount '{}'", val_str.trim()))?;
                    let msats = sats
                        .checked_mul(1_000)
                        .ok_or_else(|| "BTC amount overflow converting to msats".to_string())?;
                    amount_sats = Some(sats);
                    amount_msats = Some(msats);
                }
                "label" => {
                    let val: String = form_urlencoded::parse(format!("v={raw_v}").as_bytes())
                        .next()
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_else(|| percent_decode_rfc3986(raw_v));
                    let val = val.trim();
                    if !val.is_empty() && label.is_none() {
                        label = Some(val.to_string());
                    }
                }
                "message" => {
                    let val: String = form_urlencoded::parse(format!("v={raw_v}").as_bytes())
                        .next()
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_else(|| percent_decode_rfc3986(raw_v));
                    let val = val.trim();
                    if !val.is_empty() && message.is_none() {
                        message = Some(val.to_string());
                    }
                }
                "lno" | "b12" => {
                    let val_str = percent_decode_rfc3986(raw_v);
                    let val = val_str.trim();
                    if !val.is_empty() {
                        lno = Some(val.to_string());
                    }
                }
                "lightning" => {
                    let val_str = percent_decode_rfc3986(raw_v);
                    let val = val_str.trim();
                    let val = strip_ascii_prefix_ci(val, "lightning:")
                        .map(|r| r.strip_prefix("//").unwrap_or(r).trim())
                        .unwrap_or(val);
                    if !val.is_empty() {
                        if strip_ascii_prefix_ci(val, "lno1").is_some() {
                            lno = Some(val.to_string());
                        } else {
                            lightning = Some(val.to_string());
                        }
                    }
                }
                "sp" => {
                    let val_str = percent_decode_rfc3986(raw_v);
                    let parsed_sp = parse_silent_payment_address(val_str.trim())?;
                    sp = Some(parsed_sp);
                }
                _ => {}
            }
        }
    }

    if onchain_address.is_none() && lno.is_none() && lightning.is_none() && sp.is_none() {
        return Err(
            "bitcoin: URI contains no payment instruction (address, sp, lno, or lightning)"
                .to_string(),
        );
    }

    Ok(Bip321Uri {
        raw: trimmed.to_string(),
        onchain_address,
        amount_sats,
        amount_msats,
        label,
        message,
        lno,
        lightning,
        sp,
    })
}

// ============================================================================
// NIP-BC `kind:8333` On-Chain Zap Codec
// ============================================================================

/// Parsed and Nostr-signature-verified NIP-BC `kind:8333` on-chain Bitcoin zap event.
///
/// NOTE: On-chain settlement MUST still be verified against Esplora (or offline SPV proof)
/// before crediting `amount_sats` in financial summaries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnchainZapReceipt {
    pub event_id: String,
    pub sender_pubkey: String,
    pub recipient_pubkey: String,
    /// 64-character lowercase hex Bitcoin transaction ID extracted from `["i", "bitcoin:tx:<txid>"]`.
    pub txid: String,
    /// Claimed payment amount in **SATOSHIS** (NOT millisatoshis!).
    pub amount_sats: Option<u64>,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub block_height: Option<u64>,
    pub spv_block_hash: Option<String>,
    pub spv_proof_hex: Option<String>,
    pub comment: String,
    pub created_at: u64,
}

/// Reject self-zaps where sender and recipient pubkeys match.
pub fn validate_not_self_zap(sender_pubkey: &str, recipient_pubkey: &str) -> Result<(), String> {
    if sender_pubkey
        .trim()
        .eq_ignore_ascii_case(recipient_pubkey.trim())
    {
        return Err("Self-zap rejected: sender and recipient pubkeys must differ".to_string());
    }
    Ok(())
}

/// Parse and structurally + cryptographically verify a NIP-BC `kind:8333` on-chain zap event.
///
/// Enforces:
/// - `event.kind == Kind::Custom(8333)`
/// - Valid BIP-340 Nostr signature (`event.verify()`)
/// - Strict 64-hex `txid` inside `["i", "bitcoin:tx:<txid>"]`
/// - Valid 64-hex `p` tag (`recipient_pubkey`)
/// - Self-zap rejection (`sender_pubkey != recipient_pubkey`)
/// - `amount` parsed strictly as **SATOSHIS** (integer `u64 > 0`)
pub fn parse_onchain_zap_event(event: &Event) -> Result<OnchainZapReceipt, String> {
    if event.kind != Kind::Custom(KIND_ONCHAIN_ZAP) {
        return Err(format!(
            "Expected NIP-BC kind:{KIND_ONCHAIN_ZAP}, got kind:{}",
            event.kind.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid Nostr signature on kind:8333 event: {e}"))?;

    let sender_pubkey = event.pubkey.to_hex();

    let recipient_pubkey = tag_value(event, "p")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_64_lower_hex(s))
        .ok_or_else(|| "kind:8333 missing valid 64-hex 'p' tag".to_string())?;
    // Verify curve membership of recipient pubkey as well.
    let _ = derive_nostr_taproot_output_key(&recipient_pubkey)?;

    validate_not_self_zap(&sender_pubkey, &recipient_pubkey)?;

    let mut txid_opt: Option<String> = None;
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.len() >= 2 && s[0] == "i" {
            let val = s[1].trim();
            if let Some(rest) = val.strip_prefix("bitcoin:tx:") {
                let norm = rest.to_ascii_lowercase();
                if is_64_lower_hex(&norm) {
                    txid_opt = Some(norm);
                    break;
                } else {
                    return Err(format!(
                        "Malformed bitcoin:tx txid in 'i' tag: '{rest}'"
                    ));
                }
            }
        }
    }
    let txid = txid_opt.ok_or_else(|| {
        "kind:8333 missing valid [\"i\", \"bitcoin:tx:<64-hex-txid>\"] tag".to_string()
    })?;

    let amount_sats = match tag_value(event, "amount") {
        Some(raw) => {
            let parsed = raw
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("Invalid satoshi 'amount' tag '{raw}'"))?;
            if parsed == 0 {
                return Err("kind:8333 'amount' tag must be > 0 sats".to_string());
            }
            Some(parsed)
        }
        None => None,
    };

    let target_event_id = tag_value(event, "e")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_64_lower_hex(s));
    let target_coordinate = tag_value(event, "a")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let block_height = tag_value(event, "block")
        .or_else(|| tag_value(event, "block_height"))
        .and_then(|s| s.trim().parse::<u64>().ok());

    let mut spv_block_hash = tag_value(event, "block_hash")
        .or_else(|| tag_value(event, "spv_block_hash"))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_64_lower_hex(s));

    let mut spv_proof_hex = tag_value(event, "spv_proof")
        .or_else(|| tag_value(event, "merkle_proof"))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s.len().is_multiple_of(2) && hex::decode(s).is_ok());

    // Also support compact `["proof", "<block_hash>", "<proof_hex>"]` or `["proof", "<proof_hex>"]`.
    if (spv_block_hash.is_none() || spv_proof_hex.is_none())
        && let Some(proof_tag) = event
            .tags
            .iter()
            .find(|t| t.as_slice().first().map(String::as_str) == Some("proof"))
    {
        let s = proof_tag.as_slice();
        if s.len() >= 3 {
            let bh = s[1].trim().to_ascii_lowercase();
            let ph = s[2].trim().to_ascii_lowercase();
            if spv_block_hash.is_none() && is_64_lower_hex(&bh) {
                spv_block_hash = Some(bh);
            }
            if spv_proof_hex.is_none()
                && !ph.is_empty()
                && ph.len().is_multiple_of(2)
                && hex::decode(&ph).is_ok()
            {
                spv_proof_hex = Some(ph);
            }
        } else if s.len() == 2 {
            let ph = s[1].trim().to_ascii_lowercase();
            if spv_proof_hex.is_none()
                && !ph.is_empty()
                && ph.len().is_multiple_of(2)
                && hex::decode(&ph).is_ok()
            {
                spv_proof_hex = Some(ph);
            }
        }
    }

    Ok(OnchainZapReceipt {
        event_id: event.id.to_hex(),
        sender_pubkey,
        recipient_pubkey,
        txid,
        amount_sats,
        target_event_id,
        target_coordinate,
        block_height,
        spv_block_hash,
        spv_proof_hex,
        comment: event.content.clone(),
        created_at: event.created_at.as_secs(),
    })
}

/// Parameters for constructing a NIP-BC `kind:8333` on-chain zap [`EventBuilder`].
#[derive(Clone, Debug)]
pub struct OnchainZapParams<'a> {
    pub txid: &'a str,
    pub recipient_pubkey: &'a str,
    /// Amount in **SATOSHIS** (NOT millisatoshis!).
    pub amount_sats: u64,
    pub target_event_id: Option<&'a str>,
    pub target_relay_hint: Option<&'a str>,
    pub target_coordinate: Option<&'a str>,
    pub block_height: Option<u64>,
    pub spv_block_hash: Option<&'a str>,
    pub spv_proof_hex: Option<&'a str>,
    pub comment: &'a str,
}

/// Build an unsigned NIP-BC `kind:8333` [`EventBuilder`].
///
/// Emits:
/// - `["i", "bitcoin:tx:<txid>"]` and `["k", "bitcoin:tx"]`
/// - `["p", "<recipient_pubkey>"]`
/// - `["amount", "<amount_sats>"]` (in **SATOSHIS**)
/// - **BOTH `["a", "<coord>"]` AND `["e", "<event_id>"]`** when zapping an addressable event
///   (and `["e", "<event_id>"]` only for regular events).
pub fn build_onchain_zap_event_builder(params: &OnchainZapParams<'_>) -> Result<EventBuilder, String> {
    let txid = params.txid.trim().to_ascii_lowercase();
    if !is_64_lower_hex(&txid) {
        return Err("txid must be 64 lowercase hex characters".to_string());
    }
    let recipient = params.recipient_pubkey.trim().to_ascii_lowercase();
    if !is_64_lower_hex(&recipient) {
        return Err("recipient_pubkey must be 64 lowercase hex characters".to_string());
    }
    let _ = derive_nostr_taproot_output_key(&recipient)?;

    if params.amount_sats == 0 {
        return Err("On-chain zap amount_sats must be greater than 0".to_string());
    }

    let mut tags = Vec::with_capacity(10);
    tags.push(Tag::custom("i", vec![format!("bitcoin:tx:{txid}")]));
    tags.push(Tag::custom("k", vec!["bitcoin:tx".to_string()]));
    tags.push(Tag::custom("p", vec![recipient]));
    tags.push(Tag::custom("amount", vec![params.amount_sats.to_string()]));

    let coord_opt = params
        .target_coordinate
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let eid_opt = params
        .target_event_id
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(eid) = eid_opt {
        let eid_lower = eid.to_ascii_lowercase();
        if !is_64_lower_hex(&eid_lower) {
            return Err("target_event_id must be 64 hex characters".to_string());
        }
        let mut e_vals = vec![eid_lower];
        if let Some(hint) = params
            .target_relay_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            e_vals.push(hint.to_string());
        }
        tags.push(Tag::custom("e", e_vals));
    }

    if let Some(coord) = coord_opt {
        let mut a_vals = vec![coord.to_string()];
        if let Some(hint) = params
            .target_relay_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            a_vals.push(hint.to_string());
        }
        tags.push(Tag::custom("a", a_vals));
    }

    if let Some(height) = params.block_height {
        tags.push(Tag::custom("block", vec![height.to_string()]));
    }
    if let Some(bh) = params
        .spv_block_hash
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let bh_lower = bh.to_ascii_lowercase();
        if !is_64_lower_hex(&bh_lower) {
            return Err("spv_block_hash must be 64 hex characters".to_string());
        }
        tags.push(Tag::custom("block_hash", vec![bh_lower]));
    }
    if let Some(proof) = params
        .spv_proof_hex
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let proof_lower = proof.to_ascii_lowercase();
        if !proof_lower.len().is_multiple_of(2) || hex::decode(&proof_lower).is_err() {
            return Err("spv_proof_hex must be valid even-length hex".to_string());
        }
        tags.push(Tag::custom("spv_proof", vec![proof_lower]));
    }

    tags.push(Tag::custom(
        "alt",
        vec!["Bitcoin on-chain zap (NIP-BC)".to_string()],
    ));

    Ok(EventBuilder::new(Kind::Custom(KIND_ONCHAIN_ZAP), params.comment).tags(tags))
}

// ============================================================================
// Offline SPV Merkle Proof Verification
// ============================================================================

/// Verify a Bitcoin SPV Merkle inclusion proof against a block header's `merkle_root`.
///
/// Follows Bitcoin Core / Electrum / Esplora display-order hex conventions:
/// `txid_display_hex`, `merkle_root_hex`, and every entry in `proof_hashes` are
/// 64-character big-endian display-order hex strings (reversed to internal little-endian
/// order before double-SHA256 hashing).
///
/// Because draft NIP-BC (`nips#2332`) has an open discussion on compact proof
/// direction-bit encoding, callers parsing third-party `spv_proof` tags should fall
/// back gracefully to Esplora verification if an external proof fails to decode.
pub fn verify_spv_merkle_proof(
    txid_display_hex: &str,
    merkle_root_hex: &str,
    proof_hashes: &[String],
    tx_index: u64,
) -> Result<bool, String> {
    let txid_norm = txid_display_hex.trim().to_ascii_lowercase();
    let root_norm = merkle_root_hex.trim().to_ascii_lowercase();
    if !is_64_lower_hex(&txid_norm) {
        return Err("Invalid 64-hex txid_display_hex".to_string());
    }
    if !is_64_lower_hex(&root_norm) {
        return Err("Invalid 64-hex merkle_root_hex".to_string());
    }

    let mut current = [0u8; 32];
    let txid_bytes = hex::decode(&txid_norm).map_err(|e| format!("Invalid txid hex: {e}"))?;
    current.copy_from_slice(&txid_bytes);
    current.reverse();

    let mut expected_root = [0u8; 32];
    let root_bytes = hex::decode(&root_norm).map_err(|e| format!("Invalid merkle root hex: {e}"))?;
    expected_root.copy_from_slice(&root_bytes);
    expected_root.reverse();

    let mut idx = tx_index;
    let mut buf = [0u8; 64];
    for sibling_hex in proof_hashes {
        let sib_norm = sibling_hex.trim().to_ascii_lowercase();
        if !is_64_lower_hex(&sib_norm) {
            return Err(format!("Invalid 64-hex Merkle sibling hash '{sibling_hex}'"));
        }
        let mut sibling = [0u8; 32];
        let sib_bytes = hex::decode(&sib_norm).map_err(|e| format!("Invalid sibling hex: {e}"))?;
        sibling.copy_from_slice(&sib_bytes);
        sibling.reverse();

        if (idx & 1) == 1 {
            buf[..32].copy_from_slice(&sibling);
            buf[32..].copy_from_slice(&current);
        } else {
            buf[..32].copy_from_slice(&current);
            buf[32..].copy_from_slice(&sibling);
        }
        current = sha256d_bytes(&buf);
        idx >>= 1;
    }

    if idx != 0 {
        return Ok(false);
    }
    Ok(current == expected_root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;

    #[test]
    fn bip341_official_key_path_taproot_vector_and_curve_validation() {
        // Official BIP-341 test vector #1 (key-path-only, empty merkle root)
        let internal_hex = "d6889cb081036e0faefa3a35157ad71086b123b2b144b649798b494c300a961d";
        let expected_q = "53a1f6e454df1aa2776a2814a721372d6258050de330b3c6d10ee8f4e0dda343";
        let expected_addr = "bc1p2wsldez5mud2yam29q22wgfh9439spgduvct83k3pm50fcxa5dps59h4z5";

        let q = derive_nostr_taproot_output_key(internal_hex).unwrap();
        assert_eq!(hex::encode(q), expected_q);

        let addr = derive_nostr_taproot_address(internal_hex).unwrap();
        assert_eq!(addr, expected_addr);

        let spk = derive_nostr_taproot_script_pubkey(internal_hex).unwrap();
        assert_eq!(spk[0], 0x51);
        assert_eq!(spk[1], 0x20);
        assert_eq!(hex::encode(&spk[2..]), expected_q);

        let full = TaprootAddress::from_nostr_pubkey(internal_hex).unwrap();
        assert_eq!(full.address, expected_addr);
        assert_eq!(full.script_pubkey, spk);

        // Must reject x-coordinate >= field prime p (not on secp256k1 curve)
        assert!(derive_nostr_taproot_output_key(&"ff".repeat(32)).is_err());
        // Must reject wrong length
        assert!(derive_nostr_taproot_output_key("abcd").is_err());
    }

    #[test]
    fn kind8333_sats_encoding_dual_a_e_tags_and_self_zap_rejection() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let txid = "aa".repeat(32);
        let eid = "bb".repeat(32);
        let coord = format!("30023:{}:my-article", recipient.public_key().to_hex());

        // Addressable event zap: emits BOTH `a` and `e`, and `amount` in SATOSHIS (not msats).
        let builder = build_onchain_zap_event_builder(&OnchainZapParams {
            txid: &txid,
            recipient_pubkey: &recipient.public_key().to_hex(),
            amount_sats: 21_000,
            target_event_id: Some(&eid),
            target_relay_hint: Some("wss://relay.example"),
            target_coordinate: Some(&coord),
            block_height: Some(890_000),
            spv_block_hash: Some(&"cc".repeat(32)),
            spv_proof_hex: Some("deadbeef"),
            comment: "On-chain sats!",
        })
        .unwrap();
        let ev = builder.finalize(&sender).unwrap();
        assert_eq!(ev.kind, Kind::Custom(KIND_ONCHAIN_ZAP));

        // Verify raw amount tag is exact satoshis ("21000"), NOT millisatoshis ("21000000").
        assert_eq!(tag_value(&ev, "amount").as_deref(), Some("21000"));
        assert_eq!(
            tag_value(&ev, "i").as_deref(),
            Some(format!("bitcoin:tx:{txid}").as_str())
        );

        let parsed = parse_onchain_zap_event(&ev).unwrap();
        assert_eq!(parsed.txid, txid);
        assert_eq!(parsed.amount_sats, Some(21_000));
        assert_eq!(parsed.sender_pubkey, sender.public_key().to_hex());
        assert_eq!(parsed.recipient_pubkey, recipient.public_key().to_hex());
        assert_eq!(parsed.target_event_id.as_deref(), Some(eid.as_str()));
        assert_eq!(parsed.target_coordinate.as_deref(), Some(coord.as_str()));
        assert_eq!(parsed.block_height, Some(890_000));
        assert_eq!(parsed.spv_block_hash.as_deref(), Some("cc".repeat(32).as_str()));
        assert_eq!(parsed.spv_proof_hex.as_deref(), Some("deadbeef"));
        assert_eq!(parsed.comment, "On-chain sats!");

        // Regular event zap: `e` only, no `a` tag.
        let reg_ev = build_onchain_zap_event_builder(&OnchainZapParams {
            txid: &txid,
            recipient_pubkey: &recipient.public_key().to_hex(),
            amount_sats: 1_000,
            target_event_id: Some(&eid),
            target_relay_hint: None,
            target_coordinate: None,
            block_height: None,
            spv_block_hash: None,
            spv_proof_hex: None,
            comment: "",
        })
        .unwrap()
        .finalize(&sender)
        .unwrap();
        let parsed_reg = parse_onchain_zap_event(&reg_ev).unwrap();
        assert_eq!(parsed_reg.target_event_id.as_deref(), Some(eid.as_str()));
        assert_eq!(parsed_reg.target_coordinate, None);

        // Self-zap MUST be rejected on parse!
        let self_ev = build_onchain_zap_event_builder(&OnchainZapParams {
            txid: &txid,
            recipient_pubkey: &sender.public_key().to_hex(),
            amount_sats: 5_000,
            target_event_id: None,
            target_relay_hint: None,
            target_coordinate: None,
            block_height: None,
            spv_block_hash: None,
            spv_proof_hex: None,
            comment: "self",
        })
        .unwrap()
        .finalize(&sender)
        .unwrap();
        let err = parse_onchain_zap_event(&self_ev).expect_err("self-zap must fail");
        assert!(err.contains("Self-zap"));
    }

    #[test]
    fn parses_bip352_silent_payment_address_and_rejects_corrupt_points() {
        let sp_vec = "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv";
        let sp = parse_silent_payment_address(sp_vec).unwrap();
        assert_eq!(sp.version, 0);
        assert_eq!(
            hex::encode(sp.scan_pubkey),
            "0220bcfac5b99e04ad1a06ddfb016ee13582609d60b6291e98d01a9bc9a16c96d4"
        );
        assert_eq!(
            hex::encode(sp.spend_pubkey),
            "025cc9856d6f8375350e123978daac200c260cb5b5ae83106cab90484dcd8fcf36"
        );
        assert_eq!(
            encode_silent_payment_address(&sp.scan_pubkey, &sp.spend_pubkey).unwrap(),
            sp_vec
        );

        let parsed_addr = parse_btc_address(sp_vec).unwrap();
        assert_eq!(parsed_addr.kind, BtcAddressKind::SilentPayment);
        assert_eq!(parsed_addr.dust_floor_sats(), 330);
        assert!(parsed_addr.silent_payment.is_some());

        // Corrupt checksum rejected
        let mut bad = sp_vec.to_string();
        bad.pop();
        bad.push('q');
        assert!(parse_silent_payment_address(&bad).is_err());

        // Mixed case rejected
        assert!(parse_silent_payment_address(&format!("SP1{}", &sp_vec[3..])).is_err());
    }

    #[test]
    fn parses_all_mainnet_btc_address_types_and_bip321_uris() {
        let p2wpkh = parse_btc_address("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4").unwrap();
        assert_eq!(p2wpkh.kind, BtcAddressKind::P2wpkh);
        assert_eq!(p2wpkh.dust_floor_sats(), 294);
        assert_eq!(p2wpkh.script_pubkey.as_ref().unwrap().len(), 22);

        let p2tr = parse_btc_address(
            "bc1p2wsldez5mud2yam29q22wgfh9439spgduvct83k3pm50fcxa5dps59h4z5",
        )
        .unwrap();
        assert_eq!(p2tr.kind, BtcAddressKind::P2tr);
        assert_eq!(p2tr.dust_floor_sats(), 330);
        assert_eq!(p2tr.script_pubkey.as_ref().unwrap().len(), 34);

        let p2pkh = parse_btc_address("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        assert_eq!(p2pkh.kind, BtcAddressKind::P2pkh);
        assert_eq!(p2pkh.dust_floor_sats(), 546);

        let p2sh = parse_btc_address("3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy").unwrap();
        assert_eq!(p2sh.kind, BtcAddressKind::P2sh);
        assert_eq!(p2sh.dust_floor_sats(), 546);

        // BIP-321 with on-chain + amount + label + message + lno + lightning + sp
        let sp_vec = "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv";
        let uri = format!(
            "bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?amount=0.00021&label=Alice&message=Coffee%20Zap&lno=lno1abc+def&lightning=lnbc210u1ptest&sp={sp_vec}#frag"
        );
        let parsed = parse_bip321_bitcoin_uri(&uri).unwrap();
        assert_eq!(
            parsed.onchain_address.as_ref().unwrap().kind,
            BtcAddressKind::P2wpkh
        );
        assert_eq!(parsed.amount_sats, Some(21_000));
        assert_eq!(parsed.amount_msats, Some(21_000_000));
        assert_eq!(parsed.label.as_deref(), Some("Alice"));
        assert_eq!(parsed.message.as_deref(), Some("Coffee Zap"));
        assert_eq!(parsed.lno.as_deref(), Some("lno1abc+def"));
        assert_eq!(parsed.lightning.as_deref(), Some("lnbc210u1ptest"));
        assert!(parsed.sp.is_some());

        // Reject unknown mandatory req-* param
        assert!(parse_bip321_bitcoin_uri(
            "bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?req-future=1"
        )
        .is_err());
    }

    #[test]
    fn verifies_offline_spv_merkle_proof_for_multi_tx_block() {
        // Construct a 4-tx Merkle tree (indices 0..=3) in internal byte order.
        let leaves_internal: [[u8; 32]; 4] = [
            sha256d_bytes(b"tx0"),
            sha256d_bytes(b"tx1"),
            sha256d_bytes(b"tx2"),
            sha256d_bytes(b"tx3"),
        ];
        let hash_pair = |left: &[u8; 32], right: &[u8; 32]| -> [u8; 32] {
            let mut b = [0u8; 64];
            b[..32].copy_from_slice(left);
            b[32..].copy_from_slice(right);
            sha256d_bytes(&b)
        };
        let to_display = |h: &[u8; 32]| -> String {
            let mut rev = *h;
            rev.reverse();
            hex::encode(rev)
        };

        let n01 = hash_pair(&leaves_internal[0], &leaves_internal[1]);
        let n23 = hash_pair(&leaves_internal[2], &leaves_internal[3]);
        let root = hash_pair(&n01, &n23);

        // Verify tx2 (index 2: sibling tx3 on right, then n01 on left)
        let proof_tx2 = vec![to_display(&leaves_internal[3]), to_display(&n01)];
        assert!(verify_spv_merkle_proof(
            &to_display(&leaves_internal[2]),
            &to_display(&root),
            &proof_tx2,
            2
        )
        .unwrap());

        // Wrong index fails
        assert!(!verify_spv_merkle_proof(
            &to_display(&leaves_internal[2]),
            &to_display(&root),
            &proof_tx2,
            3
        )
        .unwrap());

        // Single-tx block (empty proof, index 0)
        assert!(verify_spv_merkle_proof(
            &to_display(&leaves_internal[0]),
            &to_display(&leaves_internal[0]),
            &[],
            0
        )
        .unwrap());
    }

    #[test]
    fn rejects_oversized_base58_input_before_quadratic_decode() {
        let ten_thousand_ones = "1".repeat(10_000);
        let addr_err = parse_btc_address(&ten_thousand_ones)
            .expect_err("10k-char Base58 address must fail immediately");
        assert!(addr_err.contains("maximum length"), "unexpected error: {addr_err}");

        let raw_err = decode_base58_checked(&ten_thousand_ones)
            .expect_err("10k-char Base58Check input must fail immediately");
        assert!(raw_err.contains("out of bounds"), "unexpected error: {raw_err}");

        let oversized_p2sh = format!("3{}", "z".repeat(40));
        assert!(parse_btc_address(&oversized_p2sh).is_err());
    }
}
