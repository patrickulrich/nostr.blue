//! Pure-Rust Scruple payment URI (`scruple:`, `scruple-ecash:`), bearer token (`scashA...`),
//! L1 Bech32m address, and Block Explorer URL parser & formatter.
//!
//! Zero wallet cryptography or platform dependencies so every build variant (including
//! Google Play AAB builds without the Scruple wallet crates) can parse and inspect
//! Scruple URIs safely.

use url::form_urlencoded;

use crate::nips::scruple_multisig_qr::{classify_xslms_qr, MultisigQrKind};
use crate::nips::scruple_tips::{
    format_xsl_number, parse_scruple_l1_address, parse_xsl_uri_amount,
    DEFAULT_SCRUPLE_EXPLORER_URL,
};
use crate::scruple_types::{
    inspect_sub_seed_token_offline, strip_token_uri_prefix, truncate_utf8_bytes, MAX_MEMO_LEN,
    SUBSEED_TOKEN_PREFIX,
};

/// Result of classifying a scanned QR code, pasted string, or deep-link URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedScrupleInput {
    /// SIP-0002 bearer or P2PK eCash token (`scashA...` or `scash:scashA...`).
    EcashToken { raw_token: String },
    /// ScruplePay eCash checkout request (`scruple-ecash:<fed_id>?amount=<grains>&mint=<url>&memo=<text>`).
    EcashPaymentRequest {
        fed_id: String,
        amount_grains: Option<u64>,
        mint_url: Option<String>,
        memo: Option<String>,
    },
    /// Scruple L1 payment request (`scruple:<xsl1...>?amount=<xsl>&memo=<text>` or bare `xsl1...`).
    L1PaymentRequest {
        address: String,
        amount_grains: Option<u64>,
        memo: Option<String>,
    },
    /// Hosted ScruplePay checkout page URL (`https://<host>/i/<invoice_id>`).
    ScruplePayCheckoutUrl {
        origin: String,
        invoice_id: String,
        raw_url: String,
    },
    /// HTTPS or Tor `.onion` Scruple federation gateway URL.
    MintGatewayUrl { url: String },
}

/// Extended Scruple QR/paste classifier covering payment inputs, `xslms1:` multisig QR
/// payloads, and SIP-0003 `xslsubA...` sub-seed envelopes without altering [`ParsedScrupleInput`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedScrupleQrInput {
    /// Standard payment / checkout / mint URL input.
    Payment(ParsedScrupleInput),
    /// Scruple L1 multisig ceremony or cosign QR (`xslms1:{i,r,v,k,p,c,l}:...`).
    MultisigQr {
        raw_payload: String,
        kind: MultisigQrKind,
    },
    /// SIP-0003 portable sub-seed compartment envelope (`xslsubA...`, strictly validated offline).
    SubSeedToken {
        raw_token: String,
        subseed_index: u32,
        fingerprint_hex: String,
    },
}

