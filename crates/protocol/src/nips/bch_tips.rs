//! Bitcoin Cash On-Chain Tips & CashAddr Protocol Primitives (NBIP-05: `kind:9323`,
//! NIP-A3 `"bitcoincash"`, and legacy ecosystem interoperability codecs).
//!
//! Pure-Rust, zero-wallet-dependency module so EVERY build flavor — including Google
//! Play builds that omit `nostrblue-bch` — can validate CashAddr addresses, parse
//! incoming `kind:9323` and legacy `kind:9735` `#bch-tip` events, compute Electrum
//! scripthashes, and format lossless BCH/satoshi amounts without shipping wallet
//! signing cryptography.

use nostr::event::{Event, Kind, Tag};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::event::tag_value;
use crate::nip99_commerce::format_int_commas;

/// Canonical NBIP-05 Bitcoin Cash on-chain tip receipt event kind.
pub const KIND_BCH_TIP: u16 = 9323;

/// Number of satoshis in `1 BCH` (`10^8`).
pub const BCH_SATS_PER_BCH: u64 = 100_000_000;

/// Standard Bitcoin Cash P2PKH (`script_len = 25`) dust floor (`546 sats`).
pub const BCH_DUST_FLOOR_SATS: u64 = 546;

/// Standard Bitcoin Cash P2SH20 (`script_len = 23`) dust floor (`540 sats`).
pub const BCH_P2SH20_DUST_FLOOR_SATS: u64 = 540;

/// Standard Bitcoin Cash P2SH32 (`script_len = 35`, CHIP-2022-05) dust floor (`576 sats`).
pub const BCH_P2SH32_DUST_FLOOR_SATS: u64 = 576;

const fn compact_size_len_const(n: usize) -> usize {
    let n = n as u64;
    if n <= 0xfc {
        1
    } else if n <= 0xffff {
        3
    } else if n <= 0xffff_ffff {
        5
    } else {
        9
    }
}

/// Compute BCHN `GetDustThreshold` minimum non-dust satoshis for an output with a
/// `script_len`-byte `scriptPubKey` at `dustRelayFee = 3000 sat/kB` (`3 sat/byte`):
/// `3 * ((8 + CompactSize(script_len) + script_len) + 148)`.
///
/// - P2PKH (`25` bytes) -> `546 sats`
/// - P2SH20 (`23` bytes) -> `540 sats`
/// - P2SH32 (`35` bytes, CHIP-2022-05) -> `576 sats`
///
/// Provably unspendable `OP_RETURN` outputs are exempt (`0 sats`).
pub const fn bch_dust_floor_for_script_len(script_len: usize) -> u64 {
    let output_bytes = 8usize
        .saturating_add(compact_size_len_const(script_len))
        .saturating_add(script_len);
    3u64.saturating_mul((output_bytes as u64).saturating_add(148))
}

/// Default public Bitcoin Cash mainnet block explorer URL.
pub const DEFAULT_BCH_EXPLORER_URL: &str = "https://bchexplorer.cash";

/// Protocol wire constant: legacy `kind:30078` `d`-tag for published BCH receiving address.
pub const LEGACY_BCH_ADDRESS_D_TAG: &str = "bchnostr/bch-address";

/// Protocol wire constant: legacy NIP-44 encrypted `kind:30078` `d`-tag for single-WIF tip wallet backup.
pub const LEGACY_BCH_WALLET_D_TAG: &str = "bchnostr/tip-wallet";

/// Tombstone sentinel written to `LEGACY_BCH_WALLET_D_TAG` when a legacy wallet backup was deleted.
pub const LEGACY_WALLET_DELETED_SENTINEL: &str = "__DELETED__";

/// NIP-31 `alt` tag value emitted by legacy writers for a deleted `bchnostr/tip-wallet` event.
pub const LEGACY_WALLET_DELETED_ALT: &str = "Wallet deleted";

/// Returns `true` when a `kind:30078` (`d = "bchnostr/tip-wallet"`) event represents an already
/// deleted or tombstoned legacy BCH tip-wallet backup (empty content, plaintext `"__DELETED__"`,
/// an explicit `["status", "tombstoned"]` tag, or an `["alt", "Wallet deleted"]` tag).
///
/// Callers MUST verify `event.pubkey == expected_pk && event.verify().is_ok()` before trusting
/// tombstone tags.
pub fn is_legacy_wallet_event_tombstoned(event: &Event) -> bool {
    let trimmed = event.content.trim();
    if trimmed.is_empty() || trimmed == LEGACY_WALLET_DELETED_SENTINEL {
        return true;
    }
    event.tags.iter().any(|t| {
        let s = t.as_slice();
        s.len() >= 2
            && ((s[0] == "status" && s[1].eq_ignore_ascii_case("tombstoned"))
                || (s[0] == "alt" && s[1].trim().eq_ignore_ascii_case(LEGACY_WALLET_DELETED_ALT)))
    })
}

/// Legacy `#t` tag identifying a Bitcoin Cash tip inside a `kind:9735` receipt lacking `bolt11`.
pub const LEGACY_BCH_TIP_TAG: &str = "bch-tip";

/// 4-byte `OP_RETURN` magic prefix binding an on-chain BCH tip to its Nostr context.
pub const BCH_TIP_OP_RETURN_PREFIX: &[u8; 4] = b"NBT1";

const DOMAIN_BCH_TIP_CONTEXT: &[u8] = b"nostrblue-bch-tip-v1";
const CASHADDR_CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

// ============================================================================
// CashAddr Codec, Normalizer & ScriptPubKey / Electrum Scripthash
// ============================================================================

/// Bitcoin Cash network prefix for CashAddr encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashAddrNetwork {
    Mainnet,
    Testnet,
}

impl CashAddrNetwork {
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Mainnet => "bitcoincash",
            Self::Testnet => "bchtest",
        }
    }
}

/// Decoded CashAddr script payload type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashAddrType {
    /// 20-byte Pay-to-Public-Key-Hash (`q...` or token-aware `z...`).
    P2pkh,
    /// 20-byte Pay-to-Script-Hash (`p...` or token-aware `r...`).
    P2sh20,
    /// 32-byte Pay-to-Script-Hash per CHIP-2022-05 (`p...` or token-aware `r...`).
    P2sh32,
}

/// Decoded and checksum-verified CashAddr address.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DecodedCashAddr {
    pub network: CashAddrNetwork,
    pub addr_type: CashAddrType,
    /// True when the address uses the CashTokens-aware version bit (`z...` or `r...`).
    pub token_aware: bool,
    /// Raw 20-byte (P2PKH / P2SH20) or 32-byte (P2SH32) hash payload.
    pub hash: Vec<u8>,
}

/// Typed CashAddr parsing & validation errors with actionable messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CashAddrError {
    Empty,
    MixedCase,
    UnsupportedPrefix(String),
    WrongNetwork { expected: CashAddrNetwork, actual: CashAddrNetwork },
    LegacyBase58NotSupported,
    Bech32BtcNotSupported,
    InvalidCharacter(char),
    InvalidLength,
    InvalidChecksum,
    InvalidPadding,
    UnsupportedVersionByte(u8),
}

impl std::fmt::Display for CashAddrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "Bitcoin Cash address is empty"),
            Self::MixedCase => write!(f, "CashAddr must not mix uppercase and lowercase letters"),
            Self::UnsupportedPrefix(p) => write!(
                f,
                "Unsupported address prefix '{p}:' (expected 'bitcoincash:')"
            ),
            Self::WrongNetwork { expected, actual } => write!(
                f,
                "Wrong Bitcoin Cash network: got '{}:', expected '{}:'",
                actual.prefix(),
                expected.prefix()
            ),
            Self::LegacyBase58NotSupported => write!(
                f,
                "Legacy Base58 addresses (1.../3...) are not accepted to prevent BTC/BCH confusion; use CashAddr (bitcoincash:q...)"
            ),
            Self::Bech32BtcNotSupported => write!(
                f,
                "Bitcoin SegWit/Bech32 addresses (bc1.../tb1...) are not valid Bitcoin Cash addresses"
            ),
            Self::InvalidCharacter(c) => write!(f, "Invalid CashAddr character '{c}'"),
            Self::InvalidLength => write!(f, "Invalid CashAddr payload length"),
            Self::InvalidChecksum => write!(f, "Invalid CashAddr checksum"),
            Self::InvalidPadding => write!(f, "Invalid CashAddr bit padding"),
            Self::UnsupportedVersionByte(v) => {
                write!(f, "Unsupported CashAddr version byte 0x{v:02x}")
            }
        }
    }
}

impl std::error::Error for CashAddrError {}

