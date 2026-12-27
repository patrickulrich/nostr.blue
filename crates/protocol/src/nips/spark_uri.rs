//! Pure-Rust Spark payment URI (`spark:`), Spark Bech32m address/invoice classifier,
//! Lightning Address username validator, and Bitcoin mempool explorer URL helpers.
//!
//! Zero wallet signing or networking dependencies so every build flavor — including
//! Google Play AAB builds without `nostrblue-spark` — can safely validate and format
//! Spark addresses, Lightning Addresses, and explorer URLs.

use bech32::primitives::decode::CheckedHrpstring;
use bech32::Bech32m;

/// Default Bitcoin mainnet block explorer for Spark L1 deposits & cooperative exits.
pub const DEFAULT_BTC_EXPLORER_URL: &str = "https://mempool.space";

/// Known Spark Bech32m HRPs.
///
/// Mainnet uses `sp` (compact) or `spark` (legacy/full). Test networks use
/// `spt`/`sparkt` (testnet), `sps`/`sparks` (signet), `sprt`/`sparkrt` (regtest),
/// and `spl`/`sparkl` (local).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SparkNetworkKind {
    Mainnet,
    Testnet,
    Signet,
    Regtest,
    Local,
}

/// High-level classification of a pasted string or camera-scanned QR payload
/// relevant to the Spark wallet transfer composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedSparkInput {
    /// Bech32m Spark address or Spark invoice (`sp1…` / `spark1…`, optionally via `spark:` URI).
    SparkBech32m {
        raw: String,
        network: SparkNetworkKind,
    },
    /// Standard BOLT11 Lightning invoice (`lnbc…`, `lntb…`, `lnbcrt…`, optionally via `lightning:` URI).
    Bolt11Invoice { invoice: String },
    /// Lightning Address (`user@domain`, optionally via `lightning:` URI).
    LightningAddress { address: String },
    /// LNURL string (`lnurl1…`, optionally via `lightning:` URI).
    Lnurl { lnurl: String },
    /// On-chain Bitcoin address or BIP-21 `bitcoin:` URI.
    BitcoinOnchain { raw: String },
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let (head, tail) = s.split_at(prefix.len());
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

/// Strip an optional `spark:` (or `spark://`) URI scheme prefix.
pub fn strip_spark_uri_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = strip_prefix_ascii_ci(trimmed, "spark:") {
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        rest.split('?').next().unwrap_or(rest).trim()
    } else {
        trimmed
    }
}

/// Strip an optional `lightning:` (or `lightning://`) URI scheme prefix.
pub fn strip_lightning_uri_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = strip_prefix_ascii_ci(trimmed, "lightning:") {
        rest.strip_prefix("//").unwrap_or(rest).trim()
    } else {
        trimmed
    }
}

/// Classify a Spark Bech32m HRP into its network, if recognized.
pub fn classify_spark_hrp(hrp: &str) -> Option<SparkNetworkKind> {
    match hrp.to_ascii_lowercase().as_str() {
        "sp" | "spark" => Some(SparkNetworkKind::Mainnet),
        "spt" | "sparkt" => Some(SparkNetworkKind::Testnet),
        "sps" | "sparks" => Some(SparkNetworkKind::Signet),
        "sprt" | "sparkrt" => Some(SparkNetworkKind::Regtest),
        "spl" | "sparkl" => Some(SparkNetworkKind::Local),
        _ => None,
    }
}

/// Validate a Bech32m Spark address or Spark invoice string (with or without `spark:` prefix).
///
/// Returns the detected [`SparkNetworkKind`] and canonical lowercase Bech32m payload.
pub fn validate_spark_bech32m(raw: &str) -> Result<(SparkNetworkKind, String), String> {
    let candidate = strip_spark_uri_prefix(raw);
    if candidate.is_empty() {
        return Err("Empty Spark address or invoice".to_string());
    }
    let checked = CheckedHrpstring::new::<Bech32m>(candidate)
        .map_err(|e| format!("Invalid Spark Bech32m encoding: {e}"))?;
    let hrp_val = checked.hrp();
    let hrp = hrp_val.as_str();
    let Some(network) = classify_spark_hrp(hrp) else {
        return Err(format!("Unrecognized Spark address prefix '{hrp}'"));
    };
    let payload: Vec<u8> = checked.byte_iter().collect();
    if payload.len() < 32 {
        return Err("Spark Bech32m payload too short".to_string());
    }
    Ok((network, candidate.to_ascii_lowercase()))
}

