//! Pure-Rust Bitcoin Cash payment URI (`bitcoincash:`), CashAddr, WIF / gift-stamp QR
//! classifier, and block explorer URL helpers.
//!
//! Zero wallet signing or networking dependencies so every build flavor — including
//! Google Play AAB builds without `nostrblue-bch` — can safely parse and format BCH
//! payment URIs.

use std::fmt;

use sha2::{Digest, Sha256};
use url::form_urlencoded;
use zeroize::Zeroizing;

use crate::nips::bch_tips::{
    format_bch_number_plain, normalize_cashaddr, parse_bch_uri_amount, DEFAULT_BCH_EXPLORER_URL,
};

/// Result of classifying a pasted string or locally camera-scanned QR code.
#[derive(Clone, PartialEq, Eq)]
pub enum ParsedBchInput {
    /// BIP-21 Bitcoin Cash payment request (`bitcoincash:<payload>?amount=<bch>&message=<text>`)
    /// or bare mainnet CashAddr.
    PaymentRequest {
        address: String,
        amount_sats: Option<u64>,
        message: Option<String>,
        label: Option<String>,
    },
    /// Validated mainnet WIF private key (`5...` uncompressed or `K...`/`L...` compressed),
    /// either pasted directly or extracted locally from a physical gift-stamp QR URL's
    /// `stamp=<WIF>` query parameter (never navigated to, zero network fetches).
    ///
    /// Stored inside [`Zeroizing`] and redacted in [`fmt::Debug`] so private keys
    /// are scrubbed on drop and never appear in debug logs.
    WifPrivateKey {
        wif: Zeroizing<String>,
        compressed: bool,
        from_stamp_qr: bool,
    },
}

impl fmt::Debug for ParsedBchInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PaymentRequest {
                address,
                amount_sats,
                message,
                label,
            } => f
                .debug_struct("PaymentRequest")
                .field("address", address)
                .field("amount_sats", amount_sats)
                .field("message", message)
                .field("label", label)
                .finish(),
            Self::WifPrivateKey {
                compressed,
                from_stamp_qr,
                ..
            } => f
                .debug_struct("WifPrivateKey")
                .field("wif", &"<redacted>")
                .field("compressed", compressed)
                .field("from_stamp_qr", from_stamp_qr)
                .finish(),
        }
    }
}

const BASE58_ALPHABET: &[u8; 58] =
    b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// secp256k1 group order `n` (big-endian) for rejecting out-of-range WIF scalars.
const SECP256K1_N: [u8; 32] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    0xFE, 0xBA, 0xAE, 0xDC, 0xE6, 0xAF, 0x48, 0xA0, 0x3B, 0xBF, 0xD2, 0x5E, 0x8C, 0xD0, 0x36,
    0x41, 0x41,
];

/// Validate a mainnet Bitcoin / Bitcoin Cash WIF private key using pure-Rust Base58Check
/// (`SHA256d` 4-byte checksum, version byte `0x80`, valid secp256k1 scalar `1 <= k < n`).
///
/// Returns `Ok(compressed)` (`true` for 34-byte `0x80 || key || 0x01`, `false` for 33-byte `0x80 || key`).
pub fn validate_mainnet_wif(raw: &str) -> Result<bool, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("Invalid WIF length".to_string());
    }
    let decoded = Zeroizing::new(base58_decode(trimmed)?);
    if decoded.len() < 5 {
        return Err("WIF payload too short".to_string());
    }
    let (payload, checksum) = decoded.split_at(decoded.len() - 4);
    let h1 = Sha256::digest(payload);
    let h2 = Sha256::digest(h1);
    if checksum != &h2[..4] {
        return Err("WIF Base58Check checksum mismatch".to_string());
    }
    if payload[0] != 0x80 {
        return Err(format!(
            "Unsupported WIF version byte 0x{:02x} (mainnet 0x80 required)",
            payload[0]
        ));
    }
    let compressed = match payload.len() {
        33 => false,
        34 if payload[33] == 0x01 => true,
        _ => return Err("Invalid WIF payload structure".to_string()),
    };
    let secret = &payload[1..33];
    let is_zero = secret.iter().all(|&b| b == 0);
    if is_zero || secret >= SECP256K1_N.as_slice() {
        return Err("WIF private scalar is out of secp256k1 range".to_string());
    }
    Ok(compressed)
}