impl DecodedCashAddr {
    /// Canonical lowercase CashAddr string WITH prefix (`bitcoincash:q...`).
    pub fn encode(&self) -> String {
        encode_cashaddr_raw(self.network, self.addr_type, self.token_aware, &self.hash)
            .expect("DecodedCashAddr always has a valid hash length")
    }

    /// Canonical lowercase CashAddr payload WITHOUT prefix (`q...`), matching `kind:0.bch_address`.
    pub fn payload_only(&self) -> String {
        let full = self.encode();
        full.split_once(':')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or(full)
    }

    /// Exact Bitcoin Cash `scriptPubKey` bytes for this address.
    pub fn script_pubkey(&self) -> Vec<u8> {
        match self.addr_type {
            CashAddrType::P2pkh => {
                let mut script = Vec::with_capacity(25);
                script.push(0x76); // OP_DUP
                script.push(0xa9); // OP_HASH160
                script.push(0x14); // OP_PUSHBYTES_20
                script.extend_from_slice(&self.hash);
                script.push(0x88); // OP_EQUALVERIFY
                script.push(0xac); // OP_CHECKSIG
                script
            }
            CashAddrType::P2sh20 => {
                let mut script = Vec::with_capacity(23);
                script.push(0xa9); // OP_HASH160
                script.push(0x14); // OP_PUSHBYTES_20
                script.extend_from_slice(&self.hash);
                script.push(0x87); // OP_EQUAL
                script
            }
            CashAddrType::P2sh32 => {
                let mut script = Vec::with_capacity(35);
                script.push(0xaa); // OP_HASH256
                script.push(0x20); // OP_PUSHBYTES_32
                script.extend_from_slice(&self.hash);
                script.push(0x87); // OP_EQUAL
                script
            }
        }
    }

    /// Electrum Cash `scripthash`: `hex(reverse(SHA256(scriptPubKey)))`.
    pub fn electrum_scripthash(&self) -> String {
        electrum_scripthash_from_script(&self.script_pubkey())
    }

    /// Minimum non-dust output satoshis for this CashAddr script type:
    /// `546` (P2PKH), `540` (P2SH20), `576` (P2SH32 / CHIP-2022-05).
    pub const fn dust_floor_sats(&self) -> u64 {
        match self.addr_type {
            CashAddrType::P2pkh => bch_dust_floor_for_script_len(25),
            CashAddrType::P2sh20 => bch_dust_floor_for_script_len(23),
            CashAddrType::P2sh32 => bch_dust_floor_for_script_len(35),
        }
    }
}

/// Compute the Electrum Cash `scripthash` (`hex(reverse(SHA256(script_pubkey)))`).
pub fn electrum_scripthash_from_script(script_pubkey: &[u8]) -> String {
    let mut digest = Sha256::digest(script_pubkey);
    digest.reverse();
    hex::encode(digest)
}

/// Encode a 20-byte P2PKH hash as a canonical CashAddr (`bitcoincash:q...` or `bchtest:q...`).
pub fn encode_cashaddr_p2pkh(network: CashAddrNetwork, hash20: &[u8; 20]) -> String {
    encode_cashaddr_raw(network, CashAddrType::P2pkh, false, hash20)
        .expect("20-byte P2PKH hash always encodes")
}

/// Encode a CashAddr from network, address type, token-awareness flag, and hash bytes.
pub fn encode_cashaddr_raw(
    network: CashAddrNetwork,
    addr_type: CashAddrType,
    token_aware: bool,
    hash: &[u8],
) -> Result<String, CashAddrError> {
    let version = match (addr_type, token_aware, hash.len()) {
        (CashAddrType::P2pkh, false, 20) => 0x00u8,
        (CashAddrType::P2pkh, true, 20) => 0x10u8,
        (CashAddrType::P2sh20, false, 20) => 0x08u8,
        (CashAddrType::P2sh20, true, 20) => 0x18u8,
        (CashAddrType::P2sh32, false, 32) => 0x0bu8,
        (CashAddrType::P2sh32, true, 32) => 0x1bu8,
        _ => return Err(CashAddrError::InvalidLength),
    };

    let mut payload_bytes = Vec::with_capacity(1 + hash.len());
    payload_bytes.push(version);
    payload_bytes.extend_from_slice(hash);

    let payload_5bit = convert_bits(&payload_bytes, 8, 5, true)?;
    let prefix = network.prefix();
    let mut chk_input = expand_prefix(prefix);
    chk_input.extend_from_slice(&payload_5bit);
    chk_input.extend_from_slice(&[0u8; 8]);
    let pm = cashaddr_polymod(&chk_input);

    let mut out = String::with_capacity(prefix.len() + 1 + payload_5bit.len() + 8);
    out.push_str(prefix);
    out.push(':');
    for v in &payload_5bit {
        out.push(CASHADDR_CHARSET[usize::from(*v)] as char);
    }
    for i in 0..8 {
        let idx = ((pm >> (5 * (7 - i))) & 0x1f) as usize;
        out.push(CASHADDR_CHARSET[idx] as char);
    }
    Ok(out)
}

/// Parse and validate any CashAddr (mainnet `bitcoincash:` or testnet `bchtest:`),
/// accepting wild whitespace, surrounding quotes, bare payloads (defaulting to
/// `default_network`), and all-uppercase strings while strictly rejecting mixed-case,
/// query/fragment smuggling (`?`/`#`), wrong-chain prefixes (`ecash:`, etc.),
/// Base58 (`1...`/`3...`), and `bc1...`.
///
/// BIP-21 payment URIs with `?amount=...` query parameters must be parsed via
/// `bch_uri::parse_bch_input` rather than passed as bare addresses.
pub fn parse_cashaddr_with_default_network(
    raw: &str,
    default_network: CashAddrNetwork,
) -> Result<DecodedCashAddr, CashAddrError> {
    let cleaned = raw
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim();
    if cleaned.is_empty() {
        return Err(CashAddrError::Empty);
    }
    if cleaned.contains('?') {
        return Err(CashAddrError::InvalidCharacter('?'));
    }
    if cleaned.contains('#') {
        return Err(CashAddrError::InvalidCharacter('#'));
    }
    let addr_part = cleaned;

    // Explicitly reject BTC Bech32 and legacy Base58 addresses with clear errors.
    let lower_peek = addr_part.to_ascii_lowercase();
    if lower_peek.starts_with("bc1") || lower_peek.starts_with("tb1") || lower_peek.starts_with("bcrt1") {
        return Err(CashAddrError::Bech32BtcNotSupported);
    }
    if !addr_part.contains(':')
        && matches!(addr_part.as_bytes().first(), Some(b'1' | b'3'))
        && (25..=36).contains(&addr_part.len())
        && addr_part.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(CashAddrError::LegacyBase58NotSupported);
    }

    // Enforce single-case rule (all lowercase OR all uppercase).
    let has_lower = addr_part.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = addr_part.bytes().any(|b| b.is_ascii_uppercase());
    if has_lower && has_upper {
        return Err(CashAddrError::MixedCase);
    }

    let lowered = addr_part.to_ascii_lowercase();
    let (network, payload_str) = match lowered.split_once(':') {
        Some(("bitcoincash", rest)) => (CashAddrNetwork::Mainnet, rest),
        Some(("bchtest", rest)) => (CashAddrNetwork::Testnet, rest),
        Some((other, _)) => return Err(CashAddrError::UnsupportedPrefix(other.to_string())),
        None => (default_network, lowered.as_str()),
    };

    if payload_str.len() < 9 {
        return Err(CashAddrError::InvalidLength);
    }

    let mut data_5bit = Vec::with_capacity(payload_str.len());
    for ch in payload_str.chars() {
        let Some(val) = cashaddr_charset_rev(ch) else {
            return Err(CashAddrError::InvalidCharacter(ch));
        };
        data_5bit.push(val);
    }

    let mut chk_input = expand_prefix(network.prefix());
    chk_input.extend_from_slice(&data_5bit);
    if cashaddr_polymod(&chk_input) != 0 {
        return Err(CashAddrError::InvalidChecksum);
    }

    let payload_only_5bit = &data_5bit[..data_5bit.len() - 8];
    let payload_bytes = convert_bits(payload_only_5bit, 5, 8, false)?;
    if payload_bytes.is_empty() {
        return Err(CashAddrError::InvalidLength);
    }

    let version = payload_bytes[0];
    let hash = &payload_bytes[1..];
    if (version & 0x80) != 0 {
        return Err(CashAddrError::UnsupportedVersionByte(version));
    }

    let expected_size = match version & 0x07 {
        0 => 20,
        1 => 24,
        2 => 28,
        3 => 32,
        4 => 40,
        5 => 48,
        6 => 56,
        7 => 64,
        _ => unreachable!(),
    };
    if hash.len() != expected_size {
        return Err(CashAddrError::InvalidLength);
    }

    let (addr_type, token_aware) = match version {
        0x00 => (CashAddrType::P2pkh, false),
        0x10 => (CashAddrType::P2pkh, true),
        0x08 => (CashAddrType::P2sh20, false),
        0x18 => (CashAddrType::P2sh20, true),
        0x0b => (CashAddrType::P2sh32, false),
        0x1b => (CashAddrType::P2sh32, true),
        other => return Err(CashAddrError::UnsupportedVersionByte(other)),
    };

    Ok(DecodedCashAddr {
        network,
        addr_type,
        token_aware,
        hash: hash.to_vec(),
    })
}