/// Classify a Scruple QR code or pasted payload across `xslms1:` multisig messages,
/// SIP-0003 `xslsubA...` sub-seed tokens, and standard [`ParsedScrupleInput`] items.
pub fn parse_scruple_qr_input(raw: &str) -> Result<ParsedScrupleQrInput, String> {
    if raw.starts_with(SUBSEED_TOKEN_PREFIX) {
        let inspected = inspect_sub_seed_token_offline(raw)?;
        return Ok(ParsedScrupleQrInput::SubSeedToken {
            raw_token: raw.to_string(),
            subseed_index: inspected.subseed_index,
            fingerprint_hex: inspected.fingerprint_hex,
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty Scruple input".to_string());
    }
    if trimmed.starts_with(SUBSEED_TOKEN_PREFIX) {
        // SIP-0003 §3.4 strictly forbids surrounding whitespace; reject with an explicit hint.
        return Err(
            "SIP-0003 xslsubA... token contains leading or trailing whitespace; strip whitespace before importing."
                .to_string(),
        );
    }
    if let Some(kind) = classify_xslms_qr(trimmed) {
        return Ok(ParsedScrupleQrInput::MultisigQr {
            raw_payload: trimmed.to_string(),
            kind,
        });
    }
    parse_scruple_input(trimmed).map(ParsedScrupleQrInput::Payment)
}

fn is_64_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parse any Scruple QR code, pasted text, or URI into a structured [`ParsedScrupleInput`].
pub fn parse_scruple_input(raw: &str) -> Result<ParsedScrupleInput, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty Scruple input".to_string());
    }

    // 1. SIP-0002 bearer/P2PK/HTLC token (`scashA...`, `scash://`, `scruple://ecash/`, etc.).
    let stripped_scash = strip_token_uri_prefix(trimmed);
    if stripped_scash.starts_with("scashA") {
        return Ok(ParsedScrupleInput::EcashToken {
            raw_token: stripped_scash.to_string(),
        });
    }

    // 2. ScruplePay eCash request URI (`scruple-ecash:<fed_id>?amount=<grains>&mint=<url>&memo=<text>`).
    if let Some(rest) = strip_prefix_ascii_ci(trimmed, "scruple-ecash:") {
        return parse_ecash_payment_uri(rest);
    }

    // 3. Scruple L1 payment URI (`scruple:`, `scruples:`, or `xsl:` — never matching legacy `xsl1:`/`xsl2:`).
    if let Some(rest) = strip_prefix_ascii_ci(trimmed, "scruple:")
        .or_else(|| strip_prefix_ascii_ci(trimmed, "scruples:"))
        .or_else(|| strip_prefix_ascii_ci(trimmed, "xsl:"))
    {
        return parse_l1_payment_uri(rest);
    }

    // 4. Bare Bech32m Scruple L1 address (`xsl1p...` / `xsl1z...` mainnet only).
    if let Ok((hrp, _, _)) = parse_scruple_l1_address(trimmed) {
        if hrp != "xsl" {
            return Err(format!(
                "Unsupported Scruple network address '{hrp}' (mainnet xsl1... required)"
            ));
        }
        return Ok(ParsedScrupleInput::L1PaymentRequest {
            address: trimmed.to_ascii_lowercase(),
            amount_grains: None,
            memo: None,
        });
    }

    // 5. Hosted ScruplePay checkout URL (`https://<host>/i/<invoice_id>`) or federation gateway URL.
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("Scruple URLs must not contain embedded credentials".to_string());
        }
        if parsed.fragment().is_some() {
            return Err("Scruple URLs must not contain a #fragment".to_string());
        }
        let host = parsed.host_str().unwrap_or("");
        let is_onion = host.len() > ".onion".len() && host.ends_with(".onion");
        let valid_scheme = parsed.scheme() == "https" || (parsed.scheme() == "http" && is_onion);
        if valid_scheme && !host.is_empty() && crate::validation::is_public_host(&parsed) {
            if let Some(checkout) = parse_scruplepay_checkout_url(&parsed, trimmed) {
                return Ok(checkout);
            }
            return Ok(ParsedScrupleInput::MintGatewayUrl {
                url: trimmed.trim_end_matches('/').to_string(),
            });
        }
    }

    Err("Unrecognized Scruple token, payment URI, L1 address, or federation URL".to_string())
}

/// Recognize hosted ScruplePay invoice URLs (`https://<host>/i/<invoice_id>`),
/// returning `None` for root/other paths so mint gateway URLs continue to route cleanly.
fn parse_scruplepay_checkout_url(parsed: &url::Url, raw: &str) -> Option<ParsedScrupleInput> {
    let mut segs = parsed.path_segments()?.filter(|s| !s.is_empty());
    let first = segs.next()?;
    let inv_id = segs.next()?;
    if first != "i" || segs.next().is_some() {
        return None;
    }
    if inv_id.is_empty()
        || inv_id.len() > 128
        || !inv_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let host = parsed.host_str()?;
    let origin = match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    };
    Some(ParsedScrupleInput::ScruplePayCheckoutUrl {
        origin,
        invoice_id: inv_id.to_string(),
        raw_url: raw.trim().to_string(),
    })
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    crate::wallet_uri::strip_ascii_prefix_ci(s, prefix)
}

