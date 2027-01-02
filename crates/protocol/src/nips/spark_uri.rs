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
/// Mainnet uses `spark` (current standard) or `sp` (legacy). Test networks use
/// `sparkt`/`spt` (testnet), `sparks`/`sps` (signet), `sparkrt`/`sprt` (regtest),
/// and `sparkl`/`spl` (local).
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
    /// Bech32m Spark address or Spark invoice (`spark1…` / legacy `sp1…`, optionally via `spark:` URI).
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
    crate::wallet_uri::strip_ascii_prefix_ci(s, prefix)
}

/// Strip an optional `spark:` (or `spark://`) URI scheme prefix without silently
/// discarding `?query` or `#fragment` suffixes.
pub fn strip_spark_uri_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = strip_prefix_ascii_ci(trimmed, "spark:") {
        rest.strip_prefix("//").unwrap_or(rest).trim()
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

fn read_protobuf_varint(bytes: &[u8], pos: &mut usize) -> Option<u64> {
    let mut out = 0u64;
    let mut shift = 0u32;
    while *pos < bytes.len() && shift < 64 {
        let byte = bytes[*pos];
        *pos += 1;
        let low = u64::from(byte & 0x7f);
        if shift == 63 && low > 1 {
            return None;
        }
        out |= low << shift;
        if (byte & 0x80) == 0 {
            return Some(out);
        }
        shift += 7;
    }
    None
}

/// Validate that `payload` is a structurally valid `ProtoSparkAddress` protobuf:
/// - Field 1 (`identity_public_key`, tag `0x0a`): required 33-byte compressed secp256k1 pubkey (`0x02`/`0x03`)
/// - Field 2 (`spark_invoice_fields`, tag `0x12`): optional length-delimited message
/// - Field 3 (`signature`, tag `0x1a`): optional 64-byte Schnorr signature
///
/// Rejects BIP-352 Silent Payment addresses (`sp1qq...`), whose 5-bit version `0`
/// decodes to 66 naive bytes starting with `0x00` and invalid protobuf structure.
fn validate_proto_spark_address(payload: &[u8]) -> Result<(), String> {
    // Minimum valid ProtoSparkAddress: tag 0x0a + len 0x21 + 33-byte compressed pubkey = 35 bytes.
    if payload.len() < 35 {
        return Err("Spark Bech32m payload too short".to_string());
    }
    if !matches!(payload[0], 0x0a | 0x12 | 0x1a) {
        return Err(
            "Invalid Spark address payload (not a valid ProtoSparkAddress; BIP-352 Silent Payment addresses are not Spark addresses)"
                .to_string(),
        );
    }

    let mut pos = 0usize;
    let mut has_identity_pubkey = false;

    while pos < payload.len() {
        let tag = read_protobuf_varint(payload, &mut pos)
            .ok_or_else(|| "Malformed Spark address protobuf tag".to_string())?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u8;
        if field_num == 0 {
            return Err("Invalid Spark address protobuf field number 0".to_string());
        }

        match wire_type {
            0 => {
                // Fields 1..=3 in ProtoSparkAddress are strictly length-delimited (wire type 2).
                if field_num <= 3 {
                    return Err("Unexpected varint wire type in Spark address".to_string());
                }
                read_protobuf_varint(payload, &mut pos)
                    .ok_or_else(|| "Truncated Spark address protobuf varint".to_string())?;
            }
            1 => {
                if field_num <= 3 {
                    return Err("Unexpected 64-bit wire type in Spark address".to_string());
                }
                pos = pos
                    .checked_add(8)
                    .filter(|&end| end <= payload.len())
                    .ok_or_else(|| "Truncated Spark address protobuf 64-bit field".to_string())?;
            }
            2 => {
                let len_u64 = read_protobuf_varint(payload, &mut pos)
                    .ok_or_else(|| "Malformed Spark address protobuf length".to_string())?;
                let len = usize::try_from(len_u64)
                    .map_err(|_| "Spark address protobuf length overflow".to_string())?;
                let end = pos
                    .checked_add(len)
                    .filter(|&end| end <= payload.len())
                    .ok_or_else(|| "Truncated Spark address protobuf field".to_string())?;
                let value = &payload[pos..end];
                pos = end;

                match field_num {
                    1 => {
                        if value.len() != 33 || !matches!(value[0], 0x02 | 0x03) {
                            return Err(
                                "Invalid Spark identity_public_key (expected 33-byte compressed pubkey)"
                                    .to_string(),
                            );
                        }
                        has_identity_pubkey = true;
                    }
                    3 if !value.is_empty() && value.len() != 64 => {
                        return Err(
                            "Invalid Spark invoice signature length (expected 64 bytes)"
                                .to_string(),
                        );
                    }
                    _ => {}
                }
            }
            5 => {
                if field_num <= 3 {
                    return Err("Unexpected 32-bit wire type in Spark address".to_string());
                }
                pos = pos
                    .checked_add(4)
                    .filter(|&end| end <= payload.len())
                    .ok_or_else(|| "Truncated Spark address protobuf 32-bit field".to_string())?;
            }
            _ => {
                return Err("Unsupported protobuf wire type in Spark address".to_string());
            }
        }
    }

    if !has_identity_pubkey {
        return Err("Spark address protobuf missing identity_public_key".to_string());
    }
    Ok(())
}

/// Validate a Bech32m Spark address or Spark invoice string (with or without `spark:` prefix),
/// optionally restricting to a specific [`SparkNetworkKind`].
///
/// Rejects `?query` and `#fragment` smuggling (never silently stripping query parameters),
/// enforces Bech32m 5-to-8-bit padding rules, and validates the decoded `ProtoSparkAddress`
/// protobuf wire layout so BIP-352 Silent Payment addresses (`sp1qq…`) are strictly rejected.
pub fn validate_spark_bech32m_for_network(
    raw: &str,
    allowed_network: Option<SparkNetworkKind>,
) -> Result<(SparkNetworkKind, String), String> {
    let candidate = strip_spark_uri_prefix(raw);
    if candidate.is_empty() {
        return Err("Empty Spark address or invoice".to_string());
    }
    if candidate.contains('?') || candidate.contains('#') {
        return Err(
            "spark: URI query parameters and #fragments are not supported".to_string(),
        );
    }
    let checked = CheckedHrpstring::new::<Bech32m>(candidate)
        .map_err(|e| format!("Invalid Spark Bech32m encoding: {e}"))?;
    let hrp_val = checked.hrp();
    let hrp = hrp_val.as_str();
    let Some(network) = classify_spark_hrp(hrp) else {
        return Err(format!("Unrecognized Spark address prefix '{hrp}'"));
    };
    if let Some(expected) = allowed_network
        && network != expected
    {
        return Err(format!(
            "Unsupported Spark network '{hrp}' (expected {expected:?})"
        ));
    }

    // Enforce canonical 5-bit-to-8-bit Bech32m zero-padding (rejects non-byte-aligned
    // encodings such as 107-char BIP-352 v0 payloads which leave 7 trailing bits).
    let fes: Vec<bech32::Fe32> = checked.fe32_iter().collect();
    if fes.is_empty() {
        return Err("Spark Bech32m payload is empty".to_string());
    }
    let rem_bits = (fes.len() * 5) % 8;
    if rem_bits >= 5 {
        return Err("Invalid Spark Bech32m padding length".to_string());
    }
    if rem_bits > 0 {
        let last = fes.last().map(|f| f.to_u8()).unwrap_or(0);
        let pad_mask = (1u8 << rem_bits) - 1;
        if (last & pad_mask) != 0 {
            return Err("Non-zero Spark Bech32m padding bits".to_string());
        }
    }

    let payload: Vec<u8> = checked.byte_iter().collect();
    validate_proto_spark_address(&payload)?;
    Ok((network, candidate.to_ascii_lowercase()))
}

/// Validate a **mainnet** Bech32m Spark address or Spark invoice string (default).
///
/// Rejects testnet/signet/regtest/local HRPs (`spt`/`sparkt`, `sps`/`sparks`,
/// `sprt`/`sparkrt`, `spl`/`sparkl`), query strings, fragments, and BIP-352
/// Silent Payment addresses (`sp1qq…`).
pub fn validate_spark_bech32m(raw: &str) -> Result<(SparkNetworkKind, String), String> {
    validate_spark_bech32m_for_network(raw, Some(SparkNetworkKind::Mainnet))
}

/// Validate a BOLT11 Lightning invoice using strict Bech32 checksum, HRP network/amount
/// grammar, minimum data length, and query/fragment rejection.
///
/// Defaults to Bitcoin mainnet (`lnbc…`) unless `allow_non_mainnet` is explicitly `true`.
pub fn is_valid_bolt11_invoice(raw: &str, allow_non_mainnet: bool) -> bool {
    use bech32::primitives::checksum::{Checksum, Engine};
    use bech32::primitives::decode::UncheckedHrpstring;
    use bech32::{Bech32, Fe32};

    if raw.is_empty()
        || raw
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'?' || b == b'#')
    {
        return false;
    }
    let Ok(unchecked) = UncheckedHrpstring::new(raw) else {
        return false;
    };
    let hrp = unchecked.hrp().as_str().to_ascii_lowercase();
    let amount_part = if let Some(rest) = hrp.strip_prefix("lnbcrt") {
        if !allow_non_mainnet {
            return false;
        }
        rest
    } else if let Some(rest) = hrp.strip_prefix("lntbs") {
        if !allow_non_mainnet {
            return false;
        }
        rest
    } else if let Some(rest) = hrp.strip_prefix("lntb") {
        if !allow_non_mainnet {
            return false;
        }
        rest
    } else if let Some(rest) = hrp.strip_prefix("lnbc") {
        rest
    } else {
        return false;
    };
    if !amount_part.is_empty() {
        let digits = match amount_part.as_bytes().last() {
            Some(b'm' | b'u' | b'n' | b'p') => &amount_part[..amount_part.len() - 1],
            _ => amount_part,
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    let data_ascii = unchecked.data_part_ascii();
    // Minimum BOLT11 data part: 7-char timestamp (35 bits) + 104-char 65-byte signature
    // (520 bits) + 6-char Bech32 checksum = 117 chars. Using `Engine<Bech32>` directly
    // avoids BIP-173's 1023-char cap so long invoices with route hints still verify.
    if data_ascii.len() < 111 + Bech32::CHECKSUM_LENGTH {
        return false;
    }
    let mut eng = Engine::<Bech32>::new();
    eng.input_hrp(unchecked.hrp());
    for &b in data_ascii {
        let Ok(fe) = Fe32::from_char(b as char) else {
            return false;
        };
        eng.input_fe(fe);
    }
    *eng.residue() == Bech32::TARGET_RESIDUE
}

/// Validate a Bech32-encoded LNURL (`lnurl1…`) string, verifying its Bech32 checksum,
/// HTTPS / `.onion` scheme, absence of embedded credentials, and public host (`is_public_host`).
pub fn is_valid_lnurl(raw: &str) -> bool {
    if raw.is_empty()
        || raw
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'?' || b == b'#')
    {
        return false;
    }
    let Ok(checked) = CheckedHrpstring::new::<bech32::Bech32>(raw) else {
        return false;
    };
    if !checked.hrp().as_str().eq_ignore_ascii_case("lnurl") {
        return false;
    }
    let bytes: Vec<u8> = checked.byte_iter().collect();
    let Ok(url_str) = std::str::from_utf8(&bytes) else {
        return false;
    };
    let Ok(parsed) = url::Url::parse(url_str) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let host = parsed.host_str().unwrap_or("");
    let is_onion = host.len() > ".onion".len() && host.ends_with(".onion");
    let valid_scheme = parsed.scheme() == "https" || (parsed.scheme() == "http" && is_onion);
    valid_scheme && crate::validation::is_public_host(&parsed)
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

/// Strict validation of a Lightning Address (`local@domain`):
/// rejects IP literals, RFC 1918/loopback/link-local/CGNAT hosts, `.localhost`/`.local`/
/// `.internal`/`.lan`/`.arpa` domains, numeric-only TLDs, query/fragment smuggling, and
/// malformed DNS labels.
pub fn is_valid_lightning_address(raw: &str) -> bool {
    let trimmed = strip_lightning_uri_prefix(raw);
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'?' || b == b'#')
    {
        return false;
    }
    let Some((user, domain)) = trimmed.split_once('@') else {
        return false;
    };
    if domain.contains('@') || user.is_empty() || user.len() > 64 || domain.len() < 3 {
        return false;
    }
    let user_ok = user
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'));
    if !user_ok {
        return false;
    }
    let Ok(clean_domain) = crate::validation::validate_public_domain(domain) else {
        return false;
    };
    if clean_domain == "arpa" || clean_domain.ends_with(".arpa") {
        return false;
    }
    let labels: Vec<&str> = clean_domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let labels_ok = labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    let tld_ok = labels
        .last()
        .is_some_and(|tld| tld.len() >= 2 && tld.bytes().any(|b| b.is_ascii_alphabetic()));
    labels_ok && tld_ok
}

/// Strict pure-Rust validator for a bare Bitcoin mainnet on-chain address:
/// - P2PKH (`1...`) / P2SH (`3...`): full Base58Check (25 bytes, version `0x00`/`0x05`, SHA256d checksum)
/// - SegWit v0 (`bc1q...`, Bech32, 20 or 32 byte program) / v1..=16 (`bc1p...`, Bech32m, 2..=40 byte program)
pub fn is_valid_mainnet_btc_address(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.len() > 90 || s.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return false;
    }
    if s.starts_with("bc1") || s.starts_with("BC1") {
        // BIP-173/350 forbid mixed case; `bech32::segwit::decode` enforces checksum + program bounds.
        let has_lower = s.bytes().any(|b| b.is_ascii_lowercase());
        let has_upper = s.bytes().any(|b| b.is_ascii_uppercase());
        if has_lower && has_upper {
            return false;
        }
        return match bech32::segwit::decode(s) {
            Ok((hrp, version, program)) => {
                if !hrp.as_str().eq_ignore_ascii_case("bc") {
                    return false;
                }
                if version.to_u8() == 0 {
                    matches!(program.len(), 20 | 32)
                } else {
                    (2..=40).contains(&program.len())
                }
            }
            Err(_) => false,
        };
    }
    if s.starts_with('1') || s.starts_with('3') {
        const ALPHABET: &[u8; 58] =
            b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
        let zeros = s.bytes().take_while(|&b| b == b'1').count();
        let mut digits: Vec<u8> = Vec::with_capacity(s.len());
        for ch in s.bytes() {
            let Some(val) = ALPHABET.iter().position(|&b| b == ch) else {
                return false;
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
        if decoded.len() != 25 {
            return false;
        }
        if !matches!(decoded[0], 0x00 | 0x05) {
            return false;
        }
        let (payload, checksum) = decoded.split_at(21);
        use sha2::{Digest, Sha256};
        let h1 = Sha256::digest(payload);
        let h2 = Sha256::digest(h1);
        return checksum == &h2[..4];
    }
    false
}

/// Classify a pasted string or locally scanned QR code for the Spark wallet
/// (defaults strictly to Bitcoin mainnet for Spark addresses and BOLT11 invoices).
pub fn classify_spark_input(raw: &str) -> Result<ParsedSparkInput, String> {
    classify_spark_input_for_network(raw, false)
}

/// Classify a pasted string or locally scanned QR code for the Spark wallet,
/// optionally allowing non-mainnet Spark HRPs and BOLT11 prefixes when `allow_non_mainnet` is true.
pub fn classify_spark_input_for_network(
    raw: &str,
    allow_non_mainnet: bool,
) -> Result<ParsedSparkInput, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty payment input".to_string());
    }

    // 1. Spark Bech32m address or invoice (bare or `spark:` URI; never drops query params).
    let allowed_net = (!allow_non_mainnet).then_some(SparkNetworkKind::Mainnet);
    if let Ok((network, canonical)) = validate_spark_bech32m_for_network(trimmed, allowed_net) {
        return Ok(ParsedSparkInput::SparkBech32m {
            raw: canonical,
            network,
        });
    }
    if strip_prefix_ascii_ci(trimmed, "spark:").is_some() {
        return Err("Invalid or unsupported spark: URI".to_string());
    }

    // 2. Strip optional `lightning:` prefix for BOLT11 / LNURL / Lightning Address.
    let ln = strip_lightning_uri_prefix(trimmed);
    if is_valid_bolt11_invoice(ln, allow_non_mainnet) {
        return Ok(ParsedSparkInput::Bolt11Invoice {
            invoice: ln.to_string(),
        });
    }
    if is_valid_lnurl(ln) {
        return Ok(ParsedSparkInput::Lnurl {
            lnurl: ln.to_string(),
        });
    }
    if is_valid_lightning_address(ln) {
        return Ok(ParsedSparkInput::LightningAddress {
            address: ln.to_ascii_lowercase(),
        });
    }

    // 3. On-chain Bitcoin BIP-21/BIP-321 URI or strictly validated mainnet address
    //    (checked strictly against `trimmed`, never `lightning:`-stripped `ln`).
    if strip_prefix_ascii_ci(trimmed, "bitcoin:").is_some() {
        if crate::wallet_uri::parse_bip321_uri(trimmed).is_some() {
            return Ok(ParsedSparkInput::BitcoinOnchain {
                raw: trimmed.to_string(),
            });
        }
        return Err("Invalid Bitcoin BIP-21/BIP-321 payment URI".to_string());
    }
    if is_valid_mainnet_btc_address(trimmed) {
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
        let mut payload = Vec::with_capacity(35);
        payload.push(0x0a); // field 1 (identity_public_key), wire type 2
        payload.push(0x21); // length = 33
        payload.push(0x02); // compressed pubkey prefix
        payload.extend_from_slice(&[0x2au8; 32]);
        bech32::encode::<Bech32m>(Hrp::parse(hrp).unwrap(), &payload).unwrap()
    }

    fn sample_spark_invoice(hrp: &str) -> String {
        let mut payload = Vec::new();
        // Field 1: identity_public_key (33 bytes)
        payload.push(0x0a);
        payload.push(0x21);
        payload.push(0x03);
        payload.extend_from_slice(&[0x42u8; 32]);
        // Field 2: spark_invoice_fields (minimal nested bytes)
        payload.push(0x12);
        payload.push(0x04);
        payload.extend_from_slice(&[0x08, 0x01, 0x10, 0x00]);
        // Field 3: 64-byte Schnorr signature
        payload.push(0x1a);
        payload.push(0x40);
        payload.extend_from_slice(&[0x99u8; 64]);
        bech32::encode::<Bech32m>(Hrp::parse(hrp).unwrap(), &payload).unwrap()
    }

    #[test]
    fn validates_mainnet_and_regtest_spark_bech32m_addresses() {
        let current_main = sample_spark_addr("spark");
        assert!(current_main.starts_with("spark1p"));
        assert!(is_valid_mainnet_spark_address(&current_main));
        assert!(is_valid_mainnet_spark_address(&format!("spark:{current_main}")));
        assert_eq!(
            format_spark_uri(&current_main).unwrap(),
            format!("spark:{current_main}")
        );

        let legacy_main = sample_spark_addr("sp");
        assert!(legacy_main.starts_with("sp1p"));
        assert!(is_valid_mainnet_spark_address(&legacy_main));
        assert!(is_valid_mainnet_spark_address(&format!("spark:{legacy_main}")));

        let invoice = sample_spark_invoice("spark");
        assert!(is_valid_mainnet_spark_address(&invoice));

        let regtest = sample_spark_addr("sparkrt");
        assert!(!is_valid_mainnet_spark_address(&regtest));
        // Default `validate_spark_bech32m` is mainnet-only; explicit multi-network helper parses regtest.
        assert!(validate_spark_bech32m(&regtest).is_err());
        let (net, canonical) = validate_spark_bech32m_for_network(&regtest, None).unwrap();
        assert_eq!(net, SparkNetworkKind::Regtest);
        assert_eq!(canonical, regtest);

        let legacy_regtest = sample_spark_addr("sprt");
        assert!(validate_spark_bech32m(&legacy_regtest).is_err());
        assert_eq!(
            validate_spark_bech32m_for_network(&legacy_regtest, None)
                .unwrap()
                .0,
            SparkNetworkKind::Regtest
        );

        // Reject `spark:` URIs with query parameters or `#fragment` (no silent stripping!).
        assert!(validate_spark_bech32m(&format!("spark:{current_main}?amount=0.01")).is_err());
        assert!(validate_spark_bech32m(&format!("spark:{current_main}?req-foo=1")).is_err());
        assert!(validate_spark_bech32m(&format!("spark:{current_main}#frag")).is_err());
        assert!(classify_spark_input(&format!("spark:{current_main}?amount=0.01")).is_err());

        // Reject invalid HRP, too-short payload, non-protobuf garbage, or uncompressed pubkey
        let short = bech32::encode::<Bech32m>(Hrp::parse("spark").unwrap(), &[1u8; 8]).unwrap();
        assert!(validate_spark_bech32m(&short).is_err());
        let wrong_hrp = sample_spark_addr("bc");
        assert!(validate_spark_bech32m(&wrong_hrp).is_err());
        let garbage = bech32::encode::<Bech32m>(Hrp::parse("sp").unwrap(), &[0x2au8; 36]).unwrap();
        assert!(validate_spark_bech32m(&garbage).is_err());

        let mut bad_pubkey_prefix = vec![0x0a, 0x21, 0x04];
        bad_pubkey_prefix.extend_from_slice(&[0x11u8; 32]);
        let bad_pk_addr =
            bech32::encode::<Bech32m>(Hrp::parse("spark").unwrap(), &bad_pubkey_prefix).unwrap();
        assert!(validate_spark_bech32m(&bad_pk_addr).is_err());
    }

    #[test]
    fn rejects_bip352_silent_payment_addresses() {
        // Official BIP-352 mainnet Silent Payment test vector (sp1qq..., version=0 + 66 bytes).
        let bip352_official = "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv";
        assert!(validate_spark_bech32m(bip352_official).is_err());
        assert!(!is_valid_mainnet_spark_address(bip352_official));
        assert!(classify_spark_input(bip352_official).is_err());

        // Synthetic BIP-352 v0 payload encoded explicitly with 5-bit version 0 + 66-byte scan||spend keys.
        use bech32::{ByteIterExt, Fe32IterExt};
        let mut bip352_keys = Vec::with_capacity(66);
        bip352_keys.push(0x02);
        bip352_keys.extend_from_slice(&[0x11u8; 32]);
        bip352_keys.push(0x03);
        bip352_keys.extend_from_slice(&[0x22u8; 32]);
        let mut fes = vec![bech32::Fe32::Q]; // 5-bit version 0
        fes.extend(bip352_keys.into_iter().bytes_to_fes());
        let encoded_bip352: String = fes
            .into_iter()
            .with_checksum::<Bech32m>(&Hrp::parse("sp").unwrap())
            .chars()
            .collect();
        assert!(encoded_bip352.starts_with("sp1qq"));
        assert!(validate_spark_bech32m(&encoded_bip352).is_err());
        assert!(classify_spark_input(&encoded_bip352).is_err());

        // Also reject naive 66-byte zero-prefixed sp1 payload even when byte-aligned.
        let mut naive_sp = vec![0x00u8; 66];
        naive_sp[1] = 0x02;
        let naive_addr = bech32::encode::<Bech32m>(Hrp::parse("sp").unwrap(), &naive_sp).unwrap();
        assert!(validate_spark_bech32m(&naive_addr).is_err());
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

    fn sample_bolt11(hrp: &str) -> String {
        // 75 bytes -> 120 5-bit Bech32 data chars (>= 111 minimum BOLT11 timestamp + signature).
        bech32::encode::<bech32::Bech32>(Hrp::parse(hrp).unwrap(), &[0x11u8; 75]).unwrap()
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
        let valid_mainnet_b11 = sample_bolt11("lnbc100n");
        assert!(matches!(
            classify_spark_input(&format!("LIGHTNING:{valid_mainnet_b11}")).unwrap(),
            ParsedSparkInput::Bolt11Invoice { invoice } if invoice == valid_mainnet_b11
        ));
        assert!(matches!(
            classify_spark_input("alice@example.com").unwrap(),
            ParsedSparkInput::LightningAddress { address } if address == "alice@example.com"
        ));
        assert!(matches!(
            classify_spark_input("bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?amount=0.001")
                .unwrap(),
            ParsedSparkInput::BitcoinOnchain { .. }
        ));
        assert!(classify_spark_input("not-a-valid-payment").is_err());

        // Non-mainnet Spark & BOLT11 are rejected by default, allowed only via explicit opt-in.
        let testnet_spark = sample_spark_addr("sparkt");
        assert!(classify_spark_input(&testnet_spark).is_err());
        assert!(classify_spark_input_for_network(&testnet_spark, true).is_ok());
        for non_main_hrp in ["lntb100n", "lnbcrt100n", "lntbs100n"] {
            let inv = sample_bolt11(non_main_hrp);
            assert!(
                classify_spark_input(&inv).is_err(),
                "mainnet classifier must reject non-mainnet BOLT11 {non_main_hrp}"
            );
            assert!(classify_spark_input_for_network(&inv, true).is_ok());
        }

        // Bad BOLT11 checksum or query smuggling MUST be rejected.
        assert!(classify_spark_input("LIGHTNING:lnbc100n1p0test").is_err());
        assert!(classify_spark_input(&format!("lightning:{valid_mainnet_b11}?foo=bar")).is_err());

        // Private-IP / loopback / link-local / `.local` / `.localhost` / `.arpa` Lightning Addresses MUST be rejected.
        for bad_lnaddr in [
            "user@127.0.0.1",
            "user@10.0.0.1",
            "user@192.168.1.1",
            "user@169.254.169.254",
            "user@100.64.0.1",
            "user@[::1]",
            "user@foo.localhost",
            "user@box.local",
            "user@svc.internal",
            "user@x.home.arpa",
            "user@x.in-addr.arpa",
            "user@foo.123",
            "user@example.com?amount=1",
            "user@example.com#frag",
        ] {
            assert!(
                !is_valid_lightning_address(bad_lnaddr),
                "is_valid_lightning_address must reject {bad_lnaddr:?}"
            );
            assert!(classify_spark_input(bad_lnaddr).is_err());
        }
    }
}
