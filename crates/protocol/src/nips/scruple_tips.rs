//! Scruple Tips (Community Spec: `kind:10022` Tip Config, `kind:9322` Scruple Tip).
//!
//! Pure-Rust, zero-wallet-dependency parsers, tag builders, Bech32m address validators,
//! lossless `grains`/`XSL` formatters, and offline SIP-0002 `TokenV1` (`scashA...`)
//! decoders + context-binding & commitment (`cm`) deduplication verifiers.
//!
//! Keeping this module independent of `scruple-cash-core` guarantees that every build
//! flavor — including Play Store builds that omit the Scruple wallet crates — can safely
//! parse, validate, and render incoming Scruple tips on Nostr feeds without shipping any
//! Scruple wallet cryptography.

use std::collections::{BTreeMap, HashSet};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use nostr::event::{Event, Tag};
use serde::{Deserialize, Serialize};

use crate::event::tag_value;
use crate::nip99_commerce::format_int_commas;

/// Replaceable Scruple Tip Configuration event kind.
pub const KIND_SCRUPLE_TIP_CONFIG: u16 = 10022;
/// Regular Scruple Tip event kind carrying a P2PK-locked `scashA...` token.
pub const KIND_SCRUPLE_TIP: u16 = 9322;

/// Number of grains in `1 XSL` (`10^8`).
pub const GRAINS_PER_XSL: u64 = 100_000_000;
/// Minimum Scruple L1 dust floor (`0.00005 XSL = 5,000 grains`).
pub const SCRUPLE_L1_DUST_GRAINS: u64 = 5_000;

/// Default public Scruple mainnet federation gateway URL ("The Nostr Mint").
pub const DEFAULT_SCRUPLE_FEDERATION_URL: &str = "https://scruple.grownostr.org";
/// Default public Scruple mainnet Electrum HTTP JSON-RPC endpoint URL.
pub const DEFAULT_SCRUPLE_ELECTRUM_URL: &str = "https://electrum.scruple.money";
/// Default public Scruple mainnet Block Explorer URL.
pub const DEFAULT_SCRUPLE_EXPLORER_URL: &str = "https://explorer.scruple.money";

const TOKEN_PREFIX: &str = "scashA";
const TOKEN_VERSION_V1: u8 = 0x01;
const TOKEN_CHECKSUM_LEN: usize = 4;
const MAX_URL_LEN: usize = 256;
const MAX_MEMO_LEN: usize = 256;
const MAX_LOCK_DESC_LEN: usize = 512;
const MAX_TOKEN_NOTES: usize = 256;
const MAX_TREE_LEAVES: u32 = 1 << 28;
const MAX_NOTE_AMOUNT: u64 = 1 << 62;
const NOTE_FLAG_HAS_LOCK_DESCRIPTOR: u8 = 0x01;
const LOCK_TAG_P2PK: u8 = 0x01;
const P2PK_LOCK_LEN: usize = 1 + 83 + 8 + 83;
const SQISIGN_PK_LEN: usize = 83;
const SQISIGN_PK_HEX_LEN: usize = SQISIGN_PK_LEN * 2;

const DOMAIN_TOKEN: &[u8] = b"scruple-ecash-token-v1";
const DOMAIN_NOTE_ID: &[u8] = b"scruple-ecash-noteid-v1";
const DOMAIN_COMMITMENT: &[u8] = b"scruple-ecash-cm-v1";
const DOMAIN_P2PK: &[u8] = b"scruple-ecash-p2pk-v1";
const DOMAIN_CONTEXT: &[u8] = b"scruple-ecash-context-v1";
const DOMAIN_NOSTR_TIP_CONTEXT: &[u8] = b"scruple-nostr-tip-v1";

// ============================================================================
// Lossless Grains / XSL Formatting & Parsing
// ============================================================================

/// Format an exact integer grain amount (e.g. `5000` -> `"5,000 grains"`).
pub fn format_grains_exact(grains: u64) -> String {
    if grains == 1 {
        "1 grain".to_string()
    } else {
        format!("{} grains", format_int_commas(grains))
    }
}

/// Format an integer grain amount as decimal XSL without floating-point rounding
/// (e.g. `100_000_000` -> `"1 XSL"`, `125_000_000` -> `"1.25 XSL"`, `5_000` -> `"0.00005 XSL"`).
#[cfg(test)]
pub fn format_xsl_from_grains(grains: u64) -> String {
    format!("{} XSL", format_xsl_number(grains))
}

/// Format an integer grain amount with the `℈` Scruple symbol prefix (e.g. `"℈1.25"`).
#[cfg(test)]
pub fn format_xsl_compact(grains: u64) -> String {
    format!("℈{}", format_xsl_number(grains))
}

/// Format an exact decimal string for `grains / 10^8` using integer arithmetic.
pub fn format_xsl_number(grains: u64) -> String {
    let whole = grains / GRAINS_PER_XSL;
    let frac = grains % GRAINS_PER_XSL;
    if frac == 0 {
        format_int_commas(whole)
    } else {
        let frac_padded = format!("{frac:08}");
        let trimmed = frac_padded.trim_end_matches('0');
        format!("{}.{trimmed}", format_int_commas(whole))
    }
}

/// Format grains ergonomically: amounts `< 100,000` grains display in `grains`,
/// larger amounts display as `<xsl> XSL`.
pub fn format_scruple_auto(grains: u64) -> String {
    if grains < 100_000 {
        format_grains_exact(grains)
    } else {
        format!("{} XSL", format_xsl_number(grains))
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
        return Err("Ambiguous comma placement in XSL amount (use '.' for decimals)");
    }
    let mut out = String::with_capacity(whole_str.len());
    out.push_str(first);
    let mut saw_group = false;
    for group in parts {
        if group.len() != 3 || !group.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Ambiguous comma placement in XSL amount (use '.' for decimals)");
        }
        saw_group = true;
        out.push_str(group);
    }
    if !saw_group {
        return Err("Ambiguous comma placement in XSL amount (use '.' for decimals)");
    }
    Ok(out)
}

/// Strictly parse a BIP-21 `scruple:` URI `amount=` decimal XSL value into
/// exact grains (`1 XSL = 100_000_000 grains`).
///
/// Allows ONLY ASCII digits `0..=9` and at most one `.` (no commas, no `+`/`-`
/// signs, no `℈`/`XSL` suffixes, non-empty digits, `<= 8` fractional digits, strictly `> 0`).
pub fn parse_xsl_uri_amount(raw: &str) -> Result<u64, String> {
    let s = raw;
    if s.is_empty() {
        return Err("Empty XSL URI amount".to_string());
    }
    if !s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err(
            "Invalid XSL URI amount: only ASCII digits and at most one '.' are permitted"
                .to_string(),
        );
    }
    let (whole_str, frac_str) = match s.split_once('.') {
        Some((w, f)) => {
            if f.contains('.') {
                return Err("Invalid decimal XSL URI amount".to_string());
            }
            (w, Some(f))
        }
        None => (s, None),
    };
    if whole_str.is_empty() && frac_str.is_none_or(str::is_empty) {
        return Err("Invalid XSL URI amount".to_string());
    }
    let whole: u64 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<u64>()
            .map_err(|_| "XSL URI amount overflow".to_string())?
    };
    let frac: u64 = match frac_str {
        None | Some("") => 0,
        Some(f) => {
            if f.len() > 8 {
                return Err(
                    "XSL supports at most 8 decimal places (1 grain = 10^-8 XSL)".to_string(),
                );
            }
            let mut padded = String::with_capacity(8);
            padded.push_str(f);
            for _ in f.len()..8 {
                padded.push('0');
            }
            padded
                .parse::<u64>()
                .map_err(|_| "Invalid fractional XSL URI amount".to_string())?
        }
    };
    let grains = whole
        .checked_mul(GRAINS_PER_XSL)
        .and_then(|w| w.checked_add(frac))
        .ok_or_else(|| "XSL URI amount exceeds maximum representable grains".to_string())?;
    if grains == 0 {
        return Err("scruple: URI amount must be greater than 0".to_string());
    }
    Ok(grains)
}