/// Parse URL query parameters (`application/x-www-form-urlencoded`, percent-decoding keys and values).
pub fn parse_scruple_uri_query_pairs(query: &str) -> Vec<(String, String)> {
    form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Sanitize a URI `memo` / `label` / `message` parameter: strip all control characters
/// (ASCII C0/DEL and Unicode control chars) and cap on a UTF-8 char boundary at [`MAX_MEMO_LEN`]
/// (256 bytes) so untrusted payment URIs can never overflow `TokenV1.memo` or inject control bytes.
pub fn sanitize_uri_memo(raw: &str) -> Option<String> {
    let stripped: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bounded = truncate_utf8_bytes(trimmed, MAX_MEMO_LEN);
    let final_trimmed = bounded.trim();
    if final_trimmed.is_empty() {
        None
    } else {
        Some(final_trimmed.to_string())
    }
}

fn parse_ecash_payment_uri(body: &str) -> Result<ParsedScrupleInput, String> {
    let body = body.strip_prefix("//").unwrap_or(body);
    if body.contains('#') {
        return Err("scruple-ecash URI must not contain a #fragment".to_string());
    }
    let (fed_part, query_part) = match body.split_once('?') {
        Some((f, q)) => (f.trim(), Some(q)),
        None => (body.trim(), None),
    };
    let fed_id = fed_part.to_ascii_lowercase();
    if !is_64_hex(&fed_id) {
        return Err("scruple-ecash URI must contain a 64-char hex federation_id".to_string());
    }

    let mut amount_grains: Option<u64> = None;
    let mut saw_amount = false;
    let mut mint_url: Option<String> = None;
    let mut saw_mint = false;
    let mut memo: Option<String> = None;
    let mut saw_memo = false;

    if let Some(q) = query_part {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key.starts_with("req-") {
                return Err(format!("Unsupported mandatory parameter in scruple-ecash URI: {k}"));
            }
            match key.as_str() {
                "amount" => {
                    if saw_amount {
                        return Err("Duplicate 'amount' parameter in scruple-ecash URI".to_string());
                    }
                    saw_amount = true;
                    // Use untrimmed `v` so URL `+` (decoded as space) or whitespace fails closed.
                    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(
                            "scruple-ecash amount must be an unsigned integer grain value"
                                .to_string(),
                        );
                    }
                    let g = v
                        .parse::<u64>()
                        .map_err(|_| "scruple-ecash amount overflow".to_string())?;
                    if g == 0 {
                        return Err("scruple-ecash amount must be greater than 0 grains".to_string());
                    }
                    amount_grains = Some(g);
                }
                "mint" => {
                    if saw_mint {
                        return Err("Duplicate 'mint' parameter in scruple-ecash URI".to_string());
                    }
                    saw_mint = true;
                    if val.is_empty() {
                        return Err("Empty 'mint' parameter in scruple-ecash URI".to_string());
                    }
                    let parsed = url::Url::parse(val)
                        .map_err(|_| "Invalid mint URL in scruple-ecash URI".to_string())?;
                    if !parsed.username().is_empty() || parsed.password().is_some() {
                        return Err(
                            "scruple-ecash mint URL must not contain embedded credentials"
                                .to_string(),
                        );
                    }
                    if parsed.fragment().is_some() {
                        return Err(
                            "scruple-ecash mint URL must not contain a #fragment".to_string(),
                        );
                    }
                    let host = parsed.host_str().unwrap_or("");
                    let is_onion = host.len() > ".onion".len() && host.ends_with(".onion");
                    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_onion) {
                        return Err("scruple-ecash mint URL must use https:// or .onion".to_string());
                    }
                    if !crate::validation::is_public_host(&parsed) {
                        return Err(
                            "scruple-ecash mint URL must target a public host".to_string(),
                        );
                    }
                    mint_url = Some(val.trim_end_matches('/').to_string());
                }
                "memo" | "message" | "label" => {
                    if saw_memo {
                        return Err(
                            "Duplicate 'memo'/'message'/'label' parameter in scruple-ecash URI"
                                .to_string(),
                        );
                    }
                    saw_memo = true;
                    memo = sanitize_uri_memo(&v);
                }
                _ => {}
            }
        }
    }

    Ok(ParsedScrupleInput::EcashPaymentRequest {
        fed_id,
        amount_grains,
        mint_url,
        memo,
    })
}

