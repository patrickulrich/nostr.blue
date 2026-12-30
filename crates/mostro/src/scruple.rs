//! Pure-Rust Scruple (`XSL` / `℈`) protocol primitives for Mostro P2P trading.
//!
//! Verified against <https://docs.scruple.money/> and live `scruple-electrum`:
//! - Currency ticker: `XSL`, symbol: `℈` (`\u{2108}`)
//! - Subunit: `1 XSL = 100,000,000 grains` (`GRAINS_PER_XSL`)
//! - Block target: `300s` (5 minutes), dust floor: `5,000 grains`
//! - Addresses: BIP-350 Bech32m v1 single-key (`xsl1p...` / `txsl1p...` / `dxsl1p...`)
//!   and v2 native M-of-N multisig (`xsl1z...` / `txsl1z...` / `dxsl1z...`),
//!   each encoding a 32-byte BLAKE3 `addr_hash`, plus legacy `xsl1:<64-hex>` / `xsl2:<64-hex>`.
//! - Payment URI: `scruple:<bech32m_addr>?amount=<xsl>`

use bech32::Fe32;
#[cfg(test)]
use bech32::Hrp;
use serde::{Deserialize, Serialize};

/// ISO-style ticker used in Mostro's `fiat_code` (`varchar(5)`).
pub const SCRUPLE_CODE: &str = "XSL";

/// Official Scruple currency symbol (`U+2108`).
pub const SCRUPLE_SYMBOL: &str = "℈";

/// Number of grains in 1 XSL (`10^8`).
pub const GRAINS_PER_XSL: u64 = 100_000_000;

/// Default public CORS-enabled Scruple Electrum JSON-RPC 2.0 endpoint.
pub const DEFAULT_SCRUPLE_ELECTRUM_URL: &str = "https://electrum.scruple.money/";

/// Default public Scruple block explorer base URL.
pub const DEFAULT_SCRUPLE_EXPLORER_URL: &str = "https://explorer.scruple.money";

/// Scruple payment method quick-pick presets for Mostro orders.
pub const SCRUPLE_PAYMENT_METHODS: &[&str] = &[
    "Scruple L1 (On-Chain)",
    "ScruplePay",
    "Scruple 2-of-3 Multisig (xsl1z)",
    "Scruple eCash (Mainnet)",
];

/// Returns `true` when `code` refers to Scruple (`XSL`, case-insensitive).
pub fn is_scruple_currency(code: &str) -> bool {
    code.trim().eq_ignore_ascii_case(SCRUPLE_CODE)
}

/// Format an XSL amount with its ticker (`"10 XSL"`).
pub fn format_xsl_display(amount_display: &str) -> String {
    let trimmed = amount_display.trim();
    if trimmed.is_empty() {
        SCRUPLE_CODE.to_string()
    } else {
        format!("{trimmed} {SCRUPLE_CODE}")
    }
}

/// Scruple network encoded in the Bech32m HRP (`xsl`, `txsl`, `dxsl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrupleNetwork {
    Mainnet,
    Testnet,
    Devnet,
}

impl ScrupleNetwork {
    pub fn hrp(self) -> &'static str {
        match self {
            Self::Mainnet => "xsl",
            Self::Testnet => "txsl",
            Self::Devnet => "dxsl",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mainnet => "Mainnet",
            Self::Testnet => "Testnet",
            Self::Devnet => "Devnet",
        }
    }
}

/// Scruple witness version / address type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrupleAddressKind {
    /// Witness version 1 (`p`): post-quantum SQIsign single-key address (`xsl1p...`).
    SingleKeyV1,
    /// Witness version 2 (`z`): native M-of-N multisig address (`xsl1z...`).
    MultisigV2,
}

impl ScrupleAddressKind {
    pub fn witness_version(self) -> Fe32 {
        match self {
            Self::SingleKeyV1 => Fe32::P,
            Self::MultisigV2 => Fe32::Z,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SingleKeyV1 => "Single-Key (v1)",
            Self::MultisigV2 => "Native Multisig (v2)",
        }
    }
}