/// Parse a user-entered decimal XSL string (up to 8 fractional digits) into exact grains
/// without floating-point precision loss.
///
/// Accepts strictly valid thousands-grouped commas in the integer part (e.g. `"1,234.56"`)
/// and rejects ambiguous comma formats (such as European decimals `"0,01"` or `"1,5"`).
pub fn parse_xsl_to_grains(input: &str) -> Result<u64, String> {
    let mut trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix('℈') {
        trimmed = rest.trim_start();
    }
    if trimmed.len() >= 3
        && let Some(tail) = trimmed.get(trimmed.len() - 3..)
        && tail.eq_ignore_ascii_case("xsl")
    {
        trimmed = trimmed[..trimmed.len() - 3].trim_end();
    }
    if trimmed.is_empty() {
        return Err("Empty XSL amount".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("XSL amount cannot be negative".to_string());
    }
    let cleaned = trimmed.strip_prefix('+').unwrap_or(trimmed);
    if cleaned.is_empty() {
        return Err("Invalid XSL amount".to_string());
    }
    let mut parts = cleaned.split('.');
    let raw_whole = parts.next().unwrap_or("");
    let frac_str = parts.next();
    if parts.next().is_some() {
        return Err("Invalid decimal XSL amount".to_string());
    }
    let whole_str = strip_valid_thousands_commas(raw_whole).map_err(str::to_string)?;
    if whole_str.is_empty() && frac_str.is_none_or(str::is_empty) {
        return Err("Invalid XSL amount".to_string());
    }
    let whole: u64 = if whole_str.is_empty() {
        0
    } else {
        if !whole_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Invalid whole digits in XSL amount".to_string());
        }
        whole_str
            .parse::<u64>()
            .map_err(|_| "XSL amount overflow".to_string())?
    };
    let frac: u64 = match frac_str {
        None | Some("") => 0,
        Some(f) => {
            if !f.bytes().all(|b| b.is_ascii_digit()) {
                return Err("Invalid fractional digits in XSL amount".to_string());
            }
            if f.len() > 8 {
                return Err("XSL supports at most 8 decimal places (1 grain = 10^-8 XSL)".to_string());
            }
            let mut padded = String::with_capacity(8);
            padded.push_str(f);
            for _ in f.len()..8 {
                padded.push('0');
            }
            padded
                .parse::<u64>()
                .map_err(|_| "Invalid fractional XSL amount".to_string())?
        }
    };
    whole
        .checked_mul(GRAINS_PER_XSL)
        .and_then(|w| w.checked_add(frac))
        .ok_or_else(|| "XSL amount exceeds maximum representable grains".to_string())
}

// ============================================================================
// Bech32m Scruple L1 Address Validation (`xsl1p...` / `xsl1z...` + testnet)
// ============================================================================

/// Validate a **mainnet** bare Bech32m-encoded Scruple L1 address (`xsl1p...` single-sig v1
/// or `xsl1z...` multisig v2).
///
/// Strictly rejects testnet (`txsl1...`), devnet (`dxsl1...`), and URI-prefixed (`scruple:...`)
/// inputs, and verifies BIP-350 SegWit Bech32m checksum, witness version (`Fe32::P` = v1,
/// `Fe32::Z` = v2), and exact 32-byte witness program (`addr_hash`).
pub fn is_valid_scruple_l1_address(addr: &str) -> bool {
    matches!(parse_scruple_l1_address(addr), Ok((hrp, _, _)) if hrp == "xsl")
}

/// Parse and validate a bare Bech32m Scruple L1 address (`xsl1...`, `txsl1...`, or `dxsl1...`),
/// returning `(hrp, addr_version, addr_hash)`.
///
/// Rejects `scruple:` URI prefixes — callers accepting BIP-21 URIs must strip and parse
/// the URI via `scruple_uri::parse_scruple_input` first.
pub fn parse_scruple_l1_address(addr: &str) -> Result<(String, u8, [u8; 32]), String> {
    let trimmed = addr.trim();
    if trimmed.contains(':') {
        return Err(
            "Scruple L1 address must not include a URI scheme prefix (expected bare xsl1...)"
                .to_string(),
        );
    }
    let (hrp, witness_version, program) = bech32::segwit::decode(trimmed)
        .map_err(|e| format!("Invalid Bech32m Scruple address: {e}"))?;
    let hrp_str = hrp.as_str().to_ascii_lowercase();
    if !matches!(hrp_str.as_str(), "xsl" | "txsl" | "dxsl") {
        return Err(format!("Unsupported Scruple address HRP '{hrp_str}'"));
    }
    let version = if witness_version == bech32::Fe32::P {
        1u8
    } else if witness_version == bech32::Fe32::Z {
        2u8
    } else {
        return Err(format!(
            "Unsupported Scruple address witness version '{}' (expected v1 'p' or v2 'z')",
            witness_version.to_char()
        ));
    };
    if program.len() != 32 {
        return Err(format!(
            "Invalid Scruple address program length {} (expected 32 bytes)",
            program.len()
        ));
    }
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&program);
    Ok((hrp_str, version, hash))
}

/// Strip an optional `scash:` or `scruple:` URI scheme prefix when decoding tokens.
pub fn strip_scash_uri_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    for prefix in ["scash://", "SCASH://", "scash:", "SCASH:"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim();
        }
    }
    trimmed
}

// ============================================================================
// Kind 10022: Scruple Tip Configuration & Kind 0 Fallback
// ============================================================================

/// One accepted SIP-0002 federation entry advertised in `kind:10022`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleMintEntry {
    /// 64-char lowercase hex `federation_id`.
    pub fed_id: String,
    /// Normalized gateway URL (`https://...` or Tor `.onion`, without trailing slash).
    pub gateway_url: String,
}

/// Parsed `kind:10022` Scruple Tip Configuration event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleTipConfig {
    /// Event author's 64-char lowercase hex Nostr pubkey.
    pub nostr_pubkey: String,
    /// Active 83-byte SQIsign Round-3 Level 1 public key (`166` lowercase hex chars).
    pub active_sqisign_pk: String,
    /// Historical rotated SQIsign public keys (`pubkey_prev` tags) for verifying past tips.
    pub prev_sqisign_pks: Vec<String>,
    /// Accepted SIP-0002 federations (`mint` tags).
    pub mints: Vec<ScrupleMintEntry>,
    /// Preferred relays for incoming `kind:9322` tips (`relay` tags; falls back to NIP-65).
    pub relays: Vec<String>,
    /// Event `created_at` Unix timestamp.
    pub created_at: u64,
    /// Event ID hex.
    pub event_id: String,
}

impl ScrupleTipConfig {
    /// Returns `true` if `pk_hex` matches either the active receiving key or a historical `pubkey_prev`.
    pub fn accepts_receiver_pk(&self, pk_hex: &str) -> bool {
        let lower = pk_hex.trim().to_ascii_lowercase();
        if self.active_sqisign_pk == lower {
            return true;
        }
        self.prev_sqisign_pks.iter().any(|p| p == &lower)
    }

    /// Returns `true` if `fed_id_hex` is listed among this recipient's accepted federations.
    pub fn accepts_federation(&self, fed_id_hex: &str) -> bool {
        let lower = fed_id_hex.trim().to_ascii_lowercase();
        self.mints.iter().any(|m| m.fed_id == lower)
    }

    /// Look up the advertised gateway URL for an accepted `fed_id_hex`.
    pub fn gateway_for_federation(&self, fed_id_hex: &str) -> Option<&str> {
        let lower = fed_id_hex.trim().to_ascii_lowercase();
        self.mints
            .iter()
            .find(|m| m.fed_id == lower)
            .map(|m| m.gateway_url.as_str())
    }
}

/// Optional Scruple metadata fields published inside a user's `kind:0` profile JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kind0ScrupleFields {
    /// Bech32m Scruple L1 address (`xsl1p...` / `xsl1z...`), e.g. from `scruple_address` or `xsl`.
    pub l1_address: Option<String>,
    /// Optional preferred SIP-0002 federation ID hex from `kind:0`.
    pub fed_id: Option<String>,
}

/// Extract optional Scruple L1 address and federation hints from raw `kind:0` JSON content.
pub fn parse_kind0_scruple_fields(kind0_content: &str) -> Kind0ScrupleFields {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(kind0_content) else {
        return Kind0ScrupleFields::default();
    };
    let l1_address = ["scruple_address", "xsl_address", "scruple", "xsl"]
        .iter()
        .find_map(|k| val.get(*k).and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| is_valid_scruple_l1_address(s))
        .map(|s| s.to_ascii_lowercase());
    let fed_id = ["scruple_fed_id", "scruple_federation_id"]
        .iter()
        .find_map(|k| val.get(*k).and_then(|v| v.as_str()))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_64_lower_hex(s));
    Kind0ScrupleFields { l1_address, fed_id }
}