fn parse_l1_payment_uri(body: &str) -> Result<ParsedScrupleInput, String> {
    let body = body.strip_prefix("//").unwrap_or(body);
    if body.contains('#') {
        return Err("scruple: URI must not contain a #fragment".to_string());
    }
    let (addr_part, query_part) = match body.split_once('?') {
        Some((a, q)) => (a.trim(), Some(q)),
        None => (body.trim(), None),
    };
    let (hrp, _, _) = parse_scruple_l1_address(addr_part)?;
    if hrp != "xsl" {
        return Err(format!(
            "Unsupported Scruple network address '{hrp}' (mainnet xsl1... required)"
        ));
    }
    let address = addr_part.to_ascii_lowercase();

    let mut amount_grains: Option<u64> = None;
    let mut saw_amount = false;
    let mut memo: Option<String> = None;
    let mut saw_memo = false;

    if let Some(q) = query_part {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            let key = k.trim().to_ascii_lowercase();
            if key.starts_with("req-") {
                return Err(format!("Unsupported mandatory BIP-21 parameter: {k}"));
            }
            match key.as_str() {
                "amount" => {
                    if saw_amount {
                        return Err("Duplicate 'amount' parameter in scruple: URI".to_string());
                    }
                    saw_amount = true;
                    // Use untrimmed `v` so URL `+` (decoded as space) or whitespace fails closed.
                    if v.is_empty() {
                        return Err("Empty 'amount' parameter in scruple: URI".to_string());
                    }
                    let g = parse_xsl_uri_amount(&v)?;
                    amount_grains = Some(g);
                }
                "memo" | "message" | "label" => {
                    if saw_memo {
                        return Err(
                            "Duplicate 'memo'/'message'/'label' parameter in scruple: URI"
                                .to_string(),
                        );
                    }
                    saw_memo = true;
                    memo = sanitize_uri_memo(&v);
                }
                _ => {}
            }
        }
    }

    Ok(ParsedScrupleInput::L1PaymentRequest {
        address,
        amount_grains,
        memo,
    })
}

/// Format a canonical BIP-21-style Scruple L1 payment URI:
/// `scruple:<bech32m_addr>[?amount=<trimmed_xsl>&memo=<percent_encoded>]`.
pub fn format_l1_payment_uri(
    address: &str,
    amount_grains: Option<u64>,
    memo: Option<&str>,
) -> Result<String, String> {
    let trimmed = address.trim();
    let (hrp, _, _) = parse_scruple_l1_address(trimmed)?;
    if hrp != "xsl" {
        return Err(format!(
            "Unsupported Scruple network address '{hrp}' (mainnet xsl1... required)"
        ));
    }
    let mut uri = format!("scruple:{}", trimmed.to_ascii_lowercase());
    let mut params = form_urlencoded::Serializer::new(String::new());
    let mut has_params = false;
    if let Some(grains) = amount_grains.filter(|&g| g > 0) {
        let plain_xsl = format_xsl_number(grains).replace(',', "");
        params.append_pair("amount", &plain_xsl);
        has_params = true;
    }
    if let Some(m) = memo.map(str::trim).filter(|s| !s.is_empty()) {
        params.append_pair("memo", m);
        has_params = true;
    }
    if has_params {
        uri.push('?');
        uri.push_str(&params.finish());
    }
    Ok(uri)
}