/// Returns `true` when `raw` is a valid mainnet Spark Bech32m address or invoice.
pub fn is_valid_mainnet_spark_address(raw: &str) -> bool {
    matches!(
        validate_spark_bech32m(raw),
        Ok((SparkNetworkKind::Mainnet, _))
    )
}

/// Format a `spark:` URI for external handoff (gated behind `external_payment_uris` in UI).
pub fn format_spark_uri(spark_address_or_invoice: &str) -> Result<String, String> {
    let (_, canonical) = validate_spark_bech32m(spark_address_or_invoice)?;
    Ok(format!("spark:{canonical}"))
}

/// Validate a hosted Lightning Address local-part username (before `@domain`).
///
/// Enforces ASCII lowercase letters, digits, `_`, `-`, `.`, length `1..=64`,
/// no leading/trailing punctuation, and no consecutive dots.
pub fn validate_lightning_address_username(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err("Username cannot be empty".to_string());
    }
    if trimmed.len() > 64 {
        return Err("Username must be at most 64 characters".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("Use only lowercase letters, numbers, '.', '_', or '-'".to_string());
    }
    let first = trimmed.as_bytes()[0];
    let last = trimmed.as_bytes()[trimmed.len() - 1];
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
        return Err("Username must start and end with a letter or number".to_string());
    }
    if trimmed.contains("..") {
        return Err("Username cannot contain consecutive dots".to_string());
    }
    Ok(trimmed)
}

/// Basic syntactic validation of a Lightning Address (`local@domain`).
pub fn is_valid_lightning_address(raw: &str) -> bool {
    let trimmed = strip_lightning_uri_prefix(raw);
    let Some((user, domain)) = trimmed.split_once('@') else {
        return false;
    };
    if domain.contains('@') || user.is_empty() || domain.len() < 3 || !domain.contains('.') {
        return false;
    }
    let user_ok = user.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+')
    });
    let domain_ok = domain
        .split('.')
        .all(|label| !label.is_empty() && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    user_ok && domain_ok
}

/// Classify a pasted string or locally scanned QR code for the Spark wallet.
pub fn classify_spark_input(raw: &str) -> Result<ParsedSparkInput, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty payment input".to_string());
    }

    // 1. Spark Bech32m address or invoice (bare or `spark:` URI).
    if let Ok((network, canonical)) = validate_spark_bech32m(trimmed) {
        return Ok(ParsedSparkInput::SparkBech32m {
            raw: canonical,
            network,
        });
    }

    // 2. Strip optional `lightning:` prefix for BOLT11 / LNURL / Lightning Address.
    let ln = strip_lightning_uri_prefix(trimmed);
    let ln_lower = ln.to_ascii_lowercase();
    if ln_lower.starts_with("lnbc")
        || ln_lower.starts_with("lntb")
        || ln_lower.starts_with("lnbcrt")
        || ln_lower.starts_with("lntbs")
    {
        return Ok(ParsedSparkInput::Bolt11Invoice {
            invoice: ln.to_string(),
        });
    }
    if ln_lower.starts_with("lnurl1") {
        return Ok(ParsedSparkInput::Lnurl {
            lnurl: ln.to_string(),
        });
    }
    if is_valid_lightning_address(ln) {
        return Ok(ParsedSparkInput::LightningAddress {
            address: ln.to_ascii_lowercase(),
        });
    }

    // 3. On-chain Bitcoin BIP-21 URI or bare Bech32/Base58 mainnet address.
    if strip_prefix_ascii_ci(trimmed, "bitcoin:").is_some()
        || ln_lower.starts_with("bc1")
        || trimmed.starts_with('1')
        || trimmed.starts_with('3')
    {
        return Ok(ParsedSparkInput::BitcoinOnchain {
            raw: trimmed.to_string(),
        });
    }

    Err("Unrecognized Lightning invoice, Lightning Address, Spark address, or Bitcoin address"
        .to_string())
}