fn base58_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut zeros = 0usize;
    for b in input.bytes() {
        if b == b'1' {
            zeros += 1;
        } else {
            break;
        }
    }
    let mut digits: Vec<u8> = Vec::with_capacity(input.len());
    for ch in input.bytes() {
        let Some(val) = BASE58_ALPHABET.iter().position(|&b| b == ch) else {
            return Err("Invalid Base58 character".to_string());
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
    let mut out = Vec::with_capacity(zeros + digits.len());
    out.extend(std::iter::repeat_n(0u8, zeros));
    out.extend_from_slice(&digits);
    Ok(out)
}

/// Classify a pasted string or locally scanned QR code into a BCH payment request or WIF key.
pub fn parse_bch_input(raw: &str) -> Result<ParsedBchInput, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty Bitcoin Cash input".to_string());
    }

    // 1. Direct WIF private key (`5...`, `K...`, `L...`).
    if let Ok(compressed) = validate_mainnet_wif(trimmed) {
        return Ok(ParsedBchInput::WifPrivateKey {
            wif: Zeroizing::new(trimmed.to_string()),
            compressed,
            from_stamp_qr: false,
        });
    }

    // 2. Local-only extraction of `stamp=<WIF>` (or `wif=<WIF>`) from physical gift-stamp QR URLs.
    // Never performs network requests or navigates the browser.
    if let Ok(parsed_url) = url::Url::parse(trimmed)
        && matches!(parsed_url.scheme(), "https" | "http")
    {
        for (k, v) in parsed_url.query_pairs() {
            if matches!(k.as_ref(), "stamp" | "wif") {
                let candidate = v.trim();
                if let Ok(compressed) = validate_mainnet_wif(candidate) {
                    return Ok(ParsedBchInput::WifPrivateKey {
                        wif: Zeroizing::new(candidate.to_string()),
                        compressed,
                        from_stamp_qr: true,
                    });
                }
            }
        }
    }

    // 3. BIP-21 `bitcoincash:<payload>[?amount=<bch>&message=<text>&label=<text>]`
    // or bare CashAddr. Reject any `#fragment` rather than silently stripping it.
    if trimmed.contains('#') {
        return Err("Bitcoin Cash URI must not contain a #fragment".to_string());
    }
    let (addr_part, query_part) = match trimmed.split_once('?') {
        Some((a, q)) => (a.trim(), Some(q)),
        None => (trimmed, None),
    };

    let mut amount_sats: Option<u64> = None;
    let mut message: Option<String> = None;
    let mut saw_message = false;
    let mut label: Option<String> = None;
    let mut saw_label = false;
    let mut has_bip70_r = false;

    if let Some(q) = query_part {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            // BIP-21 MUST reject any unrecognized `req-*` mandatory parameter (case-insensitive).
            if key.starts_with("req-") {
                return Err(format!("Unsupported mandatory BIP-21 parameter: {k}"));
            }
            if key == "r" {
                has_bip70_r = true;
                continue;
            }
            match key.as_str() {
                "amount" => {
                    if amount_sats.is_some() {
                        return Err("Duplicate 'amount' parameter in Bitcoin Cash URI".to_string());
                    }
                    // Pass untrimmed `v` so URL `+` (decoded as space) or whitespace fails closed.
                    if v.is_empty() {
                        return Err("Empty 'amount' parameter in Bitcoin Cash URI".to_string());
                    }
                    let sats = parse_bch_uri_amount(&v)?;
                    amount_sats = Some(sats);
                }
                "message" | "memo" => {
                    if saw_message {
                        return Err(
                            "Duplicate 'message'/'memo' parameter in Bitcoin Cash URI".to_string(),
                        );
                    }
                    saw_message = true;
                    if !val.is_empty() {
                        message = Some(val.to_string());
                    }
                }
                "label" => {
                    if saw_label {
                        return Err("Duplicate 'label' parameter in Bitcoin Cash URI".to_string());
                    }
                    saw_label = true;
                    if !val.is_empty() {
                        label = Some(val.to_string());
                    }
                }
                _ => {}
            }
        }
    }

    if has_bip70_r {
        let lower_addr = addr_part.to_ascii_lowercase();
        if lower_addr.starts_with("bitcoincash:")
            || addr_part.is_empty()
            || normalize_cashaddr(addr_part).is_ok()
        {
            return Err(
                "BIP-70/JSON Payment Protocol URIs (r=...) are not supported".to_string(),
            );
        }
    }

    let address = normalize_cashaddr(addr_part).map_err(|e| e.to_string())?;

    Ok(ParsedBchInput::PaymentRequest {
        address,
        amount_sats,
        message,
        label,
    })
}