/// Parsed and validated Scruple address (Bech32m v1/v2 or legacy `xsl1:`/`xsl2:`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleAddress {
    /// Original normalized string provided by the user.
    pub raw: String,
    /// Canonical BIP-350 Bech32m representation (`xsl1p...` / `xsl1z...`).
    pub bech32m: String,
    pub network: ScrupleNetwork,
    pub kind: ScrupleAddressKind,
    /// Canonical lowercase 64-hex 32-byte BLAKE3 address hash (matches `outputs[].addr_hash`).
    pub addr_hash_hex: String,
    /// `true` if parsed from legacy unchecksummed `xsl1:<hex>` / `xsl2:<hex>`.
    pub is_legacy: bool,
}

impl ScrupleAddress {
    /// Parse and validate a checksummed BIP-350 Bech32m Scruple address (`xsl1p...` / `xsl1z...`).
    ///
    /// Legacy unchecksummed `xsl1:<64-hex>` and `xsl2:<64-hex>` formats are strictly rejected
    /// across `nostr.blue` to prevent unchecksummed typo loss of funds.
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("Scruple address is empty.".to_string());
        }
        let lower = trimmed.to_ascii_lowercase();

        // Strictly reject legacy unchecksummed `xsl1:<64-hex>` / `xsl2:<64-hex>` addresses.
        if let Some((prefix, _)) = lower.split_once(':') {
            return Err(format!(
                "Legacy unchecksummed '{prefix}:' Scruple addresses are not supported. Use a checksummed Bech32m address (xsl1p... single-sig or xsl1z... multisig)."
            ));
        }

        // Standard BIP-350 Bech32m SegWit-style address (`xsl1p...`, `xsl1z...`, `txsl1...`, `dxsl1...`).
        let (hrp, version, program) = bech32::segwit::decode(trimmed)
            .map_err(|e| format!("Invalid Scruple Bech32m address checksum or encoding: {e}"))?;
        let network = match hrp.as_str().to_ascii_lowercase().as_str() {
            "xsl" => ScrupleNetwork::Mainnet,
            "txsl" => ScrupleNetwork::Testnet,
            "dxsl" => ScrupleNetwork::Devnet,
            other => {
                return Err(format!(
                    "Unsupported Scruple address prefix '{other}' (expected xsl, txsl, or dxsl)."
                ));
            }
        };
        let kind = if version == Fe32::P {
            ScrupleAddressKind::SingleKeyV1
        } else if version == Fe32::Z {
            ScrupleAddressKind::MultisigV2
        } else {
            return Err(format!(
                "Unsupported Scruple address version '{}' (expected v1 'p' or v2 'z').",
                version.to_char()
            ));
        };
        if program.len() != 32 {
            return Err(format!(
                "Invalid Scruple address hash length: expected 32 bytes, got {}.",
                program.len()
            ));
        }
        let addr_hash_hex = hex::encode(&program);
        let canonical = bech32::segwit::encode(hrp, version, &program)
            .map_err(|e| format!("Failed to canonicalize Scruple address: {e}"))?;

        Ok(Self {
            raw: lower,
            bech32m: canonical,
            network,
            kind,
            addr_hash_hex,
            is_legacy: false,
        })
    }

    /// Encode a 32-byte `addr_hash` into a canonical BIP-350 Bech32m Scruple address.
    #[cfg(test)]
    pub fn from_hash_bytes(
        network: ScrupleNetwork,
        kind: ScrupleAddressKind,
        hash: &[u8; 32],
    ) -> Result<Self, String> {
        let hrp = Hrp::parse(network.hrp()).map_err(|e| format!("Invalid HRP: {e}"))?;
        let bech32m = bech32::segwit::encode(hrp, kind.witness_version(), hash)
            .map_err(|e| format!("Failed to encode Scruple address: {e}"))?;
        Ok(Self {
            raw: bech32m.clone(),
            bech32m,
            network,
            kind,
            addr_hash_hex: hex::encode(hash),
            is_legacy: false,
        })
    }

    /// Cross-check Scruple address network against a Mostro daemon's advertised
    /// Bitcoin `lnd_networks` (`mainnet` ↔ `Mainnet`; `testnet`/`signet`/`regtest` ↔ `Testnet`/`Devnet`).
    /// Returns `true` when `lnd_networks` is empty (unknown daemon network).
    pub fn matches_btc_network(&self, lnd_networks: &[String]) -> bool {
        if lnd_networks.is_empty() {
            return true;
        }
        let daemon_is_mainnet = lnd_networks
            .iter()
            .any(|n| n.eq_ignore_ascii_case("mainnet") || n.eq_ignore_ascii_case("bitcoin"));
        let daemon_is_test = lnd_networks.iter().any(|n| {
            let l = n.to_ascii_lowercase();
            l.contains("test") || l == "signet" || l == "regtest"
        });
        match self.network {
            ScrupleNetwork::Mainnet => daemon_is_mainnet || !daemon_is_test,
            ScrupleNetwork::Testnet | ScrupleNetwork::Devnet => daemon_is_test || !daemon_is_mainnet,
        }
    }
}