/// Format a canonical ScruplePay eCash checkout request URI:
/// `scruple-ecash:<fed_id>[?amount=<grains>&mint=<url>&memo=<text>]`.
pub fn format_ecash_payment_uri(
    fed_id: &str,
    amount_grains: Option<u64>,
    mint_url: Option<&str>,
    memo: Option<&str>,
) -> Result<String, String> {
    let fid = fed_id.trim().to_ascii_lowercase();
    if !is_64_hex(&fid) {
        return Err("Federation ID must be 64 hex chars".to_string());
    }
    let mut uri = format!("scruple-ecash:{fid}");
    let mut params = form_urlencoded::Serializer::new(String::new());
    let mut has_params = false;
    if let Some(grains) = amount_grains.filter(|&g| g > 0) {
        params.append_pair("amount", &grains.to_string());
        has_params = true;
    }
    if let Some(url) = mint_url.map(str::trim).filter(|s| !s.is_empty()) {
        params.append_pair("mint", url.trim_end_matches('/'));
        has_params = true;
    }
    if let Some(m) = memo.map(str::trim).filter(|s| !s.is_empty()) {
        params.append_pair("memo", m);
        has_params = true;
    }
    if has_params {
        uri.push('?');
        uri.push_str(&params.finish());
    }
    Ok(uri)
}

/// Build a canonical Scruple mainnet block explorer transaction URL.
pub fn explorer_tx_url(txid: &str) -> String {
    format!(
        "{}/tx/{}",
        DEFAULT_SCRUPLE_EXPLORER_URL.trim_end_matches('/'),
        txid.trim().to_ascii_lowercase()
    )
}