/// Parse and validate a **mainnet** Bitcoin Cash CashAddr (`bitcoincash:q...` / `p...` / `z...` / `r...`
/// or bare payload). Rejects `bchtest:`, `ecash:`, `bc1...`, and legacy Base58 addresses.
pub fn parse_cashaddr_mainnet(raw: &str) -> Result<DecodedCashAddr, CashAddrError> {
    let decoded = parse_cashaddr_with_default_network(raw, CashAddrNetwork::Mainnet)?;
    if decoded.network != CashAddrNetwork::Mainnet {
        return Err(CashAddrError::WrongNetwork {
            expected: CashAddrNetwork::Mainnet,
            actual: decoded.network,
        });
    }
    Ok(decoded)
}

/// Normalize any valid mainnet CashAddr into canonical lowercase `bitcoincash:<payload>`.
pub fn normalize_cashaddr(raw: &str) -> Result<String, CashAddrError> {
    Ok(parse_cashaddr_mainnet(raw)?.encode())
}

/// Return `true` iff `raw` is a valid mainnet Bitcoin Cash CashAddr.
pub fn is_valid_cashaddr(raw: &str) -> bool {
    parse_cashaddr_mainnet(raw).is_ok()
}

/// Validate a mainnet CashAddr and return its bare payload (`q...` / `p...`) without `bitcoincash:`,
/// matching the legacy `kind:0.bch_address` wire format.
pub fn strip_cashaddr_prefix(raw: &str) -> Result<String, CashAddrError> {
    Ok(parse_cashaddr_mainnet(raw)?.payload_only())
}

fn expand_prefix(prefix: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(prefix.len() + 1);
    for b in prefix.bytes() {
        out.push(b & 0x1f);
    }
    out.push(0);
    out
}

fn cashaddr_polymod(values: &[u8]) -> u64 {
    let mut c: u64 = 1;
    for &d in values {
        let c0 = (c >> 35) as u8;
        c = ((c & 0x07_ffff_ffff) << 5) ^ u64::from(d);
        if (c0 & 0x01) != 0 {
            c ^= 0x98_f2bc_8e61;
        }
        if (c0 & 0x02) != 0 {
            c ^= 0x79_b76d_99e2;
        }
        if (c0 & 0x04) != 0 {
            c ^= 0xf3_3e5f_b3c4;
        }
        if (c0 & 0x08) != 0 {
            c ^= 0xae_2eab_e2a8;
        }
        if (c0 & 0x10) != 0 {
            c ^= 0x1e_4f43_e470;
        }
    }
    c ^ 1
}

fn cashaddr_charset_rev(c: char) -> Option<u8> {
    match c {
        'q' => Some(0),
        'p' => Some(1),
        'z' => Some(2),
        'r' => Some(3),
        'y' => Some(4),
        '9' => Some(5),
        'x' => Some(6),
        '8' => Some(7),
        'g' => Some(8),
        'f' => Some(9),
        '2' => Some(10),
        't' => Some(11),
        'v' => Some(12),
        'd' => Some(13),
        'w' => Some(14),
        '0' => Some(15),
        's' => Some(16),
        '3' => Some(17),
        'j' => Some(18),
        'n' => Some(19),
        '5' => Some(20),
        '4' => Some(21),
        'k' => Some(22),
        'h' => Some(23),
        'c' => Some(24),
        'e' => Some(25),
        '6' => Some(26),
        'm' => Some(27),
        'u' => Some(28),
        'a' => Some(29),
        '7' => Some(30),
        'l' => Some(31),
        _ => None,
    }
}

fn convert_bits(
    data: &[u8],
    from_bits: u32,
    to_bits: u32,
    pad: bool,
) -> Result<Vec<u8>, CashAddrError> {
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let maxv: u32 = (1u32 << to_bits) - 1;
    let max_acc: u32 = (1u32 << (from_bits + to_bits - 1)) - 1;
    let mut out = Vec::with_capacity((data.len() * from_bits as usize).div_ceil(to_bits as usize));

    for &value in data {
        let v = u32::from(value);
        if (v >> from_bits) != 0 {
            return Err(CashAddrError::InvalidPadding);
        }
        acc = ((acc << from_bits) | v) & max_acc;
        bits += from_bits;
        while bits >= to_bits {
            bits -= to_bits;
            out.push(((acc >> bits) & maxv) as u8);
        }
    }

    if pad {
        if bits > 0 {
            out.push(((acc << (to_bits - bits)) & maxv) as u8);
        }
    } else if bits >= from_bits || ((acc << (to_bits - bits)) & maxv) != 0 {
        return Err(CashAddrError::InvalidPadding);
    }

    Ok(out)
}

// ============================================================================
// Lossless BCH / Satoshis Integer Formatting & Parsing
// ============================================================================

/// Format an exact integer BCH satoshi amount (e.g. `546` -> `"546 sats"`).
pub fn format_bch_sats_exact(sats: u64) -> String {
    if sats == 1 {
        "1 sat".to_string()
    } else {
        format!("{} sats", format_int_commas(sats))
    }
}

/// Format an exact decimal BCH number string (`sats / 10^8`) using integer arithmetic.
/// Examples: `100_000_000` -> `"1"`, `125_000_000` -> `"1.25"`, `546` -> `"0.00000546"`.
pub fn format_bch_number(sats: u64) -> String {
    let whole = sats / BCH_SATS_PER_BCH;
    let frac = sats % BCH_SATS_PER_BCH;
    if frac == 0 {
        format_int_commas(whole)
    } else {
        let frac_padded = format!("{frac:08}");
        let trimmed = frac_padded.trim_end_matches('0');
        format!("{}.{trimmed}", format_int_commas(whole))
    }
}

/// Format a plain machine-readable BCH decimal string without commas (for BIP-21 URIs).
pub fn format_bch_number_plain(sats: u64) -> String {
    format_bch_number(sats).replace(',', "")
}

/// Format satoshis ergonomically: amounts `< 100,000 sats` display in `sats` (`"5,000 sats"`),
/// larger amounts display as `<bch> BCH` (`"0.005 BCH"`).
pub fn format_bch_auto(sats: u64) -> String {
    if sats < 100_000 {
        format_bch_sats_exact(sats)
    } else {
        format!("{} BCH", format_bch_number(sats))
    }
}

/// Validate and strip strictly canonical English thousands-grouped commas
/// (e.g., `"1,234"` or `"12,345,678"`) from an integer whole-part string.
///
/// Rejects ambiguous or locale-decimal comma formats such as `"0,01"`, `"0,001"`,
/// `"1,5"`, `"1,23"`, `",5"`, `"1,234,"`, or `"1234,567"`.
fn strip_valid_thousands_commas(whole_str: &str) -> Result<String, &'static str> {
    if !whole_str.contains(',') {
        return Ok(whole_str.to_string());
    }
    let mut parts = whole_str.split(',');
    let first = parts.next().unwrap_or("");
    if first.is_empty()
        || first.len() > 3
        || first.starts_with('0')
        || !first.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Ambiguous comma placement in BCH amount (use '.' for decimals)");
    }
    let mut out = String::with_capacity(whole_str.len());
    out.push_str(first);
    let mut saw_group = false;
    for group in parts {
        if group.len() != 3 || !group.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Ambiguous comma placement in BCH amount (use '.' for decimals)");
        }
        saw_group = true;
        out.push_str(group);
    }
    if !saw_group {
        return Err("Ambiguous comma placement in BCH amount (use '.' for decimals)");
    }
    Ok(out)
}