/// Parsed `scruple:<bech32m_addr>?amount=<xsl>` ScruplePay URI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScruplePaymentUri {
    pub address: ScrupleAddress,
    /// Exact requested amount in grains (if `?amount=` was provided).
    pub amount_grains: Option<u64>,
    /// Optional human-readable memo / label parameter.
    pub memo: Option<String>,
}

/// Build a canonical ScruplePay URI (`scruple:<bech32m_addr>?amount=<xsl>`).
pub fn build_payment_uri(address: &ScrupleAddress, amount_xsl: Option<u64>) -> String {
    match amount_xsl.filter(|&v| v > 0) {
        Some(xsl) => format!("scruple:{}?amount={xsl}", address.bech32m),
        None => format!("scruple:{}", address.bech32m),
    }
}

/// Parse a `scruple:` / `scruples:` / `xsl:` payment URI (`<scheme><addr>[?amount=<xsl>[&memo=...]]`).
pub fn parse_payment_uri(input: &str) -> Result<ScruplePaymentUri, String> {
    let trimmed = input.trim();
    let rest = nostrblue_protocol::wallet_uri::strip_ascii_prefix_ci(trimmed, "scruple:")
        .or_else(|| nostrblue_protocol::wallet_uri::strip_ascii_prefix_ci(trimmed, "scruples:"))
        .or_else(|| nostrblue_protocol::wallet_uri::strip_ascii_prefix_ci(trimmed, "xsl:"))
        .ok_or_else(|| "URI must start with 'scruple:', 'scruples:', or 'xsl:'.".to_string())?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (addr_part, query_opt) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let address = ScrupleAddress::parse(addr_part)?;
    let mut amount_grains: Option<u64> = None;
    let mut memo: Option<String> = None;

    if let Some(query) = query_opt {
        for (k, v) in nostrblue_protocol::scruple_uri::parse_scruple_uri_query_pairs(query) {
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            if k.eq_ignore_ascii_case("amount") {
                amount_grains = Some(parse_xsl_decimal_to_grains(val)?);
            } else if (k.eq_ignore_ascii_case("memo")
                || k.eq_ignore_ascii_case("label")
                || k.eq_ignore_ascii_case("message"))
                && memo.is_none()
            {
                memo = nostrblue_protocol::scruple_uri::sanitize_uri_memo(&v);
            }
        }
    }
    Ok(ScruplePaymentUri {
        address,
        amount_grains,
        memo,
    })
}