/// Build a canonical Scruple mainnet block explorer address URL.
pub fn explorer_address_url(address: &str) -> String {
    format!(
        "{}/address/{}",
        DEFAULT_SCRUPLE_EXPLORER_URL.trim_end_matches('/'),
        address.trim().to_ascii_lowercase()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_mainnet_addr() -> String {
        bech32::segwit::encode(
            bech32::Hrp::parse("xsl").unwrap(),
            bech32::Fe32::P,
            &[0x42u8; 32],
        )
        .unwrap()
    }

    #[test]
    fn roundtrips_l1_payment_uri() {
        let addr = sample_mainnet_addr();
        let uri = format_l1_payment_uri(&addr, Some(125_000_000), Some("Coffee & croissant"))
            .unwrap();
        assert!(uri.starts_with(&format!("scruple:{addr}?")));
        assert!(uri.contains("amount=1.25"));
        match parse_scruple_input(&uri).unwrap() {
            ParsedScrupleInput::L1PaymentRequest {
                address,
                amount_grains,
                memo,
            } => {
                assert_eq!(address, addr);
                assert_eq!(amount_grains, Some(125_000_000));
                assert_eq!(memo.as_deref(), Some("Coffee & croissant"));
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    #[test]
    fn roundtrips_scruple_ecash_payment_uri() {
        let fed = "ab".repeat(32);
        let uri = format_ecash_payment_uri(
            &fed,
            Some(50_000),
            Some("https://scruple.grownostr.org/"),
            Some("order-42"),
        )
        .unwrap();
        match parse_scruple_input(&uri).unwrap() {
            ParsedScrupleInput::EcashPaymentRequest {
                fed_id,
                amount_grains,
                mint_url,
                memo,
            } => {
                assert_eq!(fed_id, fed);
                assert_eq!(amount_grains, Some(50_000));
                assert_eq!(mint_url.as_deref(), Some("https://scruple.grownostr.org"));
                assert_eq!(memo.as_deref(), Some("order-42"));
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    #[test]
    fn classifies_tokens_bare_addresses_and_mints_and_rejects_bad_inputs() {
        let addr = sample_mainnet_addr();
        assert!(matches!(
            parse_scruple_input("scash:scashAabc123").unwrap(),
            ParsedScrupleInput::EcashToken { raw_token } if raw_token == "scashAabc123"
        ));
        assert!(matches!(
            parse_scruple_input(&addr).unwrap(),
            ParsedScrupleInput::L1PaymentRequest { address, amount_grains: None, memo: None } if address == addr
        ));
        assert!(matches!(
            parse_scruple_input("https://scruple.grownostr.org/").unwrap(),
            ParsedScrupleInput::MintGatewayUrl { url } if url == "https://scruple.grownostr.org"
        ));

        // Reject malformed URIs, testnet addresses in mainnet URI, zero amounts, and http clearnet.
        assert!(parse_scruple_input("").is_err());
        assert!(parse_scruple_input("http://evil.example.com").is_err());
        assert!(parse_scruple_input(&format!("scruple:{addr}?amount=0")).is_err());
        assert!(parse_scruple_input("scruple-ecash:nothex?amount=5000").is_err());
        assert!(parse_scruple_input(&format!("scruple-ecash:{}?amount=0", "11".repeat(32))).is_err());
        let testnet = bech32::segwit::encode(
            bech32::Hrp::parse("txsl").unwrap(),
            bech32::Fe32::P,
            &[0x42u8; 32],
        )
        .unwrap();
        let devnet = bech32::segwit::encode(
            bech32::Hrp::parse("dxsl").unwrap(),
            bech32::Fe32::P,
            &[0x42u8; 32],
        )
        .unwrap();
        assert!(parse_scruple_input(&format!("scruple:{testnet}?amount=1")).is_err());
        assert!(parse_scruple_input(&testnet).is_err());
        assert!(parse_scruple_input(&devnet).is_err());
        assert!(format_l1_payment_uri(&testnet, Some(5_000), None).is_err());
        assert!(format_l1_payment_uri(&devnet, Some(5_000), None).is_err());
    }

    #[test]
    fn parses_scruplepay_hosted_checkout_url_distinct_from_mint_gateway() {
        match parse_scruple_input("https://pay.yourstore.com/i/inv_8f3a2c9e1d4b07a16e5c").unwrap() {
            ParsedScrupleInput::ScruplePayCheckoutUrl {
                origin,
                invoice_id,
                raw_url,
            } => {
                assert_eq!(origin, "https://pay.yourstore.com");
                assert_eq!(invoice_id, "inv_8f3a2c9e1d4b07a16e5c");
                assert_eq!(
                    raw_url,
                    "https://pay.yourstore.com/i/inv_8f3a2c9e1d4b07a16e5c"
                );
            }
            other => panic!("expected ScruplePayCheckoutUrl, got {other:?}"),
        }

        // Trailing slash & custom port still parse as checkout URL.
        match parse_scruple_input("https://pay.example.org:8443/i/inv-abc_123/").unwrap() {
            ParsedScrupleInput::ScruplePayCheckoutUrl {
                origin,
                invoice_id,
                ..
            } => {
                assert_eq!(origin, "https://pay.example.org:8443");
                assert_eq!(invoice_id, "inv-abc_123");
            }
            other => panic!("expected ScruplePayCheckoutUrl with port, got {other:?}"),
        }

        // Root federation URL MUST remain MintGatewayUrl.
        assert!(matches!(
            parse_scruple_input("https://scruple.grownostr.org/").unwrap(),
            ParsedScrupleInput::MintGatewayUrl { url } if url == "https://scruple.grownostr.org"
        ));

        // Embedded credentials MUST be rejected.
        assert!(parse_scruple_input("https://user:pass@pay.example.com/i/inv_123").is_err());
        assert!(
            parse_scruple_input(&format!(
                "scruple-ecash:{}?mint=https://user:pass@mint.example.com",
                "ab".repeat(32)
            ))
            .is_err()
        );
    }

    #[test]
    fn hardens_uri_prefixes_case_insensitive_params_control_chars_and_memo_cap() {
        let addr = sample_mainnet_addr();
        let fed = "cd".repeat(32);

        // Looping case-insensitive token URI prefixes (including scruple://ecash/, scruple:ecash:, SCASH://).
        for raw in [
            "scruple://ecash/scashAabc123",
            "SCRUPLE://ECASH/scashAabc123",
            "scruple:ecash:scashAabc123",
            "SCASH://scashAabc123",
            "scruple:scash:scashAabc123",
        ] {
            assert!(
                matches!(
                    parse_scruple_input(raw).unwrap(),
                    ParsedScrupleInput::EcashToken { raw_token } if raw_token == "scashAabc123"
                ),
                "expected EcashToken for {raw}"
            );
        }

        // L1 schemes: scruple:, scruples:, xsl: (case-insensitive) + uppercase query keys.
        for scheme in ["SCRUPLE:", "scruples:", "ScRuPlEs:", "xsl:", "XSL:"] {
            let uri = format!("{scheme}{addr}?AMOUNT=2.5&MEMO=Coffee%0D%0A%00Order");
            match parse_scruple_input(&uri).unwrap() {
                ParsedScrupleInput::L1PaymentRequest {
                    address,
                    amount_grains,
                    memo,
                } => {
                    assert_eq!(address, addr);
                    assert_eq!(amount_grains, Some(250_000_000));
                    assert_eq!(memo.as_deref(), Some("CoffeeOrder"));
                }
                other => panic!("unexpected parse result for {uri}: {other:?}"),
            }
        }

        // Legacy unchecksummed xsl1:/xsl2: MUST still be rejected.
        assert!(parse_scruple_input(&format!("xsl1:{}", "11".repeat(32))).is_err());
        assert!(parse_scruple_input(&format!("xsl2:{}", "22".repeat(32))).is_err());

        // eCash URI case-insensitive keys, control-char stripping, and 256-byte UTF-8 memo cap.
        let long_memo = "🦀".repeat(70); // 280 UTF-8 bytes
        let ecash_uri = format!(
            "SCRUPLE-ECASH:{fed}?AMOUNT=50000&MINT=https%3A%2F%2Fscruple.grownostr.org%2F&MEMO=%0A{long_memo}%07"
        );
        match parse_scruple_input(&ecash_uri).unwrap() {
            ParsedScrupleInput::EcashPaymentRequest {
                fed_id,
                amount_grains,
                mint_url,
                memo,
            } => {
                assert_eq!(fed_id, fed);
                assert_eq!(amount_grains, Some(50_000));
                assert_eq!(mint_url.as_deref(), Some("https://scruple.grownostr.org"));
                let m = memo.expect("sanitized memo present");
                assert_eq!(m.len(), MAX_MEMO_LEN);
                assert!(!m.chars().any(char::is_control));
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    #[test]
    fn classifies_xslms1_multisig_and_sip0003_subseed_qr_inputs() {
        const A1_TOKEN: &str = "xslsubAAQEAAABWn92CGnkCjd5NnzggqBeK-VCu4gHnmEUoxdy41lWLnFqzkd39vEQDiKW2KiwXiFR9dQGTaC92OHe0ypmtXupYToe9lA";
        match parse_scruple_qr_input(A1_TOKEN).unwrap() {
            ParsedScrupleQrInput::SubSeedToken {
                subseed_index,
                fingerprint_hex,
                ..
            } => {
                assert_eq!(subseed_index, 1);
                assert_eq!(fingerprint_hex.len(), 8);
            }
            other => panic!("expected SubSeedToken, got {other:?}"),
        }
        // Surrounding whitespace on xslsubA... MUST be rejected per SIP-0003 §3.4.
        assert!(parse_scruple_qr_input(&format!(" {A1_TOKEN} ")).is_err());

        for (sample, expected) in [
            ("xslms1:i:AAAA", MultisigQrKind::Invite),
            ("xslms1:r:AAAA", MultisigQrKind::Response),
            ("xslms1:v:AAAA", MultisigQrKind::FinalVault),
            ("xslms1:k:AAAA", MultisigQrKind::KeyShare),
            ("xslms1:p:AAAA", MultisigQrKind::CosignRequest),
            ("xslms1:c:beef:1/2:AAAA", MultisigQrKind::Chunk),
            ("xslms1:l:0102030405060708@192.168.1.5:18334", MultisigQrKind::LanHandoff),
        ] {
            match parse_scruple_qr_input(sample).unwrap() {
                ParsedScrupleQrInput::MultisigQr { kind, .. } => assert_eq!(kind, expected),
                other => panic!("expected MultisigQr({expected:?}) for {sample}, got {other:?}"),
            }
        }
    }

    #[test]
    fn rejects_comma_amounts_fragments_duplicates_req_params_and_private_hosts() {
        let addr = sample_mainnet_addr();
        let fed = "ef".repeat(32);

        // Strict BIP-21 amount= rejects commas (prevents 10x-100x locale-decimal overpayments),
        // signs, suffixes, empty amount, and bare dot.
        for bad in ["0,01", "1,5", "1,000", "+1", "-1", "1XSL", ".", "+.", ""] {
            assert!(
                parse_scruple_input(&format!("scruple:{addr}?amount={bad}")).is_err(),
                "scruple: URI must reject amount={bad:?}"
            );
        }

        // Reject `#fragment` on L1, eCash, and HTTPS checkout/mint URLs.
        assert!(parse_scruple_input(&format!("scruple:{addr}?amount=1#frag")).is_err());
        assert!(parse_scruple_input(&format!("scruple-ecash:{fed}?amount=5000#frag")).is_err());
        assert!(parse_scruple_input("https://pay.example.org/i/inv_1#frag").is_err());

        // Reject duplicate query parameters (amount, mint, memo/message/label).
        assert!(parse_scruple_input(&format!("scruple:{addr}?amount=1&AMOUNT=2")).is_err());
        assert!(parse_scruple_input(&format!("scruple:{addr}?memo=a&message=b")).is_err());
        assert!(parse_scruple_input(&format!("scruple-ecash:{fed}?amount=5000&amount=6000")).is_err());
        assert!(parse_scruple_input(&format!(
            "scruple-ecash:{fed}?mint=https://a.example.org&mint=https://b.example.org"
        ))
        .is_err());
        assert!(parse_scruple_input(&format!("scruple-ecash:{fed}?amount=+5000")).is_err());
        assert!(parse_scruple_input(&format!("scruple-ecash:{fed}?amount=")).is_err());

        // Reject unknown mandatory `req-*` parameters (even with empty values).
        assert!(parse_scruple_input(&format!("scruple:{addr}?req-expires=1")).is_err());
        assert!(parse_scruple_input(&format!("scruple:{addr}?REQ-FOO=")).is_err());
        assert!(parse_scruple_input(&format!("scruple-ecash:{fed}?req-unknown=1")).is_err());

        // Reject private/loopback/link-local/local hosts (SSRF protection).
        for private_url in [
            "https://127.0.0.1/i/inv_1",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/i/inv_1",
            "https://mint.local/",
            "https://10.0.0.1/",
            "http://.onion/",
        ] {
            assert!(
                parse_scruple_input(private_url).is_err(),
                "must reject private/non-public Scruple URL {private_url}"
            );
            assert!(
                parse_scruple_input(&format!("scruple-ecash:{fed}?mint={private_url}")).is_err(),
                "must reject private mint= URL {private_url}"
            );
        }
    }
}