fn is_lower_hex_len(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len
        && s.bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_64_lower_hex(s: &str) -> bool {
    is_lower_hex_len(s, 64)
}

fn is_sqisign_pk_hex(s: &str) -> bool {
    is_lower_hex_len(s, SQISIGN_PK_HEX_LEN)
}

fn normalize_gateway_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    match parsed.scheme() {
        "https" => Some(trimmed.to_string()),
        "http" => {
            // Allow Tor `.onion` (including explicit `:port`) over http.
            // Plaintext localhost/127.0.0.1 is restricted strictly to unit tests.
            let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
            #[cfg(test)]
            if host == "localhost" || host == "127.0.0.1" {
                return Some(trimmed.to_string());
            }
            if host.ends_with(".onion") && host.len() > ".onion".len() {
                Some(trimmed.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Parse a replaceable `kind:10022` Scruple Tip Configuration event.
pub fn parse_tip_config(event: &Event) -> Result<ScrupleTipConfig, String> {
    if event.kind.as_u16() != KIND_SCRUPLE_TIP_CONFIG {
        return Err(format!(
            "Expected kind {KIND_SCRUPLE_TIP_CONFIG}, got {}",
            event.kind.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid signature on kind:10022 Scruple tip config: {e}"))?;

    let mut active_pk: Option<String> = None;
    let mut prev_pks: Vec<String> = Vec::new();
    let mut mints: Vec<ScrupleMintEntry> = Vec::new();
    let mut relays: Vec<String> = Vec::new();

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.len() < 2 {
            continue;
        }
        match slice[0].as_str() {
            "pubkey" => {
                let candidate = slice[1].trim().to_ascii_lowercase();
                if !is_sqisign_pk_hex(&candidate) {
                    return Err("Invalid SQIsign pubkey tag (expected 166 hex chars)".to_string());
                }
                if active_pk.is_some() {
                    return Err("kind:10022 must contain exactly one 'pubkey' tag".to_string());
                }
                active_pk = Some(candidate);
            }
            "pubkey_prev" => {
                let candidate = slice[1].trim().to_ascii_lowercase();
                if is_sqisign_pk_hex(&candidate) && !prev_pks.contains(&candidate) {
                    prev_pks.push(candidate);
                }
            }
            "mint" if slice.len() >= 3 => {
                let fed_id = slice[1].trim().to_ascii_lowercase();
                if is_64_lower_hex(&fed_id)
                    && let Some(gateway_url) = normalize_gateway_url(&slice[2])
                    && !mints.iter().any(|m| m.fed_id == fed_id)
                {
                    mints.push(ScrupleMintEntry {
                        fed_id,
                        gateway_url,
                    });
                }
            }
            "relay" => {
                let r = slice[1].trim().trim_end_matches('/').to_string();
                if (r.starts_with("wss://") || r.starts_with("ws://")) && !relays.contains(&r) {
                    relays.push(r);
                }
            }
            _ => {}
        }
    }

    let active_sqisign_pk =
        active_pk.ok_or_else(|| "kind:10022 missing required 'pubkey' tag".to_string())?;
    if mints.is_empty() {
        return Err("kind:10022 must advertise at least one valid 'mint' tag".to_string());
    }

    Ok(ScrupleTipConfig {
        nostr_pubkey: event.pubkey.to_hex(),
        active_sqisign_pk,
        prev_sqisign_pks: prev_pks,
        mints,
        relays,
        created_at: event.created_at.as_secs(),
        event_id: event.id.to_hex(),
    })
}

/// Build canonical tags for a replaceable `kind:10022` Scruple Tip Configuration event.
pub fn build_tip_config_tags(
    active_sqisign_pk: &str,
    prev_sqisign_pks: &[String],
    mints: &[ScrupleMintEntry],
    relays: &[String],
) -> Result<Vec<Tag>, String> {
    let active_norm = active_sqisign_pk.trim().to_ascii_lowercase();
    if !is_sqisign_pk_hex(&active_norm) {
        return Err("Active SQIsign pubkey must be 166 hex characters (83 bytes)".to_string());
    }
    if mints.is_empty() {
        return Err("At least one Scruple federation mint is required".to_string());
    }

    let mut tags = Vec::with_capacity(1 + prev_sqisign_pks.len() + mints.len() + relays.len());
    tags.push(Tag::custom("pubkey", vec![active_norm.clone()]));

    let mut seen_prev = Vec::new();
    for prev in prev_sqisign_pks {
        let p = prev.trim().to_ascii_lowercase();
        if is_sqisign_pk_hex(&p) && p != active_norm && !seen_prev.contains(&p) {
            seen_prev.push(p.clone());
            tags.push(Tag::custom("pubkey_prev", vec![p]));
        }
    }

    let mut seen_feds = Vec::new();
    for mint in mints {
        let fed = mint.fed_id.trim().to_ascii_lowercase();
        if !is_64_lower_hex(&fed) {
            return Err(format!("Invalid federation_id '{fed}'"));
        }
        let url = normalize_gateway_url(&mint.gateway_url)
            .ok_or_else(|| format!("Invalid gateway URL '{}'", mint.gateway_url))?;
        if !seen_feds.contains(&fed) {
            seen_feds.push(fed.clone());
            tags.push(Tag::custom("mint", vec![fed, url]));
        }
    }

    let mut seen_relays = Vec::new();
    for relay in relays {
        let r = relay.trim().trim_end_matches('/').to_string();
        if (r.starts_with("wss://") || r.starts_with("ws://")) && !seen_relays.contains(&r) {
            seen_relays.push(r.clone());
            tags.push(Tag::custom("relay", vec![r]));
        }
    }

    // NIP-31 human-readable fallback description for clients unaware of kind:10022.
    tags.push(Tag::custom(
        "alt",
        vec!["Scruple eCash tip configuration".to_string()],
    ));

    Ok(tags)
}

/// Compute a deterministic comparison signature for `kind:10022` configuration contents
/// to prevent redundant relay republishes when nothing changed.
pub fn config_signature(
    active_sqisign_pk: &str,
    prev_sqisign_pks: &[String],
    mints: &[ScrupleMintEntry],
    relays: &[String],
) -> String {
    let mut prev_sorted: Vec<String> = prev_sqisign_pks
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    prev_sorted.sort();
    prev_sorted.dedup();

    let mut mints_sorted: Vec<(String, String)> = mints
        .iter()
        .map(|m| {
            (
                m.fed_id.trim().to_ascii_lowercase(),
                m.gateway_url.trim().trim_end_matches('/').to_string(),
            )
        })
        .collect();
    mints_sorted.sort();
    mints_sorted.dedup();

    let mut relays_sorted: Vec<String> = relays
        .iter()
        .map(|r| r.trim().trim_end_matches('/').to_string())
        .collect();
    relays_sorted.sort();
    relays_sorted.dedup();

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"nostrblue-scruple-tip-config-sig-v1");
    hasher.update(active_sqisign_pk.trim().to_ascii_lowercase().as_bytes());
    for p in &prev_sorted {
        hasher.update(b"|prev:");
        hasher.update(p.as_bytes());
    }
    for (f, u) in &mints_sorted {
        hasher.update(b"|mint:");
        hasher.update(f.as_bytes());
        hasher.update(b"=");
        hasher.update(u.as_bytes());
    }
    for r in &relays_sorted {
        hasher.update(b"|relay:");
        hasher.update(r.as_bytes());
    }
    hex::encode(hasher.finalize().as_bytes())
}

// ============================================================================
// Offline SIP-0002 TokenV1 (`scashA...`) & P2pkLock Decoder
// ============================================================================

/// Decoded SIP-0002 `P2pkLock` descriptor (`175` bytes on the wire).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedP2pkLock {
    pub receiver_pk: [u8; SQISIGN_PK_LEN],
    pub locktime: u64,
    pub refund_pk: [u8; SQISIGN_PK_LEN],
}

impl DecodedP2pkLock {
    pub fn receiver_pk_hex(&self) -> String {
        hex::encode(self.receiver_pk)
    }

    pub fn refund_pk_hex(&self) -> String {
        hex::encode(self.refund_pk)
    }

    /// Compute SIP-0002 `lock_hash = BLAKE3("scruple-ecash-p2pk-v1" || receiver_pk || u64_le(locktime) || refund_pk)`.
    pub fn lock_hash(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(DOMAIN_P2PK);
        h.update(&self.receiver_pk);
        h.update(&self.locktime.to_le_bytes());
        h.update(&self.refund_pk);
        *h.finalize().as_bytes()
    }
}

/// Decoded `CompactNote` inside an offline `TokenV1` (`scashA...`) payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedTokenNote {
    pub tree_id: u32,
    pub leaf_index: u32,
    pub amount: u64,
    pub secret: [u8; 32],
    pub lock_desc: Option<Vec<u8>>,
    pub p2pk_lock: Option<DecodedP2pkLock>,
}

impl DecodedTokenNote {
    /// Compute SIP-0002 note commitment `cm` for a bearer or P2PK note.
    pub fn commitment(&self, fed_id: &[u8; 32]) -> Result<[u8; 32], String> {
        let lock_hash = match (&self.lock_desc, &self.p2pk_lock) {
            (None, None) => [0u8; 32],
            (Some(_), Some(p2pk)) => p2pk.lock_hash(),
            _ => return Err("Unsupported non-P2PK lock descriptor".to_string()),
        };
        let note_id = blake3_domain(DOMAIN_NOTE_ID, &self.secret);
        let mut h = blake3::Hasher::new();
        h.update(DOMAIN_COMMITMENT);
        h.update(fed_id);
        h.update(&self.tree_id.to_le_bytes());
        h.update(&self.amount.to_le_bytes());
        h.update(&lock_hash);
        h.update(&note_id);
        Ok(*h.finalize().as_bytes())
    }
}

/// Decoded SIP-0002 `TokenV1` (`scashA...`) payload (offline, zero mint network calls).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedScashToken {
    pub version: u8,
    pub suite_id: u8,
    pub fed_id: [u8; 32],
    pub gateway_url: String,
    pub memo: String,
    pub notes: Vec<DecodedTokenNote>,
}

impl DecodedScashToken {
    pub fn fed_id_hex(&self) -> String {
        hex::encode(self.fed_id)
    }

    pub fn total_amount_grains(&self) -> Result<u64, String> {
        let mut seen_positions = HashSet::with_capacity(self.notes.len());
        let mut seen_secrets = HashSet::with_capacity(self.notes.len());
        let mut seen_commitments = HashSet::with_capacity(self.notes.len());
        let mut sum = 0u64;
        for note in &self.notes {
            if !seen_positions.insert((note.tree_id, note.leaf_index)) {
                return Err("Duplicate note position (tree_id, leaf_index) in TokenV1".to_string());
            }
            if !seen_secrets.insert(note.secret) {
                return Err("Duplicate note secret in TokenV1".to_string());
            }
            if let Ok(cm) = note.commitment(&self.fed_id)
                && !seen_commitments.insert(cm)
            {
                return Err("Duplicate note commitment in TokenV1".to_string());
            }
            sum = sum
                .checked_add(note.amount)
                .ok_or_else(|| "Token amount overflow".to_string())?;
        }
        Ok(sum)
    }
}

fn blake3_domain(domain: &[u8], data: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(domain);
    h.update(data);
    *h.finalize().as_bytes()
}

struct StrictCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> StrictCursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or_else(|| "Unexpected EOF reading u8".to_string())?;
        self.pos += 1;
        Ok(b)
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "Length overflow".to_string())?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| "Unexpected EOF".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let slice = self.read_exact(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    /// Read canonical minimal unsigned LEB128 varint (rejecting overlong encodings).
    fn read_varint(&mut self) -> Result<u64, String> {
        let mut value: u64 = 0;
        let mut shift: u32 = 0;
        let mut bytes_read = 0usize;
        loop {
            let b = self.read_u8()?;
            bytes_read += 1;
            if bytes_read > 10 {
                return Err("Varint exceeds 10 bytes".to_string());
            }
            if bytes_read == 10 && b > 1 {
                return Err("Varint u64 overflow".to_string());
            }
            // Minimal-encoding rule: any continuation byte cannot end with a zero high byte.
            if bytes_read > 1 && b == 0 {
                return Err("Overlong non-canonical LEB128 varint".to_string());
            }
            value |= u64::from(b & 0x7f) << shift;
            if (b & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
        }
    }

    fn read_varint_usize(&mut self, max: usize) -> Result<usize, String> {
        let v = self.read_varint()?;
        let n = usize::try_from(v).map_err(|_| "Varint exceeds usize".to_string())?;
        if n > max {
            return Err(format!("Varint {n} exceeds max {max}"));
        }
        Ok(n)
    }

    fn read_varint_u32(&mut self, max: u32) -> Result<u32, String> {
        let v = self.read_varint()?;
        let n = u32::try_from(v).map_err(|_| "Varint exceeds u32".to_string())?;
        if n > max {
            return Err(format!("Varint {n} exceeds max {max}"));
        }
        Ok(n)
    }

    fn ensure_eof(&self) -> Result<(), String> {
        if self.pos != self.buf.len() {
            return Err(format!(
                "Trailing {} bytes in TokenV1 payload",
                self.buf.len() - self.pos
            ));
        }
        Ok(())
    }
}

/// Strictly decode a SIP-0002 `TokenV1` (`scashA...`) token offline with checksum,
/// canonical LEB128, zero trailing bytes, and `P2pkLock` validation.
pub fn decode_scash_token_offline(raw_token: &str) -> Result<DecodedScashToken, String> {
    let trimmed = strip_scash_uri_prefix(raw_token);
    let encoded = trimmed
        .strip_prefix(TOKEN_PREFIX)
        .ok_or_else(|| "Token must start with 'scashA'".to_string())?;
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded.as_bytes())
        .map_err(|e| format!("Invalid Base64url token encoding: {e}"))?;
    if bytes.len() < TOKEN_CHECKSUM_LEN + 36 {
        return Err("Token payload is too short".to_string());
    }
    let (payload, checksum) = bytes.split_at(bytes.len() - TOKEN_CHECKSUM_LEN);
    let expected = blake3_domain(DOMAIN_TOKEN, payload);
    if checksum != &expected[..TOKEN_CHECKSUM_LEN] {
        return Err("Token BLAKE3 checksum mismatch".to_string());
    }

    let mut cur = StrictCursor::new(payload);
    let version = cur.read_u8()?;
    if version != TOKEN_VERSION_V1 {
        return Err(format!("Unsupported TokenV1 version 0x{version:02x}"));
    }
    let suite_id = cur.read_u8()?;
    if suite_id == 0 {
        return Err("Invalid TokenV1 suite_id 0x00".to_string());
    }
    let fed_id = cur.read_array::<32>()?;
    let url_len = cur.read_varint_usize(MAX_URL_LEN)?;
    let gateway_url = std::str::from_utf8(cur.read_exact(url_len)?)
        .map_err(|_| "gateway_url is not valid UTF-8".to_string())?
        .to_string();
    let memo_len = cur.read_varint_usize(MAX_MEMO_LEN)?;
    let memo = std::str::from_utf8(cur.read_exact(memo_len)?)
        .map_err(|_| "memo is not valid UTF-8".to_string())?
        .to_string();
    let note_count = cur.read_varint_usize(MAX_TOKEN_NOTES)?;
    if note_count == 0 {
        return Err("TokenV1 must contain at least 1 note".to_string());
    }

    let mut notes = Vec::with_capacity(note_count);
    let mut seen_positions = HashSet::with_capacity(note_count);
    let mut seen_secrets = HashSet::with_capacity(note_count);
    let mut seen_commitments = HashSet::with_capacity(note_count);
    for _ in 0..note_count {
        let tree_id = cur.read_varint_u32(u32::MAX)?;
        let leaf_index = cur.read_varint_u32(MAX_TREE_LEAVES - 1)?;
        if !seen_positions.insert((tree_id, leaf_index)) {
            return Err("Duplicate note position (tree_id, leaf_index) in TokenV1".to_string());
        }
        let amount = cur.read_varint()?;
        if amount == 0 || amount >= MAX_NOTE_AMOUNT {
            return Err(format!("Note amount {amount} out of valid SIP-0002 bounds"));
        }
        let flags = cur.read_u8()?;
        if (flags & !NOTE_FLAG_HAS_LOCK_DESCRIPTOR) != 0 {
            return Err(format!("Reserved CompactNote flag bits set: 0x{flags:02x}"));
        }
        let secret = cur.read_array::<32>()?;
        if !seen_secrets.insert(secret) {
            return Err("Duplicate note secret in TokenV1".to_string());
        }
        let (lock_desc, p2pk_lock) = if (flags & NOTE_FLAG_HAS_LOCK_DESCRIPTOR) != 0 {
            let lock_len = cur.read_varint_usize(MAX_LOCK_DESC_LEN)?;
            if lock_len == 0 {
                return Err("has_lock_descriptor flag set with lock_len == 0".to_string());
            }
            let raw_lock = cur.read_exact(lock_len)?.to_vec();
            let p2pk = decode_p2pk_lock(&raw_lock).ok();
            (Some(raw_lock), p2pk)
        } else {
            (None, None)
        };
        let note = DecodedTokenNote {
            tree_id,
            leaf_index,
            amount,
            secret,
            lock_desc,
            p2pk_lock,
        };
        if let Ok(cm) = note.commitment(&fed_id)
            && !seen_commitments.insert(cm)
        {
            return Err("Duplicate note commitment in TokenV1".to_string());
        }
        notes.push(note);
    }
    cur.ensure_eof()?;

    Ok(DecodedScashToken {
        version,
        suite_id,
        fed_id,
        gateway_url,
        memo,
        notes,
    })
}

fn decode_p2pk_lock(raw: &[u8]) -> Result<DecodedP2pkLock, String> {
    if raw.len() != P2PK_LOCK_LEN || raw[0] != LOCK_TAG_P2PK {
        return Err("Invalid P2pkLock descriptor".to_string());
    }
    let mut receiver_pk = [0u8; SQISIGN_PK_LEN];
    receiver_pk.copy_from_slice(&raw[1..1 + SQISIGN_PK_LEN]);
    let locktime = u64::from_le_bytes(
        raw[1 + SQISIGN_PK_LEN..1 + SQISIGN_PK_LEN + 8]
            .try_into()
            .map_err(|_| "locktime slice")?,
    );
    let mut refund_pk = [0u8; SQISIGN_PK_LEN];
    refund_pk.copy_from_slice(&raw[1 + SQISIGN_PK_LEN + 8..P2PK_LOCK_LEN]);
    Ok(DecodedP2pkLock {
        receiver_pk,
        locktime,
        refund_pk,
    })
}

// ============================================================================
// Context-Bound Attribution (`scruple-nostr-tip-v1` + `scruple-ecash-context-v1`)
// ============================================================================

/// Compute the 32-byte `context_hash` binding a `kind:9322` Scruple Tip to its
/// `(sender_pubkey, recipient_pubkey, e_tag, a_tag)` per Appendix D of the Scruple Tips spec.
pub fn compute_tip_context_hash(
    sender_pubkey_hex: &str,
    recipient_pubkey_hex: &str,
    target_event_id: Option<&str>,
    target_coordinate: Option<&str>,
) -> Result<[u8; 32], String> {
    let sender_bytes = hex::decode(sender_pubkey_hex.trim())
        .map_err(|e| format!("Invalid sender pubkey hex: {e}"))?;
    if sender_bytes.len() != 32 {
        return Err("Sender pubkey must be 32 bytes".to_string());
    }
    let recipient_bytes = hex::decode(recipient_pubkey_hex.trim())
        .map_err(|e| format!("Invalid recipient pubkey hex: {e}"))?;
    if recipient_bytes.len() != 32 {
        return Err("Recipient pubkey must be 32 bytes".to_string());
    }
    let e_val = target_event_id.unwrap_or("").trim();
    let a_val = target_coordinate.unwrap_or("").trim();

    let mut hasher = blake3::Hasher::new();
    hasher.update(DOMAIN_NOSTR_TIP_CONTEXT);
    hasher.update(&sender_bytes);
    hasher.update(&recipient_bytes);
    hasher.update(&(e_val.len() as u32).to_le_bytes());
    hasher.update(e_val.as_bytes());
    hasher.update(&(a_val.len() as u32).to_le_bytes());
    hasher.update(a_val.as_bytes());
    Ok(*hasher.finalize().as_bytes())
}

/// Compute SIP-0002 §3.7 context-bound note secret:
/// `BLAKE3("scruple-ecash-context-v1" || context_hash || u32_le(note_index) || salt)`.
pub fn derive_context_note_secret(
    context_hash: &[u8; 32],
    note_index: u32,
    salt: &[u8; 32],
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(DOMAIN_CONTEXT);
    hasher.update(context_hash);
    hasher.update(&note_index.to_le_bytes());
    hasher.update(salt);
    *hasher.finalize().as_bytes()
}

// ============================================================================
// Kind 9322: Scruple Tip Parsing, Tag Building, & Appendix E Deduplication
// ============================================================================

/// Parsed `kind:9322` Scruple Tip event (offline Mode 1 parsed state).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedScrupleTip {
    pub event_id: String,
    pub sender_pubkey: String,
    pub recipient_pubkey: String,
    pub fed_id: String,
    pub gateway_url: Option<String>,
    pub raw_token: String,
    pub token: DecodedScashToken,
    pub salt_hex: Option<String>,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
    pub comment: String,
    pub created_at: u64,
    /// True when a `salt` tag was present AND every note's secret matches `scruple-ecash-context-v1`.
    pub context_attributed: bool,
    /// True if any note carries `locktime > 0` (expiring/refundable tip).
    pub has_locktime: bool,
    /// Authoritative summed amount across decoded notes in `grains`.
    pub total_grains: u64,
}

/// Parse and structurally validate a `kind:9322` Scruple Tip event offline.
///
/// Enforces:
/// - `kind == 9322`
/// - Required `scash`, `p`, and `u` tags
/// - Strict `TokenV1` (`scashA...`) decoding + BLAKE3 checksum + canonical LEB128
/// - `hex(token.fed_id) == u` tag value
/// - Every note carries a valid `P2pkLock` (`flags == 0x01`, `lock_len == 175`)
/// - If `salt` tag is present, verifies every note's secret matches `scruple-ecash-context-v1`;
///   rejects events with a mismatched or malformed `salt` tag.
pub fn parse_tip_event(event: &Event) -> Result<ParsedScrupleTip, String> {
    if event.kind.as_u16() != KIND_SCRUPLE_TIP {
        return Err(format!(
            "Expected kind {KIND_SCRUPLE_TIP}, got {}",
            event.kind.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid signature on kind:9322 Scruple tip event: {e}"))?;
    let raw_token = tag_value(event, "scash")
        .ok_or_else(|| "kind:9322 missing required 'scash' tag".to_string())?;
    let recipient_pubkey = tag_value(event, "p")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_64_lower_hex(s))
        .ok_or_else(|| "kind:9322 missing valid 64-hex 'p' tag".to_string())?;

    let (fed_id, u_gateway_hint) = event
        .tags
        .iter()
        .find_map(|t| {
            let s = t.as_slice();
            if s.len() >= 2 && s[0] == "u" {
                let fid = s[1].trim().to_ascii_lowercase();
                let hint = s.get(2).and_then(|u| normalize_gateway_url(u));
                Some((fid, hint))
            } else {
                None
            }
        })
        .ok_or_else(|| "kind:9322 missing required 'u' tag".to_string())?;
    if !is_64_lower_hex(&fed_id) {
        return Err("kind:9322 'u' tag is not a 64-char hex federation_id".to_string());
    }

    let token = decode_scash_token_offline(&raw_token)?;
    if token.fed_id_hex() != fed_id {
        return Err("Token fed_id does not match kind:9322 'u' tag".to_string());
    }

    let target_event_id = tag_value(event, "e")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let target_coordinate = tag_value(event, "a")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let target_kind = tag_value(event, "k").and_then(|s| s.trim().parse::<u16>().ok());

    let salt_hex = tag_value(event, "salt").map(|s| s.trim().to_ascii_lowercase());
    let sender_pubkey = event.pubkey.to_hex();

    let mut has_locktime = false;
    for note in &token.notes {
        let Some(p2pk) = &note.p2pk_lock else {
            return Err("kind:9322 note must carry a valid SIP-0002 P2pkLock".to_string());
        };
        if p2pk.locktime > 0 {
            has_locktime = true;
        }
    }

    let context_attributed = if let Some(ref s_hex) = salt_hex {
        if !is_64_lower_hex(s_hex) {
            return Err("Invalid 'salt' tag (expected 64 lowercase hex chars)".to_string());
        }
        let salt_bytes: [u8; 32] = hex::decode(s_hex)
            .map_err(|_| "Invalid salt hex".to_string())?
            .try_into()
            .map_err(|_| "Salt must be 32 bytes".to_string())?;
        let ctx_hash = compute_tip_context_hash(
            &sender_pubkey,
            &recipient_pubkey,
            target_event_id.as_deref(),
            target_coordinate.as_deref(),
        )?;
        for (idx, note) in token.notes.iter().enumerate() {
            let expected_secret = derive_context_note_secret(&ctx_hash, idx as u32, &salt_bytes);
            if note.secret != expected_secret {
                return Err("kind:9322 note secret does not match 'salt' context binding".to_string());
            }
        }
        true
    } else {
        false
    };

    let total_grains = token.total_amount_grains()?;
    let gateway_url = u_gateway_hint.or_else(|| normalize_gateway_url(&token.gateway_url));

    Ok(ParsedScrupleTip {
        event_id: event.id.to_hex(),
        sender_pubkey,
        recipient_pubkey,
        fed_id,
        gateway_url,
        raw_token,
        token,
        salt_hex,
        target_event_id,
        target_coordinate,
        target_kind,
        comment: event.content.clone(),
        created_at: event.created_at.as_secs(),
        context_attributed,
        has_locktime,
        total_grains,
    })
}

/// Input arguments for building `kind:9322` Scruple Tip event tags.
#[derive(Clone, Debug)]
pub struct ScrupleTipTagParams<'a> {
    pub scash_token: &'a str,
    pub salt_hex: Option<&'a str>,
    pub recipient_pubkey: &'a str,
    pub fed_id: &'a str,
    pub gateway_url: Option<&'a str>,
    pub amount_grains: u64,
    pub target_event_id: Option<&'a str>,
    pub target_relay_hint: Option<&'a str>,
    pub target_coordinate: Option<&'a str>,
    pub target_kind: Option<u16>,
}

/// Build canonical tags for a `kind:9322` Scruple Tip event.
pub fn build_tip_tags(params: &ScrupleTipTagParams<'_>) -> Result<Vec<Tag>, String> {
    let recipient = params.recipient_pubkey.trim().to_ascii_lowercase();
    if !is_64_lower_hex(&recipient) {
        return Err("Recipient pubkey must be 64 lowercase hex chars".to_string());
    }
    let fed = params.fed_id.trim().to_ascii_lowercase();
    if !is_64_lower_hex(&fed) {
        return Err("Federation ID must be 64 lowercase hex chars".to_string());
    }
    let mut tags = Vec::with_capacity(8);
    tags.push(Tag::custom("scash", vec![params.scash_token.trim().to_string()]));
    if let Some(salt) = params.salt_hex {
        let s = salt.trim().to_ascii_lowercase();
        if !is_64_lower_hex(&s) {
            return Err("Salt must be 64 lowercase hex chars".to_string());
        }
        tags.push(Tag::custom("salt", vec![s]));
    }
    tags.push(Tag::custom("p", vec![recipient]));
    let mut u_vals = vec![fed];
    if let Some(gw) = params.gateway_url.and_then(normalize_gateway_url) {
        u_vals.push(gw);
    }
    tags.push(Tag::custom("u", u_vals));
    tags.push(Tag::custom("amount", vec![params.amount_grains.to_string()]));
    if let Some(eid) = params.target_event_id.filter(|s| !s.trim().is_empty()) {
        let mut e_vals = vec![eid.trim().to_ascii_lowercase()];
        if let Some(hint) = params.target_relay_hint.filter(|s| !s.trim().is_empty()) {
            e_vals.push(hint.trim().to_string());
        }
        tags.push(Tag::custom("e", e_vals));
    }
    if let Some(coord) = params.target_coordinate.filter(|s| !s.trim().is_empty()) {
        let mut a_vals = vec![coord.trim().to_string()];
        if let Some(hint) = params.target_relay_hint.filter(|s| !s.trim().is_empty()) {
            a_vals.push(hint.trim().to_string());
        }
        tags.push(Tag::custom("a", a_vals));
    }
    if let Some(k) = params.target_kind {
        tags.push(Tag::custom("k", vec![k.to_string()]));
    }
    // NIP-31 human-readable fallback description for clients unaware of kind:9322.
    tags.push(Tag::custom("alt", vec!["Scruple eCash tip".to_string()]));
    Ok(tags)
}

/// Deduplication record per counted commitment (`cm`) so a later valid `salt`-attributed
/// `kind:9322` upgrades attribution over an earlier unattributed copy without double-counting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountedNoteRecord {
    pub event_id: String,
    pub attributed: bool,
    pub amount_grains: u64,
}

/// Canonical observer deduplication key for a note commitment (`cm:<hex>`).
pub fn note_observer_key(cm: &[u8; 32]) -> String {
    format!("cm:{}", hex::encode(cm))
}

/// Canonical wallet claim deduplication key (`nf:<hex>` when nullifier is known,
/// falling back to `cm:<hex>`).
pub fn note_claim_key(nullifier: Option<&[u8; 32]>, cm: &[u8; 32]) -> String {
    match nullifier {
        Some(nf) => format!("nf:{}", hex::encode(nf)),
        None => note_observer_key(cm),
    }
}

/// Verified offline summary of deduplicated Scruple tips targeting an event or user
/// (Appendix E Mode 1: validates against recipient's `kind:10022`, filters refundable
/// `locktime > 0` notes, and deduplicates across events strictly by note commitment `cm`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VerifiedScrupleTipTally {
    /// Deduplicated total irrevocable tip amount in `grains`.
    pub total_grains: u64,
    /// Number of unique verified tip events contributing at least one deduplicated note.
    pub tip_count: usize,
    /// Unique note commitments (`cm`) included in the tally.
    pub unique_commitments: Vec<[u8; 32]>,
    /// Winning event ID per commitment `cm` (preferring context-attributed `salt` events).
    pub attributed_event_ids: Vec<String>,
    /// Per-commitment winning attribution records (`cm -> CountedNoteRecord`).
    pub counted_notes: BTreeMap<[u8; 32], CountedNoteRecord>,
}