/// Validate a 64-character hexadecimal Scruple transaction ID (normalized lowercase).
pub fn validate_scruple_txid(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    let bytes = decode_32byte_hex(trimmed, "Scruple transaction ID")?;
    Ok(hex::encode(bytes))
}

/// Convert a whole-unit XSL integer amount to exact grains (`xsl * 100_000_000`).
pub fn xsl_to_grains(xsl: u64) -> Option<u64> {
    xsl.checked_mul(GRAINS_PER_XSL)
}

/// Parse a decimal XSL string (up to 8 fractional digits, e.g. `"10"` or `"1.25"`)
/// into exact integer grains with zero floating-point rounding error.
pub fn parse_xsl_decimal_to_grains(input: &str) -> Result<u64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err("XSL amount must be a positive number.".to_string());
    }
    let (whole_str, frac_str) = match trimmed.split_once('.') {
        Some((w, f)) => (w, f),
        None => (trimmed, ""),
    };
    if frac_str.len() > 8 || !frac_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("XSL amount supports at most 8 decimal places (grains).".to_string());
    }
    let whole: u64 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<u64>()
            .map_err(|_| "Invalid whole XSL amount.".to_string())?
    };
    let mut padded_frac = String::from(frac_str);
    while padded_frac.len() < 8 {
        padded_frac.push('0');
    }
    let frac: u64 = padded_frac
        .parse::<u64>()
        .map_err(|_| "Invalid fractional XSL amount.".to_string())?;
    whole
        .checked_mul(GRAINS_PER_XSL)
        .and_then(|g| g.checked_add(frac))
        .ok_or_else(|| "XSL grain amount overflow.".to_string())
}

/// Format an exact grain integer as human-readable XSL (trimming trailing fractional zeros).
pub fn format_grains_as_xsl(grains: u64) -> String {
    let whole = grains / GRAINS_PER_XSL;
    let frac = grains % GRAINS_PER_XSL;
    if frac == 0 {
        whole.to_string()
    } else {
        let frac_str = format!("{frac:08}");
        let trimmed = frac_str.trim_end_matches('0');
        format!("{whole}.{trimmed}")
    }
}

/// Compute implied satoshis per 1 XSL (`total_sats / xsl_amount`).
pub fn sats_per_xsl(total_sats: u64, xsl_amount: u64) -> Option<f64> {
    if total_sats == 0 || xsl_amount == 0 {
        return None;
    }
    let rate = total_sats as f64 / xsl_amount as f64;
    if rate.is_finite() && rate > 0.0 {
        Some(rate)
    } else {
        None
    }
}

/// Compute implied XSL per 1 BTC (`(xsl_amount * 1e8) / total_sats`).
pub fn xsl_per_btc(total_sats: u64, xsl_amount: u64) -> Option<f64> {
    if total_sats == 0 || xsl_amount == 0 {
        return None;
    }
    let rate = (xsl_amount as f64 * 100_000_000.0) / total_sats as f64;
    if rate.is_finite() && rate > 0.0 {
        Some(rate)
    } else {
        None
    }
}

/// Compute implied USD per 1 XSL given `total_sats`, `xsl_amount`, and spot `btc_usd`.
pub fn usd_per_xsl(total_sats: u64, xsl_amount: u64, btc_usd: f64) -> Option<f64> {
    if !btc_usd.is_finite() || btc_usd <= 0.0 {
        return None;
    }
    let spx = sats_per_xsl(total_sats, xsl_amount)?;
    let usd = (spx / 100_000_000.0) * btc_usd;
    if usd.is_finite() && usd > 0.0 {
        Some(usd)
    } else {
        None
    }
}

/// Compute rounded total sats from whole-unit `xsl_amount` and `sats_per_xsl` rate.
pub fn total_sats_from_rate(xsl_amount: u64, rate_sats_per_xsl: f64) -> Option<u64> {
    if xsl_amount == 0 || !rate_sats_per_xsl.is_finite() || rate_sats_per_xsl <= 0.0 {
        return None;
    }
    let raw = (xsl_amount as f64) * rate_sats_per_xsl;
    if raw.is_finite() && raw >= 1.0 && raw <= (u64::MAX as f64) {
        Some(raw.round() as u64)
    } else {
        None
    }
}