/// Strictly parse a BIP-21 `bitcoincash:` URI `amount=` decimal BCH value into
/// exact satoshis (`1 BCH = 100_000_000 sats`).
///
/// Allows ONLY ASCII digits `0..=9` and at most one `.` (no commas, no `+`/`-`
/// signs, no unit suffixes, non-empty digits, `<= 8` fractional digits, strictly `> 0`).
pub fn parse_bch_uri_amount(raw: &str) -> Result<u64, String> {
    let s = raw;
    if s.is_empty() {
        return Err("Empty BCH URI amount".to_string());
    }
    if !s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err(
            "Invalid BCH URI amount: only ASCII digits and at most one '.' are permitted"
                .to_string(),
        );
    }
    let (whole_str, frac_str) = match s.split_once('.') {
        Some((w, f)) => {
            if f.contains('.') {
                return Err("Invalid decimal BCH URI amount".to_string());
            }
            (w, Some(f))
        }
        None => (s, None),
    };
    if whole_str.is_empty() && frac_str.is_none_or(str::is_empty) {
        return Err("Invalid BCH URI amount".to_string());
    }
    let whole: u64 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<u64>()
            .map_err(|_| "BCH URI amount overflow".to_string())?
    };
    let frac: u64 = match frac_str {
        None | Some("") => 0,
        Some(f) => {
            if f.len() > 8 {
                return Err("BCH supports at most 8 decimal places (1 sat = 10^-8 BCH)".to_string());
            }
            let mut padded = String::with_capacity(8);
            padded.push_str(f);
            for _ in f.len()..8 {
                padded.push('0');
            }
            padded
                .parse::<u64>()
                .map_err(|_| "Invalid fractional BCH URI amount".to_string())?
        }
    };
    let sats = whole
        .checked_mul(BCH_SATS_PER_BCH)
        .and_then(|w| w.checked_add(frac))
        .ok_or_else(|| "BCH URI amount exceeds maximum representable satoshis".to_string())?;
    if sats == 0 {
        return Err("bitcoincash: URI amount must be greater than 0".to_string());
    }
    Ok(sats)
}

/// Parse a user-entered decimal BCH string (up to 8 fractional digits) into exact satoshis
/// without floating-point precision loss.
///
/// Accepts strictly valid thousands-grouped commas in the integer part (e.g. `"1,234.56"`)
/// and rejects ambiguous comma formats (such as European decimals `"0,01"` or `"1,5"`).
pub fn parse_bch_to_sats(input: &str) -> Result<u64, String> {
    let mut trimmed = input.trim();
    // Strip at most ONE case-insensitive trailing "bch" unit suffix (with optional whitespace).
    if trimmed.len() >= 3
        && let Some(tail) = trimmed.get(trimmed.len() - 3..)
        && tail.eq_ignore_ascii_case("bch")
    {
        trimmed = trimmed[..trimmed.len() - 3].trim_end();
    }
    if trimmed.is_empty() {
        return Err("Empty BCH amount".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("BCH amount cannot be negative".to_string());
    }
    let cleaned = trimmed.strip_prefix('+').unwrap_or(trimmed);
    if cleaned.is_empty() {
        return Err("Invalid BCH amount".to_string());
    }
    let mut parts = cleaned.split('.');
    let raw_whole = parts.next().unwrap_or("");
    let frac_str = parts.next();
    if parts.next().is_some() {
        return Err("Invalid decimal BCH amount".to_string());
    }
    let whole_str = strip_valid_thousands_commas(raw_whole).map_err(str::to_string)?;
    if whole_str.is_empty() && frac_str.is_none_or(str::is_empty) {
        return Err("Invalid BCH amount".to_string());
    }
    let whole: u64 = if whole_str.is_empty() {
        0
    } else {
        if !whole_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Invalid whole digits in BCH amount".to_string());
        }
        whole_str
            .parse::<u64>()
            .map_err(|_| "BCH amount overflow".to_string())?
    };
    let frac: u64 = match frac_str {
        None | Some("") => 0,
        Some(f) => {
            if !f.bytes().all(|b| b.is_ascii_digit()) {
                return Err("Invalid fractional digits in BCH amount".to_string());
            }
            if f.len() > 8 {
                return Err("BCH supports at most 8 decimal places (1 sat = 10^-8 BCH)".to_string());
            }
            let mut padded = String::with_capacity(8);
            padded.push_str(f);
            for _ in f.len()..8 {
                padded.push('0');
            }
            padded
                .parse::<u64>()
                .map_err(|_| "Invalid fractional BCH amount".to_string())?
        }
    };
    whole
        .checked_mul(BCH_SATS_PER_BCH)
        .and_then(|w| w.checked_add(frac))
        .ok_or_else(|| "BCH amount exceeds maximum representable satoshis".to_string())
}

// ============================================================================
// NBIP-05 OP_RETURN Context Binding & Nostr Event Codecs
// ============================================================================

fn is_64_lower_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Compute the 24-byte `OP_RETURN` commitment binding an on-chain BCH tip transaction
/// to its Nostr `(recipient_pubkey, target_event_id, target_coordinate)` context:
/// `"NBT1" || BLAKE3("nostrblue-bch-tip-v1" || recipient_32B || len_e || e || len_a || a)[..20]`.
pub fn compute_bch_tip_op_return(
    recipient_pubkey_hex: &str,
    target_event_id: Option<&str>,
    target_coordinate: Option<&str>,
) -> Result<[u8; 24], String> {
    let recipient_bytes = hex::decode(recipient_pubkey_hex.trim())
        .map_err(|e| format!("Invalid recipient pubkey hex: {e}"))?;
    if recipient_bytes.len() != 32 {
        return Err("Recipient pubkey must be 32 bytes".to_string());
    }
    let e_val = target_event_id.unwrap_or("").trim().to_ascii_lowercase();
    let a_val = target_coordinate.unwrap_or("").trim();

    let mut hasher = blake3::Hasher::new();
    hasher.update(DOMAIN_BCH_TIP_CONTEXT);
    hasher.update(&recipient_bytes);
    hasher.update(&(e_val.len() as u32).to_le_bytes());
    hasher.update(e_val.as_bytes());
    hasher.update(&(a_val.len() as u32).to_le_bytes());
    hasher.update(a_val.as_bytes());
    let digest = hasher.finalize();

    let mut out = [0u8; 24];
    out[..4].copy_from_slice(BCH_TIP_OP_RETURN_PREFIX);
    out[4..].copy_from_slice(&digest.as_bytes()[..20]);
    Ok(out)
}

/// Source wire format of a parsed BCH tip receipt event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BchTipReceiptFormat {
    /// Canonical NBIP-05 `kind:9323`.
    Canonical9323,
    /// Legacy ecosystem `kind:9735` without `bolt11` carrying `["t", "bch-tip"]`.
    Legacy9735,
}

/// Parsed BCH tip receipt (unverified until confirmed on-chain via Fulcrum).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedBchTip {
    pub event_id: String,
    pub format: BchTipReceiptFormat,
    /// Nostr pubkey of the event author (may be ephemeral if sent anonymously).
    pub sender_pubkey: String,
    /// Recipient Nostr pubkey (`p` tag).
    pub recipient_pubkey: String,
    /// 64-char lowercase hex BCH transaction ID.
    pub txid: String,
    /// Optional explicit output index (`vout` tag in canonical `kind:9323`).
    pub vout: Option<u32>,
    /// Unverified claimed whole-satoshi amount from the Nostr event (informational ONLY;
    /// on-chain Fulcrum verification ALWAYS determines authoritative credited sats).
    pub claimed_amount_sats: Option<u64>,
    /// Optional recipient CashAddr hint (`address` tag in canonical `kind:9323`).
    pub address_hint: Option<String>,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
    pub comment: String,
    /// True if tagged with `"superchat"` (e.g. live stream tip).
    pub is_superchat: bool,
    pub created_at: u64,
}

#[derive(Deserialize)]
struct LegacyBchTipContent {
    txid: Option<String>,
    amount_sats: Option<u64>,
    superchat: Option<bool>,
    message: Option<String>,
    comment: Option<String>,
}

/// Returns `true` iff `event` is a legacy `kind:9735` BCH tip receipt:
/// `kind == 9735`, NO `bolt11` tag, AND carries `["t", "bch-tip"]`.
pub fn is_legacy_bch_tip_event(event: &Event) -> bool {
    if event.kind != Kind::ZapReceipt {
        return false;
    }
    let mut has_bolt11 = false;
    let mut has_bch_tip = false;
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.len() >= 2 {
            if s[0] == "bolt11" && !s[1].trim().is_empty() {
                has_bolt11 = true;
            } else if s[0] == "t" && s[1].eq_ignore_ascii_case(LEGACY_BCH_TIP_TAG) {
                has_bch_tip = true;
            }
        }
    }
    !has_bolt11 && has_bch_tip
}