fn collect_tips_inner(
    events: &[Event],
    expected_recipient_pubkey: &str,
    config: Option<&ScrupleTipConfig>,
) -> VerifiedScrupleTipTally {
    struct WinningNote {
        amount: u64,
        event_id: String,
        attributed: bool,
        created_at: u64,
    }

    let mut by_cm: BTreeMap<[u8; 32], WinningNote> = BTreeMap::new();

    for event in events {
        let Ok(parsed) = parse_tip_event(event) else {
            continue;
        };
        if parsed.recipient_pubkey != expected_recipient_pubkey {
            continue;
        }
        if let Some(cfg) = config
            && !cfg.accepts_federation(&parsed.fed_id)
        {
            continue;
        }
        for note in &parsed.token.notes {
            let Some(p2pk) = &note.p2pk_lock else {
                continue;
            };
            if p2pk.locktime > 0 {
                continue;
            }
            if let Some(cfg) = config
                && !cfg.accepts_receiver_pk(&p2pk.receiver_pk_hex())
            {
                continue;
            }
            let Ok(cm) = note.commitment(&parsed.token.fed_id) else {
                continue;
            };
            let replace = match by_cm.get(&cm) {
                None => true,
                Some(prev) => {
                    // Prefer context-attributed event; break ties by earliest timestamp then event_id.
                    (parsed.context_attributed && !prev.attributed)
                        || (parsed.context_attributed == prev.attributed
                            && (parsed.created_at < prev.created_at
                                || (parsed.created_at == prev.created_at
                                    && parsed.event_id < prev.event_id)))
                }
            };
            if replace {
                by_cm.insert(
                    cm,
                    WinningNote {
                        amount: note.amount,
                        event_id: parsed.event_id.clone(),
                        attributed: parsed.context_attributed,
                        created_at: parsed.created_at,
                    },
                );
            }
        }
    }

    let mut total_grains = 0u64;
    let mut unique_commitments = Vec::with_capacity(by_cm.len());
    let mut event_ids: Vec<String> = Vec::new();
    let mut counted_notes: BTreeMap<[u8; 32], CountedNoteRecord> = BTreeMap::new();
    for (cm, win) in by_cm {
        total_grains = total_grains.saturating_add(win.amount);
        unique_commitments.push(cm);
        if !event_ids.contains(&win.event_id) {
            event_ids.push(win.event_id.clone());
        }
        counted_notes.insert(
            cm,
            CountedNoteRecord {
                event_id: win.event_id,
                attributed: win.attributed,
                amount_grains: win.amount,
            },
        );
    }

    VerifiedScrupleTipTally {
        total_grains,
        tip_count: event_ids.len(),
        unique_commitments,
        attributed_event_ids: event_ids,
        counted_notes,
    }
}