/// Settlement items auto-detected from peer E2E NIP-44 trade chat messages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrupleChatHints {
    pub uris: Vec<ScruplePaymentUri>,
    pub addresses: Vec<ScrupleAddress>,
    pub txids: Vec<String>,
    /// True if any chat message contains an experimental `scashA...` Scruple eCash token.
    pub has_ecash_token: bool,
}

/// Scan peer NIP-44 chat messages on an `XSL` trade for Scruple payment URIs,
/// Bech32m/legacy addresses, transaction IDs, and experimental `scashA` tokens.
pub fn extract_scruple_chat_hints(messages: &[&str]) -> ScrupleChatHints {
    let mut hints = ScrupleChatHints::default();
    for msg in messages {
        for raw_tok in msg.split_whitespace() {
            let tok = raw_tok.trim_matches(|c: char| {
                matches!(c, ',' | ';' | ')' | '(' | '[' | ']' | '<' | '>' | '"' | '\'' | '.')
            });
            if tok.is_empty() {
                continue;
            }
            let stripped_tok = nostrblue_protocol::scruple_types::strip_token_uri_prefix(tok);
            if stripped_tok.starts_with("scashA") && stripped_tok.len() >= 16 {
                hints.has_ecash_token = true;
                continue;
            }
            if nostrblue_protocol::wallet_uri::strip_ascii_prefix_ci(tok, "scruple:").is_some()
                || nostrblue_protocol::wallet_uri::strip_ascii_prefix_ci(tok, "scruples:")
                    .is_some()
                || nostrblue_protocol::wallet_uri::strip_ascii_prefix_ci(tok, "xsl:").is_some()
            {
                if let Ok(uri) = parse_payment_uri(tok) {
                    if !hints
                        .addresses
                        .iter()
                        .any(|a| a.addr_hash_hex == uri.address.addr_hash_hex)
                    {
                        hints.addresses.push(uri.address.clone());
                    }
                    if !hints.uris.contains(&uri) {
                        hints.uris.push(uri);
                    }
                }
                continue;
            }
            // Explorer tx URL: https://.../tx/<64-hex>
            if let Some(pos) = tok.find("/tx/") {
                let candidate = tok[pos + 4..].split(['?', '#', '/']).next().unwrap_or("");
                if let Ok(txid) = validate_scruple_txid(candidate)
                    && !hints.txids.contains(&txid)
                {
                    hints.txids.push(txid);
                }
                continue;
            }
            // Prefixed txid tokens like `txid:<64-hex>` or `tx:<64-hex>`
            if let Some((prefix, rest)) = tok.split_once(':')
                && (prefix.eq_ignore_ascii_case("txid") || prefix.eq_ignore_ascii_case("tx"))
            {
                if let Ok(txid) = validate_scruple_txid(rest)
                    && !hints.txids.contains(&txid)
                {
                    hints.txids.push(txid);
                }
                continue;
            }
            // Skip observer shared keys so they are never mistaken for txids.
            if tok
                .to_ascii_lowercase()
                .starts_with(crate::observer::LEGACY_OBSERVER_KEY_PREFIX)
            {
                continue;
            }
            // Checksummed Bech32m Scruple address (`xsl1p...`, `xsl1z...`, `txsl1...`, `dxsl1...`).
            let lower = tok.to_ascii_lowercase();
            if lower.starts_with("xsl1")
                || lower.starts_with("txsl1")
                || lower.starts_with("dxsl1")
            {
                if let Ok(addr) = ScrupleAddress::parse(tok)
                    && !hints
                        .addresses
                        .iter()
                        .any(|a| a.addr_hash_hex == addr.addr_hash_hex)
                {
                    hints.addresses.push(addr);
                }
                continue;
            }
            // Standalone 64-hex token (txid) — exclude if message explicitly carries an observer key.
            if tok.len() == 64
                && !crate::observer::message_contains_observer_key(msg)
                && let Ok(txid) = validate_scruple_txid(tok)
                && !hints.txids.contains(&txid)
            {
                hints.txids.push(txid);
            }
        }
    }
    hints
}