/// Parse an optional `["vout", "<u32>"]` tag on canonical `kind:9323` BCH tip events.
///
/// Fails closed (`Err`) on duplicate `"vout"` tags, missing values (`["vout"]`),
/// empty strings, or non-`u32` values so malformed tags never silently widen
/// downstream on-chain verification to full-transaction output aggregation (`P2-17`).
fn parse_optional_vout_tag(event: &Event) -> Result<Option<u32>, String> {
    let mut found: Option<u32> = None;
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) != Some("vout") {
            continue;
        }
        if found.is_some() {
            return Err("kind:9323 contains duplicate 'vout' tags".to_string());
        }
        let raw = s
            .get(1)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| "kind:9323 'vout' tag is missing output index".to_string())?;
        let parsed = raw
            .parse::<u32>()
            .map_err(|_| format!("kind:9323 has invalid 'vout' tag value '{raw}'"))?;
        found = Some(parsed);
    }
    Ok(found)
}

/// Parse and structurally validate either a canonical `kind:9323` NBIP-05 tip receipt
/// or a legacy `kind:9735` `#bch-tip` receipt.
///
/// NOTE: Never trusts `claimed_amount_sats` for financial/tally accounting — callers MUST
/// verify `txid` on-chain against the recipient's published CashAddr via Fulcrum.
pub fn parse_bch_tip_event(event: &Event) -> Result<ParsedBchTip, String> {
    let format = if event.kind.as_u16() == KIND_BCH_TIP {
        BchTipReceiptFormat::Canonical9323
    } else if is_legacy_bch_tip_event(event) {
        BchTipReceiptFormat::Legacy9735
    } else {
        return Err(format!(
            "Event kind {} is not a canonical kind:9323 or legacy kind:9735 #bch-tip event",
            event.kind.as_u16()
        ));
    };

    event
        .verify()
        .map_err(|e| format!("Invalid Nostr signature on BCH tip event: {e}"))?;

    let recipient_pubkey = tag_value(event, "p")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_64_lower_hex(s))
        .ok_or_else(|| "BCH tip event missing valid 64-hex 'p' tag".to_string())?;

    let target_event_id = tag_value(event, "e")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_64_lower_hex(s));
    let target_coordinate = tag_value(event, "a")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let target_kind = tag_value(event, "k").and_then(|s| s.trim().parse::<u16>().ok());

    let has_superchat_tag = event.tags.iter().any(|t| {
        let s = t.as_slice();
        s.len() >= 2 && s[0] == "t" && s[1].eq_ignore_ascii_case("superchat")
    });

    match format {
        BchTipReceiptFormat::Canonical9323 => {
            let txid = tag_value(event, "txid")
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| is_64_lower_hex(s))
                .ok_or_else(|| "kind:9323 missing valid 64-hex 'txid' tag".to_string())?;
            let vout = parse_optional_vout_tag(event)?;
            let claimed_amount_sats =
                tag_value(event, "amount").and_then(|s| s.trim().parse::<u64>().ok());
            let address_hint = tag_value(event, "address")
                .and_then(|s| normalize_cashaddr(&s).ok());
            Ok(ParsedBchTip {
                event_id: event.id.to_hex(),
                format,
                sender_pubkey: event.pubkey.to_hex(),
                recipient_pubkey,
                txid,
                vout,
                claimed_amount_sats,
                address_hint,
                target_event_id,
                target_coordinate,
                target_kind,
                comment: event.content.clone(),
                is_superchat: has_superchat_tag,
                created_at: event.created_at.as_secs(),
            })
        }
        BchTipReceiptFormat::Legacy9735 => {
            let parsed_json = serde_json::from_str::<LegacyBchTipContent>(&event.content).ok();
            let txid = tag_value(event, "txid")
                .or_else(|| parsed_json.as_ref().and_then(|j| j.txid.clone()))
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| is_64_lower_hex(s))
                .ok_or_else(|| "Legacy kind:9735 #bch-tip missing valid 64-hex txid".to_string())?;
            let claimed_amount_sats = tag_value(event, "amount")
                .and_then(|s| s.trim().parse::<u64>().ok())
                .or_else(|| parsed_json.as_ref().and_then(|j| j.amount_sats));
            let is_superchat = has_superchat_tag
                || parsed_json
                    .as_ref()
                    .and_then(|j| j.superchat)
                    .unwrap_or(false);
            let comment = parsed_json
                .as_ref()
                .and_then(|j| j.message.clone().or_else(|| j.comment.clone()))
                .unwrap_or_default();
            Ok(ParsedBchTip {
                event_id: event.id.to_hex(),
                format,
                sender_pubkey: event.pubkey.to_hex(),
                recipient_pubkey,
                txid,
                vout: None,
                claimed_amount_sats,
                address_hint: None,
                target_event_id,
                target_coordinate,
                target_kind,
                comment,
                is_superchat,
                created_at: event.created_at.as_secs(),
            })
        }
    }
}

/// Parameters for building canonical NBIP-05 `kind:9323` and legacy `kind:9735` `#bch-tip` events.
#[derive(Clone, Debug)]
pub struct BchTipReceiptParams<'a> {
    pub txid: &'a str,
    pub vout: u32,
    /// Whole satoshis paid to the recipient output.
    pub amount_sats: u64,
    /// Optional approximate USD value at send time for legacy `kind:9735` JSON content.
    pub amount_usd: Option<f64>,
    pub recipient_pubkey: &'a str,
    pub recipient_address: &'a str,
    pub target_event_id: Option<&'a str>,
    pub target_relay_hint: Option<&'a str>,
    pub target_coordinate: Option<&'a str>,
    pub target_kind: Option<u16>,
    pub is_superchat: bool,
}

/// Build canonical NBIP-05 `kind:9323` tags.
///
/// Emits whole satoshis in `["amount", "<sats>"]` and BOTH `["e", ...]` and `["a", ...]`
/// when tipping addressable events (`kind:30023` articles, `kind:30311` live streams).
pub fn build_bch_tip_tags(params: &BchTipReceiptParams<'_>) -> Result<Vec<Tag>, String> {
    let txid = params.txid.trim().to_ascii_lowercase();
    if !is_64_lower_hex(&txid) {
        return Err("txid must be 64 lowercase hex characters".to_string());
    }
    let recipient = params.recipient_pubkey.trim().to_ascii_lowercase();
    if !is_64_lower_hex(&recipient) {
        return Err("Recipient pubkey must be 64 lowercase hex characters".to_string());
    }
    let decoded = parse_cashaddr_mainnet(params.recipient_address)
        .map_err(|e| format!("Invalid recipient CashAddr: {e}"))?;
    let dust_floor = decoded.dust_floor_sats();
    let addr = decoded.encode();
    if params.amount_sats < dust_floor {
        return Err(format!(
            "BCH tip amount must be at least {dust_floor} sats"
        ));
    }

    let mut tags = Vec::with_capacity(10);
    tags.push(Tag::custom("txid", vec![txid]));
    tags.push(Tag::custom("vout", vec![params.vout.to_string()]));
    tags.push(Tag::custom("amount", vec![params.amount_sats.to_string()]));
    tags.push(Tag::custom("unit", vec!["sat".to_string()]));
    tags.push(Tag::custom("address", vec![addr]));
    tags.push(Tag::custom("p", vec![recipient]));

    if let Some(eid) = params.target_event_id.map(str::trim).filter(|s| !s.is_empty()) {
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
    if let Some(coord) = params
        .target_coordinate
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tags.push(Tag::custom("a", vec![coord.to_string()]));
    }
    if let Some(k) = params.target_kind {
        tags.push(Tag::custom("k", vec![k.to_string()]));
    }
    if params.is_superchat {
        tags.push(Tag::custom("t", vec!["superchat".to_string()]));
    }
    tags.push(Tag::custom(
        "alt",
        vec!["Bitcoin Cash on-chain tip".to_string()],
    ));
    Ok(tags)
}