/// Build a canonical Bitcoin mainnet block explorer transaction URL.
pub fn btc_explorer_tx_url(txid: &str) -> String {
    format!(
        "{}/tx/{}",
        DEFAULT_BTC_EXPLORER_URL.trim_end_matches('/'),
        txid.trim().to_ascii_lowercase()
    )
}

/// Build a canonical Bitcoin mainnet block explorer address URL.
pub fn btc_explorer_address_url(address: &str) -> String {
    format!(
        "{}/address/{}",
        DEFAULT_BTC_EXPLORER_URL.trim_end_matches('/'),
        address.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bech32::Hrp;

    fn sample_spark_addr(hrp: &str) -> String {
        let payload = [0x2au8; 36];
        bech32::encode::<Bech32m>(Hrp::parse(hrp).unwrap(), &payload).unwrap()
    }

    #[test]
    fn validates_mainnet_and_regtest_spark_bech32m_addresses() {
        let main = sample_spark_addr("sp");
        assert!(is_valid_mainnet_spark_address(&main));
        assert!(is_valid_mainnet_spark_address(&format!("spark:{main}")));
        assert_eq!(format_spark_uri(&main).unwrap(), format!("spark:{main}"));

        let regtest = sample_spark_addr("sprt");
        assert!(!is_valid_mainnet_spark_address(&regtest));
        let (net, canonical) = validate_spark_bech32m(&regtest).unwrap();
        assert_eq!(net, SparkNetworkKind::Regtest);
        assert_eq!(canonical, regtest);

        // Reject invalid HRP or too-short payload
        let short = bech32::encode::<Bech32m>(Hrp::parse("sp").unwrap(), &[1u8; 8]).unwrap();
        assert!(validate_spark_bech32m(&short).is_err());
        let wrong_hrp = sample_spark_addr("bc");
        assert!(validate_spark_bech32m(&wrong_hrp).is_err());
    }

    #[test]
    fn validates_lightning_address_usernames() {
        assert_eq!(
            validate_lightning_address_username("Satoshi_21").unwrap(),
            "satoshi_21"
        );
        assert_eq!(
            validate_lightning_address_username("alice.btc").unwrap(),
            "alice.btc"
        );
        assert!(validate_lightning_address_username("").is_err());
        assert!(validate_lightning_address_username("-alice").is_err());
        assert!(validate_lightning_address_username("alice.").is_err());
        assert!(validate_lightning_address_username("a..b").is_err());
        assert!(validate_lightning_address_username("alice@breez.tips").is_err());
    }

    #[test]
    fn classifies_spark_lightning_and_onchain_inputs() {
        let sp = sample_spark_addr("sp");
        assert!(matches!(
            classify_spark_input(&format!("spark:{sp}")).unwrap(),
            ParsedSparkInput::SparkBech32m {
                network: SparkNetworkKind::Mainnet,
                ..
            }
        ));
        assert!(matches!(
            classify_spark_input("LIGHTNING:lnbc100n1p0test").unwrap(),
            ParsedSparkInput::Bolt11Invoice { invoice } if invoice == "lnbc100n1p0test"
        ));
        assert!(matches!(
            classify_spark_input("alice@breez.tips").unwrap(),
            ParsedSparkInput::LightningAddress { address } if address == "alice@breez.tips"
        ));
        assert!(matches!(
            classify_spark_input("bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?amount=0.001")
                .unwrap(),
            ParsedSparkInput::BitcoinOnchain { .. }
        ));
        assert!(classify_spark_input("not-a-valid-payment").is_err());
    }
}