fn decode_32byte_hex(hex_str: &str, label: &str) -> Result<[u8; 32], String> {
    if hex_str.len() != 64 || !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{label} must be exactly 64 hexadecimal characters."));
    }
    let bytes = hex::decode(hex_str).map_err(|e| format!("Invalid {label} hex: {e}"))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| format!("{label} must decode to 32 bytes."))?;
    Ok(arr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bech32m_v1_v2_and_legacy_roundtrip_and_checksum() {
        let hash = [0x42u8; 32];
        let v1_main =
            ScrupleAddress::from_hash_bytes(ScrupleNetwork::Mainnet, ScrupleAddressKind::SingleKeyV1, &hash)
                .unwrap();
        assert!(v1_main.bech32m.starts_with("xsl1p"));
        let parsed_v1 = ScrupleAddress::parse(&v1_main.bech32m).unwrap();
        assert_eq!(parsed_v1.network, ScrupleNetwork::Mainnet);
        assert_eq!(parsed_v1.kind, ScrupleAddressKind::SingleKeyV1);
        assert_eq!(parsed_v1.addr_hash_hex, hex::encode(hash));
        assert!(!parsed_v1.is_legacy);

        // Witness version 2 multisig on testnet (`txsl1z...`)
        let v2_test =
            ScrupleAddress::from_hash_bytes(ScrupleNetwork::Testnet, ScrupleAddressKind::MultisigV2, &hash)
                .unwrap();
        assert!(v2_test.bech32m.starts_with("txsl1z"));
        let parsed_v2 = ScrupleAddress::parse(&v2_test.bech32m).unwrap();
        assert_eq!(parsed_v2.network, ScrupleNetwork::Testnet);
        assert_eq!(parsed_v2.kind, ScrupleAddressKind::MultisigV2);

        // Corrupt last char => Bech32m checksum MUST fail
        let mut corrupted = v1_main.bech32m.clone();
        let last = corrupted.pop().unwrap();
        corrupted.push(if last == 'q' { 'p' } else { 'q' });
        assert!(ScrupleAddress::parse(&corrupted).is_err());

        // Network matching against daemon `lnd_networks`
        assert!(parsed_v1.matches_btc_network(&["mainnet".to_string()]));
        assert!(!parsed_v1.matches_btc_network(&["signet".to_string()]));
        assert!(parsed_v2.matches_btc_network(&["signet".to_string()]));
        assert!(!parsed_v2.matches_btc_network(&["mainnet".to_string()]));
    }

    #[test]
    fn rejects_legacy_hex_xsl1_and_xsl2_addresses_strictly() {
        let hash = [0x42u8; 32];
        let legacy_v1 = format!("xsl1:{}", hex::encode(hash));
        let legacy_v2 = format!("xsl2:{}", hex::encode(hash));
        let err1 = ScrupleAddress::parse(&legacy_v1).unwrap_err();
        let err2 = ScrupleAddress::parse(&legacy_v2).unwrap_err();
        assert!(err1.contains("Bech32m"), "expected Bech32m guidance, got {err1}");
        assert!(err2.contains("Bech32m"), "expected Bech32m guidance, got {err2}");

        // Also ensure chat hint extractor ignores legacy unchecksummed addresses.
        let hints = extract_scruple_chat_hints(&[&legacy_v1, &legacy_v2]);
        assert!(hints.addresses.is_empty());
    }

    #[test]
    fn payment_uri_and_exact_grains_math() {
        let addr = ScrupleAddress::from_hash_bytes(
            ScrupleNetwork::Mainnet,
            ScrupleAddressKind::SingleKeyV1,
            &[0x11u8; 32],
        )
        .unwrap();
        let uri_str = build_payment_uri(&addr, Some(10));
        assert!(uri_str.starts_with("scruple:xsl1p"));
        assert!(uri_str.ends_with("?amount=10"));

        let parsed = parse_payment_uri(&uri_str).unwrap();
        assert_eq!(parsed.address.addr_hash_hex, addr.addr_hash_hex);
        assert_eq!(parsed.amount_grains, Some(1_000_000_000));

        assert_eq!(xsl_to_grains(1), Some(100_000_000));
        assert_eq!(parse_xsl_decimal_to_grains("1.25").unwrap(), 125_000_000);
        assert_eq!(format_grains_as_xsl(100_000_000), "1");
        assert_eq!(format_grains_as_xsl(125_000_000), "1.25");
        assert_eq!(format_grains_as_xsl(5_000), "0.00005");

        assert_eq!(sats_per_xsl(500_000, 10), Some(50_000.0));
        assert_eq!(total_sats_from_rate(10, 50_000.0), Some(500_000));
        assert_eq!(xsl_per_btc(500_000, 10), Some(2000.0));
        let usd = usd_per_xsl(500_000, 10, 100_000.0).unwrap();
        assert!((usd - 50.0).abs() < 1e-6);
    }

    #[test]
    fn chat_hint_extractor_detects_uri_address_txid_and_ecash_warning() {
        let addr = ScrupleAddress::from_hash_bytes(
            ScrupleNetwork::Mainnet,
            ScrupleAddressKind::SingleKeyV1,
            &[0xaa; 32],
        )
        .unwrap();
        let uri = build_payment_uri(&addr, Some(5));
        let txid = "ab".repeat(32);
        let msg1 = format!("Please send XSL here: {uri}");
        let msg2 = format!("Paid! https://explorer.scruple.money/tx/{txid}");
        let msg3 = "Also tested scashAeyJ0b2tlbiI6dHJ1ZX0 on testnet";

        let hints = extract_scruple_chat_hints(&[&msg1, &msg2, msg3]);
        assert_eq!(hints.uris.len(), 1);
        assert_eq!(hints.addresses.len(), 1);
        assert_eq!(hints.txids, vec![txid]);
        assert!(hints.has_ecash_token);
    }

    #[test]
    fn parse_payment_uri_percent_decodes_memo_and_supports_case_insensitive_schemes() {
        let addr = ScrupleAddress::from_hash_bytes(
            ScrupleNetwork::Mainnet,
            ScrupleAddressKind::SingleKeyV1,
            &[0x22u8; 32],
        )
        .unwrap();

        let uri = format!(
            "ScRuPlE:{}?AMOUNT=3.25&MEMO=Coffee%20%26%20Tea%0D%0A",
            addr.bech32m
        );
        let parsed = parse_payment_uri(&uri).unwrap();
        assert_eq!(parsed.amount_grains, Some(325_000_000));
        assert_eq!(parsed.memo.as_deref(), Some("Coffee & Tea"));

        let label_uri = format!("XSL:{}?LABEL=Mostro+Order+%2342", addr.bech32m);
        let parsed_label = parse_payment_uri(&label_uri).unwrap();
        assert_eq!(parsed_label.memo.as_deref(), Some("Mostro Order #42"));

        let scruples_uri = format!(
            "scruples:{}?memo={}",
            addr.bech32m,
            "a".repeat(300)
        );
        let parsed_capped = parse_payment_uri(&scruples_uri).unwrap();
        assert_eq!(
            parsed_capped.memo.as_deref().map(str::len),
            Some(nostrblue_protocol::scruple_types::MAX_MEMO_LEN)
        );
    }
}