/// Build `(json_content, tags)` for a legacy `kind:9735` `#bch-tip` interoperability receipt.
///
/// Exact ecosystem wire format:
/// - `content`: JSON `{"amount_sats": N, "txid": "<hex>", ...}` (optional `"amount_usd"` & `"superchat"`)
/// - `tags`: `["p", recipient]`, optional `["e", event_id]`, optional `["a", coord]`,
///   `["amount", "<whole_sats>"]`, `["t", "bch-tip"]`, optional `["t", "superchat"]`
/// - Intentionally carries NO `bolt11` tag so Lightning NIP-57 verifiers ignore it cleanly.
pub fn build_legacy_bch_tip_event_parts(
    params: &BchTipReceiptParams<'_>,
) -> Result<(String, Vec<Tag>), String> {
    let txid = params.txid.trim().to_ascii_lowercase();
    if !is_64_lower_hex(&txid) {
        return Err("txid must be 64 lowercase hex characters".to_string());
    }
    let recipient = params.recipient_pubkey.trim().to_ascii_lowercase();
    if !is_64_lower_hex(&recipient) {
        return Err("Recipient pubkey must be 64 lowercase hex characters".to_string());
    }
    let dust_floor = parse_cashaddr_mainnet(params.recipient_address)
        .map(|d| d.dust_floor_sats())
        .unwrap_or(BCH_DUST_FLOOR_SATS);
    if params.amount_sats < dust_floor {
        return Err(format!(
            "BCH tip amount must be at least {dust_floor} sats"
        ));
    }

    let mut payload = serde_json::Map::new();
    payload.insert(
        "amount_sats".to_string(),
        serde_json::Value::from(params.amount_sats),
    );
    if let Some(usd) = params.amount_usd.filter(|v| v.is_finite() && *v >= 0.0) {
        let rounded = (usd * 100.0).round() / 100.0;
        payload.insert("amount_usd".to_string(), serde_json::Value::from(rounded));
    }
    payload.insert("txid".to_string(), serde_json::Value::from(txid));
    if params.is_superchat {
        payload.insert("superchat".to_string(), serde_json::Value::from(true));
    }
    let content = serde_json::Value::Object(payload).to_string();

    let mut tags = Vec::with_capacity(7);
    tags.push(Tag::custom("p", vec![recipient]));
    if let Some(eid) = params.target_event_id.map(str::trim).filter(|s| !s.is_empty()) {
        let eid_lower = eid.to_ascii_lowercase();
        if !is_64_lower_hex(&eid_lower) {
            return Err("target_event_id must be 64 hex characters".to_string());
        }
        tags.push(Tag::custom("e", vec![eid_lower]));
    }
    if let Some(coord) = params
        .target_coordinate
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tags.push(Tag::custom("a", vec![coord.to_string()]));
    }
    tags.push(Tag::custom("amount", vec![params.amount_sats.to_string()]));
    tags.push(Tag::custom("t", vec![LEGACY_BCH_TIP_TAG.to_string()]));
    if params.is_superchat {
        tags.push(Tag::custom("t", vec!["superchat".to_string()]));
    }
    Ok((content, tags))
}

/// Build tags for a legacy `kind:30078` published BCH address event (`d = "bchnostr/bch-address"`).
pub fn build_legacy_bch_address_tags() -> Vec<Tag> {
    vec![
        Tag::custom("d", vec![LEGACY_BCH_ADDRESS_D_TAG.to_string()]),
        Tag::custom(
            "alt",
            vec!["Bitcoin Cash receiving address".to_string()],
        ),
    ]
}

/// Extract and validate a mainnet CashAddr from raw `kind:0` profile JSON content
/// (checks `bch_address`, `bch`, and `bitcoincash`).
pub fn parse_kind0_bch_address(kind0_content: &str) -> Option<String> {
    let val = serde_json::from_str::<serde_json::Value>(kind0_content).ok()?;
    for key in ["bch_address", "bch", "bitcoincash"] {
        if let Some(raw) = val.get(key).and_then(|v| v.as_str())
            && let Ok(norm) = normalize_cashaddr(raw)
        {
            return Some(norm);
        }
    }
    None
}