/// Format a canonical BIP-21 Bitcoin Cash payment URI:
/// `bitcoincash:<payload>[?amount=<bch>&message=<percent_encoded>]`.
///
/// Guarantees a single `bitcoincash:` prefix even when given a prefixed CashAddr.
pub fn format_bch_payment_uri(
    address: &str,
    amount_sats: Option<u64>,
    message: Option<&str>,
) -> Result<String, String> {
    let mut uri = normalize_cashaddr(address).map_err(|e| e.to_string())?;
    let mut params = form_urlencoded::Serializer::new(String::new());
    let mut has_params = false;
    if let Some(sats) = amount_sats.filter(|&s| s > 0) {
        params.append_pair("amount", &format_bch_number_plain(sats));
        has_params = true;
    }
    if let Some(m) = message.map(str::trim).filter(|s| !s.is_empty()) {
        params.append_pair("message", m);
        has_params = true;
    }
    if has_params {
        uri.push('?');
        uri.push_str(&params.finish());
    }
    Ok(uri)
}

/// Build a canonical Bitcoin Cash mainnet block explorer transaction URL.
pub fn explorer_tx_url(txid: &str) -> String {
    format!(
        "{}/tx/{}",
        DEFAULT_BCH_EXPLORER_URL.trim_end_matches('/'),
        txid.trim().to_ascii_lowercase()
    )
}