/// Validate a batch of `kind:9322` events against the recipient's `kind:10022` config
/// and deduplicate individual notes strictly by commitment `cm` (Appendix E).
///
/// - Rejects tips referencing federations absent from `config.mints`.
/// - Rejects notes whose `P2pkLock.receiver_pk` matches neither `config.active_sqisign_pk`
///   nor `config.prev_sqisign_pks`.
/// - Ignores notes with `locktime > 0` (sender-refundable).
/// - Deduplicates across events by `cm`; if two events carry the same `cm` and only one
///   has valid `salt` context attribution, the attributed event wins.
pub fn collect_verified_tips(
    events: &[Event],
    config: &ScrupleTipConfig,
) -> VerifiedScrupleTipTally {
    collect_tips_inner(events, &config.nostr_pubkey, Some(config))
}

/// Offline zero-HTTP fallback verification when the recipient's `kind:10022` config
/// is not cached locally (or on build variants where the Scruple wallet is disabled):
/// enforces P2PK lock presence, rejects sender-refundable notes (`locktime > 0`),
/// and deduplicates strictly by note commitment `cm`.
pub fn collect_verified_tips_offline(
    events: &[Event],
    expected_recipient_pubkey: &str,
) -> VerifiedScrupleTipTally {
    collect_tips_inner(events, expected_recipient_pubkey, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::key::Keys;

    fn write_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        }
    }

    struct TestP2pkNote {
        tree_id: u32,
        leaf_index: u32,
        amount: u64,
        secret: [u8; 32],
        receiver_pk: [u8; 83],
        locktime: u64,
    }

    fn encode_test_p2pk_token(
        fed_id: [u8; 32],
        gateway_url: &str,
        notes: &[TestP2pkNote],
    ) -> String {
        let mut payload = Vec::new();
        payload.push(TOKEN_VERSION_V1);
        payload.push(0x01); // suite_id
        payload.extend_from_slice(&fed_id);
        write_varint(&mut payload, gateway_url.len() as u64);
        payload.extend_from_slice(gateway_url.as_bytes());
        write_varint(&mut payload, 0); // empty memo
        write_varint(&mut payload, notes.len() as u64);
        for n in notes {
            write_varint(&mut payload, u64::from(n.tree_id));
            write_varint(&mut payload, u64::from(n.leaf_index));
            write_varint(&mut payload, n.amount);
            payload.push(NOTE_FLAG_HAS_LOCK_DESCRIPTOR);
            payload.extend_from_slice(&n.secret);
            write_varint(&mut payload, P2PK_LOCK_LEN as u64);
            payload.push(LOCK_TAG_P2PK);
            payload.extend_from_slice(&n.receiver_pk);
            payload.extend_from_slice(&n.locktime.to_le_bytes());
            payload.extend_from_slice(&[0u8; 83]); // refund_pk
        }
        let checksum = blake3_domain(DOMAIN_TOKEN, &payload);
        let mut full = payload;
        full.extend_from_slice(&checksum[..4]);
        format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(full))
    }

    #[test]
    fn lossless_xsl_and_grains_formatting() {
        assert_eq!(format_grains_exact(1), "1 grain");
        assert_eq!(format_grains_exact(5_000), "5,000 grains");
        assert_eq!(format_xsl_from_grains(GRAINS_PER_XSL), "1 XSL");
        assert_eq!(format_xsl_from_grains(125_000_000), "1.25 XSL");
        assert_eq!(format_xsl_from_grains(5_000), "0.00005 XSL");
        assert_eq!(format_xsl_compact(1_000_000_001), "℈10.00000001");
        assert_eq!(parse_xsl_to_grains("1").unwrap(), 100_000_000);
        assert_eq!(parse_xsl_to_grains("℈0.00005 XSL").unwrap(), 5_000);
        assert_eq!(parse_xsl_to_grains("12.34567890").unwrap(), 1_234_567_890);
        assert!(parse_xsl_to_grains("0.000000001").is_err());
        assert!(parse_xsl_to_grains("-1").is_err());

        // Bare punctuation / signs MUST fail instead of returning Ok(0).
        for bad in [
            "", ".", "+.", "-.", ",.", "+", "℈", "XSL", "0,01", "0,001", "1,5", "1,23",
            "1234,567", ",5", "1.2,3",
        ] {
            assert!(
                parse_xsl_to_grains(bad).is_err(),
                "parse_xsl_to_grains must reject {bad:?}"
            );
        }
        // Valid thousands-grouped interactive input succeeds.
        assert_eq!(parse_xsl_to_grains("1,234.56").unwrap(), 123_456_000_000);
        assert_eq!(parse_xsl_to_grains("10,000 XSL").unwrap(), 1_000_000_000_000);

        // Strict BIP-21 URI amount parser rejects commas, signs, suffixes, zero, and bare dot.
        assert_eq!(parse_xsl_uri_amount("1.25").unwrap(), 125_000_000);
        assert_eq!(parse_xsl_uri_amount(".5").unwrap(), 50_000_000);
        for bad in [
            "", "0", "0.0", ".", "+.", "+1", "-1", "0,01", "1,5", "1,234", "℈1", "1XSL",
            "0.000000001", "1..2",
        ] {
            assert!(
                parse_xsl_uri_amount(bad).is_err(),
                "parse_xsl_uri_amount must reject {bad:?}"
            );
        }
    }

    #[test]
    fn bech32m_scruple_address_validation() {
        let program = [0x42u8; 32];
        let xsl_hrp = bech32::Hrp::parse("xsl").unwrap();
        let txsl_hrp = bech32::Hrp::parse("txsl").unwrap();
        let dxsl_hrp = bech32::Hrp::parse("dxsl").unwrap();

        let valid_v1 = bech32::segwit::encode(xsl_hrp, bech32::Fe32::P, &program).unwrap();
        assert!(valid_v1.starts_with("xsl1p"), "got {valid_v1}");
        assert_eq!(
            parse_scruple_l1_address(&valid_v1).unwrap(),
            ("xsl".to_string(), 1, program)
        );
        assert!(is_valid_scruple_l1_address(&valid_v1));
        assert!(is_valid_scruple_l1_address(&valid_v1.to_ascii_uppercase()));
        // Prefixed `scruple:` URI strings must NOT pass bare L1 address validation.
        assert!(!is_valid_scruple_l1_address(&format!("scruple:{valid_v1}")));
        assert!(parse_scruple_l1_address(&format!("scruple:{valid_v1}")).is_err());
        assert!(!is_valid_scruple_l1_address(&format!(
            "SCRUPLE:{}",
            valid_v1.to_ascii_uppercase()
        )));

        let valid_v2 = bech32::segwit::encode(xsl_hrp, bech32::Fe32::Z, &program).unwrap();
        assert!(valid_v2.starts_with("xsl1z"), "got {valid_v2}");
        assert_eq!(
            parse_scruple_l1_address(&valid_v2).unwrap(),
            ("xsl".to_string(), 2, program)
        );
        assert!(is_valid_scruple_l1_address(&valid_v2));

        let valid_testnet = bech32::segwit::encode(txsl_hrp, bech32::Fe32::P, &program).unwrap();
        assert_eq!(
            parse_scruple_l1_address(&valid_testnet).unwrap(),
            ("txsl".to_string(), 1, program)
        );
        assert!(!is_valid_scruple_l1_address(&valid_testnet));
        let valid_devnet = bech32::segwit::encode(dxsl_hrp, bech32::Fe32::Z, &program).unwrap();
        assert_eq!(
            parse_scruple_l1_address(&valid_devnet).unwrap(),
            ("dxsl".to_string(), 2, program)
        );
        assert!(!is_valid_scruple_l1_address(&valid_devnet));

        // kind:0 Scruple field parser enforces mainnet-only bare xsl1 addresses.
        let k0_main = parse_kind0_scruple_fields(&format!(r#"{{"scruple_address":"{valid_v1}"}}"#));
        assert_eq!(k0_main.l1_address.as_deref(), Some(valid_v1.as_str()));
        let k0_test = parse_kind0_scruple_fields(&format!(r#"{{"scruple_address":"{valid_testnet}"}}"#));
        assert_eq!(k0_test.l1_address, None);
        let k0_prefixed = parse_kind0_scruple_fields(&format!(r#"{{"scruple_address":"scruple:{valid_v1}"}}"#));
        assert_eq!(k0_prefixed.l1_address, None);

        // Reject witness v0 (Bech32), wrong witness versions, wrong lengths, and Bitcoin HRPs.
        let v0_bech32 = bech32::segwit::encode(xsl_hrp, bech32::Fe32::Q, &program).unwrap();
        assert!(!is_valid_scruple_l1_address(&v0_bech32));
        let bad_ver = bech32::segwit::encode(xsl_hrp, bech32::Fe32::R, &program).unwrap();
        assert!(!is_valid_scruple_l1_address(&bad_ver));
        let short_prog = bech32::segwit::encode(xsl_hrp, bech32::Fe32::P, &[0x42u8; 20]).unwrap();
        assert!(!is_valid_scruple_l1_address(&short_prog));
        assert!(!is_valid_scruple_l1_address("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"));
        let btc_taproot =
            bech32::segwit::encode(bech32::Hrp::parse("bc").unwrap(), bech32::Fe32::P, &program)
                .unwrap();
        assert!(!is_valid_scruple_l1_address(&btc_taproot));
    }

    #[test]
    fn tip_config_roundtrip_and_signature_stability() {
        let recipient = Keys::generate();
        let active_pk = "aa".repeat(83);
        let prev_pk = "bb".repeat(83);
        let fed_id = "11".repeat(32);
        let mints = vec![ScrupleMintEntry {
            fed_id: fed_id.clone(),
            gateway_url: "https://scruple.grownostr.org/".to_string(),
        }];
        let relays = vec!["wss://relay.example.com/".to_string()];

        let tags =
            build_tip_config_tags(&active_pk, std::slice::from_ref(&prev_pk), &mints, &relays)
                .unwrap();
        let ev = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG), "")
            .tags(tags)
            .finalize(&recipient)
            .unwrap();
        let cfg = parse_tip_config(&ev).unwrap();
        assert_eq!(cfg.active_sqisign_pk, active_pk);
        assert_eq!(cfg.prev_sqisign_pks, vec![prev_pk.clone()]);
        assert_eq!(cfg.mints.len(), 1);
        assert_eq!(cfg.mints[0].gateway_url, "https://scruple.grownostr.org");
        assert!(cfg.accepts_receiver_pk(&active_pk));
        assert!(cfg.accepts_receiver_pk(&prev_pk));
        assert!(cfg.accepts_federation(&fed_id));

        let sig_a = config_signature(&active_pk, std::slice::from_ref(&prev_pk), &mints, &relays);
        let sig_b = config_signature(
            &active_pk,
            std::slice::from_ref(&prev_pk),
            &[ScrupleMintEntry {
                fed_id,
                gateway_url: "https://scruple.grownostr.org".to_string(),
            }],
            &["wss://relay.example.com".to_string()],
        );
        assert_eq!(sig_a, sig_b);
    }

    #[test]
    fn offline_tip_verification_attribution_and_cm_dedup() {
        let recipient = Keys::generate();
        let sender = Keys::generate();
        let thief = Keys::generate();
        let target_eid = "cc".repeat(32);
        let fed_id = [0x22u8; 32];
        let fed_hex = hex::encode(fed_id);
        let rx_pk = [0x33u8; 83];
        let rx_pk_hex = hex::encode(rx_pk);

        let cfg_tags = build_tip_config_tags(
            &rx_pk_hex,
            &[],
            &[ScrupleMintEntry {
                fed_id: fed_hex.clone(),
                gateway_url: DEFAULT_SCRUPLE_FEDERATION_URL.to_string(),
            }],
            &[],
        )
        .unwrap();
        let cfg_ev = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG), "")
            .tags(cfg_tags)
            .finalize(&recipient)
            .unwrap();
        let cfg = parse_tip_config(&cfg_ev).unwrap();

        let salt = [0x55u8; 32];
        let salt_hex = hex::encode(salt);
        let ctx = compute_tip_context_hash(
            &sender.public_key().to_hex(),
            &recipient.public_key().to_hex(),
            Some(&target_eid),
            None,
        )
        .unwrap();
        let secret = derive_context_note_secret(&ctx, 0, &salt);
        let token_str = encode_test_p2pk_token(
            fed_id,
            DEFAULT_SCRUPLE_FEDERATION_URL,
            &[TestP2pkNote {
                tree_id: 0,
                leaf_index: 42,
                amount: 50_000,
                secret,
                receiver_pk: rx_pk,
                locktime: 0,
            }],
        );

        let tip_tags = build_tip_tags(&ScrupleTipTagParams {
            scash_token: &token_str,
            salt_hex: Some(&salt_hex),
            recipient_pubkey: &recipient.public_key().to_hex(),
            fed_id: &fed_hex,
            gateway_url: Some(DEFAULT_SCRUPLE_FEDERATION_URL),
            amount_grains: 50_000,
            target_event_id: Some(&target_eid),
            target_relay_hint: None,
            target_coordinate: None,
            target_kind: Some(1),
        })
        .unwrap();
        let real_tip = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP), "Great post!")
            .tags(tip_tags)
            .finalize(&sender)
            .unwrap();

        // Thief tries to replay the exact same scashA token with sender's salt -> rejected!
        let thief_with_salt = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP), "stolen")
            .tags(
                build_tip_tags(&ScrupleTipTagParams {
                    scash_token: &token_str,
                    salt_hex: Some(&salt_hex),
                    recipient_pubkey: &recipient.public_key().to_hex(),
                    fed_id: &fed_hex,
                    gateway_url: None,
                    amount_grains: 50_000,
                    target_event_id: Some(&target_eid),
                    target_relay_hint: None,
                    target_coordinate: None,
                    target_kind: Some(1),
                })
                .unwrap(),
            )
            .finalize(&thief)
            .unwrap();
        assert!(parse_tip_event(&thief_with_salt).is_err());

        // Thief strips salt and changes leaf_index to try to double-count -> cm is IDENTICAL,
        // so deduplication keeps ONLY the attributed sender's 50,000 grains once!
        let spoofed_leaf_token = encode_test_p2pk_token(
            fed_id,
            DEFAULT_SCRUPLE_FEDERATION_URL,
            &[TestP2pkNote {
                tree_id: 0,
                leaf_index: 999,
                amount: 50_000,
                secret,
                receiver_pk: rx_pk,
                locktime: 0,
            }],
        );
        let thief_no_salt = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP), "copy")
            .tags(
                build_tip_tags(&ScrupleTipTagParams {
                    scash_token: &spoofed_leaf_token,
                    salt_hex: None,
                    recipient_pubkey: &recipient.public_key().to_hex(),
                    fed_id: &fed_hex,
                    gateway_url: None,
                    amount_grains: 50_000,
                    target_event_id: Some(&target_eid),
                    target_relay_hint: None,
                    target_coordinate: None,
                    target_kind: Some(1),
                })
                .unwrap(),
            )
            .finalize(&thief)
            .unwrap();

        // Refundable tip with locktime > 0 must be excluded from tally.
        let refundable_token = encode_test_p2pk_token(
            fed_id,
            DEFAULT_SCRUPLE_FEDERATION_URL,
            &[TestP2pkNote {
                tree_id: 0,
                leaf_index: 43,
                amount: 99_999,
                secret: [0x77u8; 32],
                receiver_pk: rx_pk,
                locktime: 1_900_000_000,
            }],
        );
        let refundable_tip = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP), "")
            .tags(
                build_tip_tags(&ScrupleTipTagParams {
                    scash_token: &refundable_token,
                    salt_hex: None,
                    recipient_pubkey: &recipient.public_key().to_hex(),
                    fed_id: &fed_hex,
                    gateway_url: None,
                    amount_grains: 99_999,
                    target_event_id: Some(&target_eid),
                    target_relay_hint: None,
                    target_coordinate: None,
                    target_kind: Some(1),
                })
                .unwrap(),
            )
            .finalize(&sender)
            .unwrap();

        let tally = collect_verified_tips(
            &[thief_no_salt.clone(), real_tip.clone(), refundable_tip.clone()],
            &cfg,
        );
        assert_eq!(tally.total_grains, 50_000);
        assert_eq!(tally.tip_count, 1);
        assert_eq!(tally.attributed_event_ids, vec![real_tip.id.to_hex()]);

        // Offline fallback (no kind:10022 config cached) must STILL dedup by cm and reject locktime > 0.
        let offline = collect_verified_tips_offline(
            &[thief_no_salt.clone(), real_tip.clone(), refundable_tip],
            &recipient.public_key().to_hex(),
        );
        assert_eq!(offline.total_grains, 50_000);
        assert_eq!(offline.tip_count, 1);
        assert_eq!(offline.attributed_event_ids, vec![real_tip.id.to_hex()]);
        assert_eq!(offline.counted_notes.len(), 1);
        let cm = tally.unique_commitments[0];
        let rec = offline.counted_notes.get(&cm).unwrap();
        assert!(rec.attributed);
        assert_eq!(rec.event_id, real_tip.id.to_hex());
        assert_eq!(rec.amount_grains, 50_000);

        // Verify NIP-31 `alt` tag presence on both config and tip events.
        assert!(cfg_ev
            .tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("alt")));
        assert!(real_tip
            .tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("alt")));

        // Observer key uses cm:<hex>; claim key prefers nf:<hex> and falls back to cm:<hex>.
        let nf = [0x99u8; 32];
        assert!(note_observer_key(&cm).starts_with("cm:"));
        assert!(note_claim_key(Some(&nf), &cm).starts_with("nf:"));
        assert_eq!(note_claim_key(None, &cm), note_observer_key(&cm));
    }

    #[test]
    fn normalizes_onion_with_port_mint_url() {
        assert_eq!(
            normalize_gateway_url("http://scruplemint56charsaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.onion:8080/").as_deref(),
            Some("http://scruplemint56charsaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.onion:8080")
        );
        assert_eq!(
            normalize_gateway_url("http://scruplemint.onion:9001").as_deref(),
            Some("http://scruplemint.onion:9001")
        );
        // Plaintext clearnet HTTP and embedded credentials must still be rejected.
        assert_eq!(normalize_gateway_url("http://mint.example.com:8080"), None);
        assert_eq!(
            normalize_gateway_url("https://user:pass@mint.example.com"),
            None
        );
    }

    #[test]
    fn offline_token_decoder_rejects_duplicate_notes_positions_and_secrets() {
        let fed_id = [0x33u8; 32];
        let rx_pk = [0x44u8; SQISIGN_PK_LEN];
        let dup_identical = encode_test_p2pk_token(
            fed_id,
            DEFAULT_SCRUPLE_FEDERATION_URL,
            &[
                TestP2pkNote {
                    tree_id: 0,
                    leaf_index: 9,
                    amount: 25_000,
                    secret: [0x11u8; 32],
                    receiver_pk: rx_pk,
                    locktime: 0,
                },
                TestP2pkNote {
                    tree_id: 0,
                    leaf_index: 9,
                    amount: 25_000,
                    secret: [0x11u8; 32],
                    receiver_pk: rx_pk,
                    locktime: 0,
                },
            ],
        );
        let err = decode_scash_token_offline(&dup_identical).unwrap_err();
        assert!(
            err.to_ascii_lowercase().contains("duplicate"),
            "identical duplicate notes must fail decode, got: {err}"
        );

        let dup_position = encode_test_p2pk_token(
            fed_id,
            DEFAULT_SCRUPLE_FEDERATION_URL,
            &[
                TestP2pkNote {
                    tree_id: 1,
                    leaf_index: 5,
                    amount: 25_000,
                    secret: [0x21u8; 32],
                    receiver_pk: rx_pk,
                    locktime: 0,
                },
                TestP2pkNote {
                    tree_id: 1,
                    leaf_index: 5,
                    amount: 25_000,
                    secret: [0x22u8; 32],
                    receiver_pk: rx_pk,
                    locktime: 0,
                },
            ],
        );
        assert!(decode_scash_token_offline(&dup_position).is_err());

        let dup_secret = encode_test_p2pk_token(
            fed_id,
            DEFAULT_SCRUPLE_FEDERATION_URL,
            &[
                TestP2pkNote {
                    tree_id: 1,
                    leaf_index: 5,
                    amount: 25_000,
                    secret: [0x31u8; 32],
                    receiver_pk: rx_pk,
                    locktime: 0,
                },
                TestP2pkNote {
                    tree_id: 1,
                    leaf_index: 6,
                    amount: 25_000,
                    secret: [0x31u8; 32],
                    receiver_pk: rx_pk,
                    locktime: 0,
                },
            ],
        );
        assert!(decode_scash_token_offline(&dup_secret).is_err());

        // Direct DecodedScashToken::total_amount_grains must also reject duplicates.
        let manual_dup = DecodedScashToken {
            version: TOKEN_VERSION_V1,
            suite_id: 1,
            fed_id,
            gateway_url: DEFAULT_SCRUPLE_FEDERATION_URL.to_string(),
            memo: String::new(),
            notes: vec![
                DecodedTokenNote {
                    tree_id: 0,
                    leaf_index: 1,
                    amount: 10_000,
                    secret: [0x41u8; 32],
                    lock_desc: None,
                    p2pk_lock: None,
                },
                DecodedTokenNote {
                    tree_id: 0,
                    leaf_index: 2,
                    amount: 10_000,
                    secret: [0x41u8; 32],
                    lock_desc: None,
                    p2pk_lock: None,
                },
            ],
        };
        assert!(manual_dup.total_amount_grains().is_err());
    }
}