/// Parse and validate a mainnet CashAddr from a legacy `kind:30078` (`d = "bchnostr/bch-address"`) event.
pub fn parse_legacy_30078_bch_address(event: &Event) -> Option<String> {
    if event.kind != Kind::ApplicationSpecificData {
        return None;
    }
    let d_tag = tag_value(event, "d")?;
    if d_tag.trim() != LEGACY_BCH_ADDRESS_D_TAG {
        return None;
    }
    event.verify().ok()?;
    let trimmed = event.content.trim();
    if let Ok(norm) = normalize_cashaddr(trimmed) {
        return Some(norm);
    }
    // Some legacy writers wrap the address in a small JSON object `{ "address": "..." }`.
    let val = serde_json::from_str::<serde_json::Value>(trimmed).ok()?;
    for key in ["address", "bch_address", "cashaddr"] {
        if let Some(raw) = val.get(key).and_then(|v| v.as_str())
            && let Ok(norm) = normalize_cashaddr(raw)
        {
            return Some(norm);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;

    #[test]
    fn cashaddr_p2pkh_p2sh20_p2sh32_and_token_roundtrip() {
        // Canonical CashAddr spec test vector: 20 zero bytes P2PKH
        let zero20 = [0u8; 20];
        let encoded = encode_cashaddr_p2pkh(CashAddrNetwork::Mainnet, &zero20);
        assert_eq!(encoded, "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603");

        let dec = parse_cashaddr_mainnet(&encoded).unwrap();
        assert_eq!(dec.network, CashAddrNetwork::Mainnet);
        assert_eq!(dec.addr_type, CashAddrType::P2pkh);
        assert!(!dec.token_aware);
        assert_eq!(dec.hash, zero20);
        assert_eq!(dec.payload_only(), "qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603");
        assert_eq!(dec.script_pubkey().len(), 25);
        assert_eq!(dec.script_pubkey()[0], 0x76);
        assert_eq!(dec.script_pubkey()[24], 0xac);
        assert_eq!(dec.electrum_scripthash().len(), 64);

        // P2SH20
        let h20 = [0x11u8; 20];
        let p2sh20 = encode_cashaddr_raw(CashAddrNetwork::Mainnet, CashAddrType::P2sh20, false, &h20).unwrap();
        assert!(p2sh20.starts_with("bitcoincash:p"));
        let d20 = parse_cashaddr_mainnet(&p2sh20).unwrap();
        assert_eq!(d20.addr_type, CashAddrType::P2sh20);
        assert_eq!(d20.script_pubkey().len(), 23);
        assert_eq!(d20.script_pubkey()[0], 0xa9);
        assert_eq!(d20.script_pubkey()[22], 0x87);

        // P2SH32 (CHIP-2022-05)
        let h32 = [0x22u8; 32];
        let p2sh32 = encode_cashaddr_raw(CashAddrNetwork::Mainnet, CashAddrType::P2sh32, false, &h32).unwrap();
        assert!(p2sh32.starts_with("bitcoincash:p"));
        let d32 = parse_cashaddr_mainnet(&p2sh32).unwrap();
        assert_eq!(d32.addr_type, CashAddrType::P2sh32);
        assert_eq!(d32.hash, h32);
        assert_eq!(d32.script_pubkey().len(), 35);
        assert_eq!(d32.script_pubkey()[0], 0xaa);
        assert_eq!(d32.script_pubkey()[1], 0x20);
        assert_eq!(d32.script_pubkey()[34], 0x87);

        // Token-aware z... and r...
        let z_addr = encode_cashaddr_raw(CashAddrNetwork::Mainnet, CashAddrType::P2pkh, true, &h20).unwrap();
        assert!(z_addr.starts_with("bitcoincash:z"));
        let dz = parse_cashaddr_mainnet(&z_addr).unwrap();
        assert!(dz.token_aware);
        assert_eq!(dz.addr_type, CashAddrType::P2pkh);

        let r_addr = encode_cashaddr_raw(CashAddrNetwork::Mainnet, CashAddrType::P2sh32, true, &h32).unwrap();
        assert!(r_addr.starts_with("bitcoincash:r"));
        let dr = parse_cashaddr_mainnet(&r_addr).unwrap();
        assert!(dr.token_aware);
        assert_eq!(dr.addr_type, CashAddrType::P2sh32);
    }

    #[test]
    fn cashaddr_wild_input_normalization_and_rejections() {
        let canonical = "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";
        let bare = "qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";

        // Bare payload, uppercase, JSON quotes, whitespace
        assert_eq!(normalize_cashaddr(bare).unwrap(), canonical);
        assert_eq!(normalize_cashaddr(&canonical.to_uppercase()).unwrap(), canonical);
        assert_eq!(normalize_cashaddr(&format!("  \"{bare}\" \n")).unwrap(), canonical);
        // Reject query/fragment smuggling (`?amount=...`, `#frag`) in raw address validation.
        assert_eq!(
            parse_cashaddr_mainnet(&format!("{canonical}?amount=0.01&message=hi")),
            Err(CashAddrError::InvalidCharacter('?'))
        );
        assert_eq!(
            parse_cashaddr_mainnet(&format!("{canonical}#frag")),
            Err(CashAddrError::InvalidCharacter('#'))
        );
        assert!(!is_valid_cashaddr(&format!("{canonical}?amount=999")));
        assert_eq!(strip_cashaddr_prefix(canonical).unwrap(), bare);

        // Reject mixed case
        assert_eq!(
            parse_cashaddr_mainnet("bitcoincash:Qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603"),
            Err(CashAddrError::MixedCase)
        );
        // Reject wrong-chain ecash prefix
        assert!(matches!(
            parse_cashaddr_mainnet("ecash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603"),
            Err(CashAddrError::UnsupportedPrefix(p)) if p == "ecash"
        ));
        // Reject testnet on mainnet parser
        let testnet = encode_cashaddr_p2pkh(CashAddrNetwork::Testnet, &[0u8; 20]);
        assert!(matches!(
            parse_cashaddr_mainnet(&testnet),
            Err(CashAddrError::WrongNetwork {
                expected: CashAddrNetwork::Mainnet,
                actual: CashAddrNetwork::Testnet
            })
        ));
        // Reject BTC Bech32 and legacy Base58
        assert_eq!(
            parse_cashaddr_mainnet("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"),
            Err(CashAddrError::Bech32BtcNotSupported)
        );
        assert_eq!(
            parse_cashaddr_mainnet("1BitcoinEaterAddressDontSendf59kuE"),
            Err(CashAddrError::LegacyBase58NotSupported)
        );
        // Reject bad checksum
        assert_eq!(
            parse_cashaddr_mainnet("bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks604"),
            Err(CashAddrError::InvalidChecksum)
        );
    }

    #[test]
    fn lossless_bch_formatting_and_parsing() {
        assert_eq!(format_bch_number(0), "0");
        assert_eq!(format_bch_number(546), "0.00000546");
        assert_eq!(format_bch_number(100_000_000), "1");
        assert_eq!(format_bch_number(125_000_000), "1.25");
        assert_eq!(format_bch_auto(5_000), "5,000 sats");
        assert_eq!(format_bch_auto(100_000), "0.001 BCH");

        assert_eq!(parse_bch_to_sats("1").unwrap(), 100_000_000);
        assert_eq!(parse_bch_to_sats("0.00000546").unwrap(), 546);
        assert_eq!(parse_bch_to_sats("1.25 BCH").unwrap(), 125_000_000);
        assert_eq!(parse_bch_to_sats("1.5 Bch").unwrap(), 150_000_000);
        assert_eq!(parse_bch_to_sats(".5").unwrap(), 50_000_000);
        assert!(parse_bch_to_sats("-1").is_err());
        assert!(parse_bch_to_sats("0.000000001").is_err());
        assert!(parse_bch_to_sats("").is_err());
        assert!(parse_bch_to_sats(".").is_err());
        assert!(parse_bch_to_sats("+.").is_err());
        assert!(parse_bch_to_sats("-.").is_err());
        assert!(parse_bch_to_sats("+").is_err());
        assert!(parse_bch_to_sats("1.5BCHbch").is_err());
        assert!(parse_bch_to_sats("1.5 BCH BCH").is_err());
        assert!(parse_bch_to_sats("BCH").is_err());

        // Interactive input accepts valid thousands grouping, rejects ambiguous locale decimals.
        assert_eq!(parse_bch_to_sats("1,234.56").unwrap(), 123_456_000_000);
        assert_eq!(parse_bch_to_sats("10,000").unwrap(), 1_000_000_000_000);
        for bad in ["0,01", "0,001", "1,5", "1,23", "1234,567", ",5", "1,234,", "1.2,3"] {
            assert!(
                parse_bch_to_sats(bad).is_err(),
                "interactive parse_bch_to_sats must reject ambiguous comma format {bad:?}"
            );
        }

        // Strict BIP-21 URI amount parser rejects commas, signs, suffixes, zero, and bare dot.
        assert_eq!(parse_bch_uri_amount("0.01").unwrap(), 1_000_000);
        assert_eq!(parse_bch_uri_amount("12.34567890").unwrap(), 1_234_567_890);
        assert_eq!(parse_bch_uri_amount(".5").unwrap(), 50_000_000);
        for bad in [
            "", "0", "0.0", ".", "+.", "+1", "-1", "0,01", "1,5", "1,234", "1,234.56", "1BCH",
            "1 BCH", "0.000000001", "1..2",
        ] {
            assert!(
                parse_bch_uri_amount(bad).is_err(),
                "parse_bch_uri_amount must reject {bad:?}"
            );
        }
    }

    #[test]
    fn dust_floor_for_script_len_and_cashaddr_types() {
        assert_eq!(bch_dust_floor_for_script_len(25), BCH_DUST_FLOOR_SATS);
        assert_eq!(bch_dust_floor_for_script_len(25), 546);
        assert_eq!(bch_dust_floor_for_script_len(23), BCH_P2SH20_DUST_FLOOR_SATS);
        assert_eq!(bch_dust_floor_for_script_len(23), 540);
        assert_eq!(bch_dust_floor_for_script_len(35), BCH_P2SH32_DUST_FLOOR_SATS);
        assert_eq!(bch_dust_floor_for_script_len(35), 576);

        let p2pkh = parse_cashaddr_mainnet(&encode_cashaddr_p2pkh(
            CashAddrNetwork::Mainnet,
            &[0u8; 20],
        ))
        .unwrap();
        assert_eq!(p2pkh.dust_floor_sats(), 546);

        let p2sh20 = parse_cashaddr_mainnet(
            &encode_cashaddr_raw(CashAddrNetwork::Mainnet, CashAddrType::P2sh20, false, &[0x11u8; 20])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(p2sh20.dust_floor_sats(), 540);

        let p2sh32 = parse_cashaddr_mainnet(
            &encode_cashaddr_raw(CashAddrNetwork::Mainnet, CashAddrType::P2sh32, false, &[0x22u8; 32])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(p2sh32.dust_floor_sats(), 576);

        // Tip receipt builders must enforce P2SH32's 576-sat dust floor (rejecting 575, accepting 576)
        // and allow P2SH20's 540-sat dust floor.
        let p2sh32_addr = p2sh32.encode();
        let p2sh20_addr = p2sh20.encode();
        let txid = "aa".repeat(32);
        let recipient = "bb".repeat(32);
        let base = BchTipReceiptParams {
            txid: &txid,
            vout: 0,
            amount_sats: 575,
            amount_usd: None,
            recipient_pubkey: &recipient,
            recipient_address: &p2sh32_addr,
            target_event_id: None,
            target_relay_hint: None,
            target_coordinate: None,
            target_kind: None,
            is_superchat: false,
        };
        assert!(build_bch_tip_tags(&base).is_err());
        assert!(build_legacy_bch_tip_event_parts(&base).is_err());

        let mut ok_p2sh32 = base.clone();
        ok_p2sh32.amount_sats = 576;
        assert!(build_bch_tip_tags(&ok_p2sh32).is_ok());
        assert!(build_legacy_bch_tip_event_parts(&ok_p2sh32).is_ok());

        let mut ok_p2sh20 = base;
        ok_p2sh20.recipient_address = &p2sh20_addr;
        ok_p2sh20.amount_sats = 540;
        assert!(build_bch_tip_tags(&ok_p2sh20).is_ok());
        assert!(build_legacy_bch_tip_event_parts(&ok_p2sh20).is_ok());
    }

    #[test]
    fn canonical_9323_and_legacy_9735_tip_roundtrip() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let txid = "ab".repeat(32);
        let target_eid = "cd".repeat(32);
        let addr = "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";
        let params = BchTipReceiptParams {
            txid: &txid,
            vout: 0,
            amount_sats: 10_000,
            amount_usd: Some(0.05),
            recipient_pubkey: &recipient.public_key().to_hex(),
            recipient_address: addr,
            target_event_id: Some(&target_eid),
            target_relay_hint: Some("wss://relay.example.com"),
            target_coordinate: Some("30023:abc:my-article"),
            target_kind: Some(30023),
            is_superchat: true,
        };

        // Canonical 9323
        let tags_9323 = build_bch_tip_tags(&params).unwrap();
        let ev_9323 = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), "Great post!")
            .tags(tags_9323)
            .finalize(&sender)
            .unwrap();
        assert!(!is_legacy_bch_tip_event(&ev_9323));
        let parsed_9323 = parse_bch_tip_event(&ev_9323).unwrap();
        assert_eq!(parsed_9323.format, BchTipReceiptFormat::Canonical9323);
        assert_eq!(parsed_9323.txid, txid);
        assert_eq!(parsed_9323.vout, Some(0));
        assert_eq!(parsed_9323.claimed_amount_sats, Some(10_000));
        assert_eq!(parsed_9323.target_event_id.as_deref(), Some(target_eid.as_str()));
        assert_eq!(parsed_9323.target_coordinate.as_deref(), Some("30023:abc:my-article"));
        assert!(parsed_9323.is_superchat);

        // Legacy 9735 #bch-tip (no bolt11)
        let (legacy_content, legacy_tags) = build_legacy_bch_tip_event_parts(&params).unwrap();
        let ev_9735 = EventBuilder::new(Kind::ZapReceipt, legacy_content)
            .tags(legacy_tags)
            .finalize(&sender)
            .unwrap();
        assert!(is_legacy_bch_tip_event(&ev_9735));
        let parsed_9735 = parse_bch_tip_event(&ev_9735).unwrap();
        assert_eq!(parsed_9735.format, BchTipReceiptFormat::Legacy9735);
        assert_eq!(parsed_9735.txid, txid);
        assert_eq!(parsed_9735.claimed_amount_sats, Some(10_000));
        assert_eq!(parsed_9735.target_event_id.as_deref(), Some(target_eid.as_str()));
        assert_eq!(parsed_9735.target_coordinate.as_deref(), Some("30023:abc:my-article"));
        assert!(parsed_9735.is_superchat);

        // Lightning 9735 WITH bolt11 must NOT match is_legacy_bch_tip_event
        let ln_9735 = EventBuilder::new(Kind::ZapReceipt, "")
            .tags(vec![
                Tag::custom("bolt11", vec!["lnbc100n1...".to_string()]),
                Tag::custom("t", vec![LEGACY_BCH_TIP_TAG.to_string()]),
                Tag::custom("p", vec![recipient.public_key().to_hex()]),
            ])
            .finalize(&sender)
            .unwrap();
        assert!(!is_legacy_bch_tip_event(&ln_9735));
        assert!(parse_bch_tip_event(&ln_9735).is_err());
    }

    #[test]
    fn kind0_and_legacy_30078_address_parsers() {
        let bare = "qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";
        let canonical = "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";
        assert_eq!(
            parse_kind0_bch_address(&format!(r#"{{"name":"Alice","bch_address":"{bare}"}}"#))
                .as_deref(),
            Some(canonical)
        );
        assert_eq!(
            parse_kind0_bch_address(r#"{"bch_address":"1BitcoinEaterAddressDontSendf59kuE"}"#),
            None
        );

        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::ApplicationSpecificData, canonical)
            .tags(build_legacy_bch_address_tags())
            .finalize(&keys)
            .unwrap();
        assert_eq!(parse_legacy_30078_bch_address(&ev).as_deref(), Some(canonical));
    }

    #[test]
    fn op_return_context_binding_is_deterministic() {
        let pk = "11".repeat(32);
        let eid = "22".repeat(32);
        let a = compute_bch_tip_op_return(&pk, Some(&eid), None).unwrap();
        let b = compute_bch_tip_op_return(&pk, Some(&eid), None).unwrap();
        let c = compute_bch_tip_op_return(&pk, Some(&"33".repeat(32)), None).unwrap();
        assert_eq!(&a[..4], BCH_TIP_OP_RETURN_PREFIX);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn legacy_wallet_tombstone_detector_handles_empty_sentinel_and_status_tag() {
        let keys = Keys::generate();
        let active = EventBuilder::new(Kind::ApplicationSpecificData, "nip44-ciphertext-wif")
            .tags(vec![Tag::identifier(LEGACY_BCH_WALLET_D_TAG)])
            .finalize(&keys)
            .unwrap();
        assert!(!is_legacy_wallet_event_tombstoned(&active));

        let empty = EventBuilder::new(Kind::ApplicationSpecificData, "   ")
            .tags(vec![Tag::identifier(LEGACY_BCH_WALLET_D_TAG)])
            .finalize(&keys)
            .unwrap();
        assert!(is_legacy_wallet_event_tombstoned(&empty));

        let sentinel =
            EventBuilder::new(Kind::ApplicationSpecificData, LEGACY_WALLET_DELETED_SENTINEL)
                .tags(vec![Tag::identifier(LEGACY_BCH_WALLET_D_TAG)])
                .finalize(&keys)
                .unwrap();
        assert!(is_legacy_wallet_event_tombstoned(&sentinel));

        let tagged_ciphertext =
            EventBuilder::new(Kind::ApplicationSpecificData, "nip44-ciphertext-deleted")
                .tags(vec![
                    Tag::identifier(LEGACY_BCH_WALLET_D_TAG),
                    Tag::custom("status", vec!["tombstoned".to_string()]),
                ])
                .finalize(&keys)
                .unwrap();
        assert!(is_legacy_wallet_event_tombstoned(&tagged_ciphertext));

        let alt_deleted =
            EventBuilder::new(Kind::ApplicationSpecificData, "nip44-ciphertext-legacy-tombstone")
                .tags(vec![
                    Tag::identifier(LEGACY_BCH_WALLET_D_TAG),
                    Tag::custom("alt", vec![LEGACY_WALLET_DELETED_ALT.to_string()]),
                ])
                .finalize(&keys)
                .unwrap();
        assert!(is_legacy_wallet_event_tombstoned(&alt_deleted));

        let alt_deleted_case =
            EventBuilder::new(Kind::ApplicationSpecificData, "nip44-ciphertext-legacy-tombstone")
                .tags(vec![
                    Tag::identifier(LEGACY_BCH_WALLET_D_TAG),
                    Tag::custom("alt", vec!["  wallet deleted ".to_string()]),
                ])
                .finalize(&keys)
                .unwrap();
        assert!(is_legacy_wallet_event_tombstoned(&alt_deleted_case));

        let alt_other =
            EventBuilder::new(Kind::ApplicationSpecificData, "nip44-ciphertext-wif")
                .tags(vec![
                    Tag::identifier(LEGACY_BCH_WALLET_D_TAG),
                    Tag::custom("alt", vec!["Encrypted tip wallet".to_string()]),
                ])
                .finalize(&keys)
                .unwrap();
        assert!(!is_legacy_wallet_event_tombstoned(&alt_other));
    }

    #[test]
    fn p2_17_canonical_9323_distinguishes_absent_vout_from_malformed_or_duplicate_vout() {
        let sender = Keys::generate();
        let recipient = Keys::generate().public_key().to_hex();
        let txid = "ab".repeat(32);

        // 1. Missing `vout` tag -> Ok(None).
        let no_vout = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), "nice post")
            .tags(vec![
                Tag::custom("p", vec![recipient.clone()]),
                Tag::custom("txid", vec![txid.clone()]),
            ])
            .finalize(&sender)
            .unwrap();
        let parsed_none = parse_bch_tip_event(&no_vout).expect("absent vout is allowed");
        assert_eq!(parsed_none.vout, None);

        // 2. Valid `["vout", "2"]` -> Ok(Some(2)).
        let valid_vout = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), "nice post")
            .tags(vec![
                Tag::custom("p", vec![recipient.clone()]),
                Tag::custom("txid", vec![txid.clone()]),
                Tag::custom("vout", vec!["2".to_string()]),
            ])
            .finalize(&sender)
            .unwrap();
        let parsed_some = parse_bch_tip_event(&valid_vout).expect("valid vout parses");
        assert_eq!(parsed_some.vout, Some(2));

        // 3. Malformed / empty / bare `vout` tags MUST fail closed (never coerce to None).
        for bad_tag in [
            Tag::custom("vout", Vec::<String>::new()),
            Tag::custom("vout", vec!["".to_string()]),
            Tag::custom("vout", vec!["   ".to_string()]),
            Tag::custom("vout", vec!["abc".to_string()]),
            Tag::custom("vout", vec!["-1".to_string()]),
            Tag::custom("vout", vec!["4294967296".to_string()]),
        ] {
            let ev = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), "")
                .tags(vec![
                    Tag::custom("p", vec![recipient.clone()]),
                    Tag::custom("txid", vec![txid.clone()]),
                    bad_tag,
                ])
                .finalize(&sender)
                .unwrap();
            assert!(
                parse_bch_tip_event(&ev).is_err(),
                "malformed vout tag must fail closed"
            );
        }

        // 4. Duplicate `vout` tags MUST fail closed.
        let dup_vout = EventBuilder::new(Kind::Custom(KIND_BCH_TIP), "")
            .tags(vec![
                Tag::custom("p", vec![recipient]),
                Tag::custom("txid", vec![txid]),
                Tag::custom("vout", vec!["0".to_string()]),
                Tag::custom("vout", vec!["1".to_string()]),
            ])
            .finalize(&sender)
            .unwrap();
        assert!(parse_bch_tip_event(&dup_vout).is_err());
    }
}