/// Build a canonical Bitcoin Cash mainnet block explorer address URL.
pub fn explorer_address_url(address: &str) -> String {
    let cleaned = normalize_cashaddr(address).unwrap_or_else(|_| address.trim().to_ascii_lowercase());
    format!(
        "{}/address/{}",
        DEFAULT_BCH_EXPLORER_URL.trim_end_matches('/'),
        cleaned
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_test_wif(secret: &[u8; 32], compressed: bool) -> String {
        let mut payload = Vec::with_capacity(34);
        payload.push(0x80);
        payload.extend_from_slice(secret);
        if compressed {
            payload.push(0x01);
        }
        let h1 = Sha256::digest(&payload);
        let h2 = Sha256::digest(h1);
        payload.extend_from_slice(&h2[..4]);

        let zeros = payload.iter().take_while(|&&b| b == 0).count();
        let mut num = payload.clone();
        let mut encoded = Vec::new();
        while !num.is_empty() {
            let mut rem = 0u32;
            let mut next = Vec::new();
            for &b in &num {
                let acc = (rem << 8) + u32::from(b);
                let q = acc / 58;
                rem = acc % 58;
                if !next.is_empty() || q > 0 {
                    next.push(q as u8);
                }
            }
            encoded.push(BASE58_ALPHABET[rem as usize]);
            num = next;
        }
        encoded.extend(std::iter::repeat_n(b'1', zeros));
        encoded.reverse();
        String::from_utf8(encoded).unwrap()
    }

    #[test]
    fn roundtrips_bip21_payment_uri_and_single_prefix() {
        let addr = "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";
        let uri = format_bch_payment_uri(addr, Some(125_000), Some("Coffee tip")).unwrap();
        assert!(uri.starts_with("bitcoincash:qqqq"));
        assert!(!uri.starts_with("bitcoincash:bitcoincash:"));
        assert!(uri.contains("amount=0.00125"));

        match parse_bch_input(&uri).unwrap() {
            ParsedBchInput::PaymentRequest {
                address,
                amount_sats,
                message,
                label,
            } => {
                assert_eq!(address, addr);
                assert_eq!(amount_sats, Some(125_000));
                assert_eq!(message.as_deref(), Some("Coffee tip"));
                assert_eq!(label, None);
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    #[test]
    fn classifies_compressed_uncompressed_and_stamp_qr_wifs() {
        let secret = [0x42u8; 32];
        let wif_c = encode_test_wif(&secret, true);
        let wif_u = encode_test_wif(&secret, false);
        assert!(wif_c.starts_with('K') || wif_c.starts_with('L'));
        assert!(wif_u.starts_with('5'));

        let parsed_c = parse_bch_input(&wif_c).unwrap();
        assert_eq!(
            parsed_c,
            ParsedBchInput::WifPrivateKey {
                wif: Zeroizing::new(wif_c.clone()),
                compressed: true,
                from_stamp_qr: false,
            }
        );
        assert!(
            !format!("{parsed_c:?}").contains(&wif_c),
            "Debug formatting must redact WIF private keys"
        );
        assert_eq!(
            parse_bch_input(&wif_u).unwrap(),
            ParsedBchInput::WifPrivateKey {
                wif: Zeroizing::new(wif_u.clone()),
                compressed: false,
                from_stamp_qr: false,
            }
        );

        let stamp_url = format!("https://stamps.example.cash/redeem?stamp={wif_c}&foo=bar");
        assert_eq!(
            parse_bch_input(&stamp_url).unwrap(),
            ParsedBchInput::WifPrivateKey {
                wif: Zeroizing::new(wif_c.clone()),
                compressed: true,
                from_stamp_qr: true,
            }
        );

        // Corrupt checksum rejected
        let mut bad_wif = wif_c.clone();
        let last = bad_wif.pop().unwrap();
        bad_wif.push(if last == '1' { '2' } else { '1' });
        assert!(validate_mainnet_wif(&bad_wif).is_err());

        // Zero scalar rejected
        let zero_wif = encode_test_wif(&[0u8; 32], true);
        assert!(validate_mainnet_wif(&zero_wif).is_err());
    }

    #[test]
    fn rejects_invalid_and_zero_amount_uris() {
        assert!(parse_bch_input("").is_err());
        assert!(parse_bch_input("bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603?amount=0").is_err());
        assert!(parse_bch_input("ecash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603").is_err());
        assert!(parse_bch_input("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4").is_err());
    }

    #[test]
    fn bip21_compliance_fragments_case_req_duplicate_amount_and_bip70() {
        let addr = "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";

        // `#fragment` MUST be rejected rather than silently stripped.
        let frag_uri = format!("{addr}?amount=0.01&message=Lunch#inv1");
        assert!(
            parse_bch_input(&frag_uri).is_err(),
            "#fragment must be rejected in bitcoincash: URI"
        );
        assert!(parse_bch_input(&format!("{addr}#frag")).is_err());

        // Strict BIP-21 amount= rejects commas (prevents 10x-100x locale-decimal overpayments),
        // signs, and unit suffixes.
        for bad_amt in ["0,01", "1,5", "1,000", "+0.01", "0.01BCH", ".", "+."] {
            assert!(
                parse_bch_input(&format!("{addr}?amount={bad_amt}")).is_err(),
                "bitcoincash: URI must reject amount={bad_amt:?}"
            );
        }

        // Duplicate `message`/`memo` and `label` parameters MUST be rejected.
        assert!(parse_bch_input(&format!("{addr}?message=One&message=Two")).is_err());
        assert!(parse_bch_input(&format!("{addr}?message=One&memo=Two")).is_err());
        assert!(parse_bch_input(&format!("{addr}?memo=One&MEMO=Two")).is_err());
        assert!(parse_bch_input(&format!("{addr}?label=A&LABEL=B")).is_err());

        // Case-insensitive query parameter keys.
        let upper_keys = format!("{addr}?AMOUNT=0.025&Message=Coffee&LABEL=Cafe");
        assert_eq!(
            parse_bch_input(&upper_keys).unwrap(),
            ParsedBchInput::PaymentRequest {
                address: addr.to_string(),
                amount_sats: Some(2_500_000),
                message: Some("Coffee".to_string()),
                label: Some("Cafe".to_string()),
            }
        );

        // Unknown mandatory `req-*` parameters MUST be rejected (case-insensitive).
        let err_req_lower = parse_bch_input(&format!("{addr}?req-expires=1700000000"))
            .expect_err("req-* must be rejected");
        assert!(err_req_lower.contains("mandatory BIP-21"));
        let err_req_upper = parse_bch_input(&format!("{addr}?REQ-TOKEN=1"))
            .expect_err("REQ-* must be rejected");
        assert!(err_req_upper.contains("mandatory BIP-21"));
        assert!(parse_bch_input(&format!("{addr}?req-empty=")).is_err());

        // Duplicate `amount=` parameters MUST be rejected (case-insensitive).
        let err_dup = parse_bch_input(&format!("{addr}?amount=0.01&AMOUNT=1.0"))
            .expect_err("duplicate amount must be rejected");
        assert!(err_dup.contains("Duplicate"));

        // Empty-digit amounts like `.` and `+.` MUST be rejected.
        assert!(parse_bch_input(&format!("{addr}?amount=.")).is_err());
        assert!(parse_bch_input(&format!("{addr}?amount=+.")).is_err());

        // BIP-70 / JSON Payment Protocol (`r=`) MUST fail with a clear unsupported error.
        let err_bip70_empty = parse_bch_input("bitcoincash:?r=https://merchant.example/pay")
            .expect_err("BIP-70 r= URI must be rejected");
        assert!(err_bip70_empty.contains("BIP-70"));
        let err_bip70_fallback = parse_bch_input(&format!("{addr}?r=https://merchant.example/pay"))
            .expect_err("BIP-70 r= URI with fallback must be rejected");
        assert!(err_bip70_fallback.contains("BIP-70"));
        let err_bip70_req = parse_bch_input(&format!("{addr}?req-r=https://merchant.example/pay"))
            .expect_err("req-r must be rejected");
        assert!(err_bip70_req.contains("mandatory BIP-21"));
    }
}
