//! Validation utilities for common validation patterns across the codebase.
use crate::stores::signer::SIGNER_INFO;
use dioxus::prelude::ReadableExt;
use nostr::key::PublicKey;
use once_cell::sync::Lazy;
use regex::Regex;
use url::Url;
/// Check if a string is a valid HTTP or HTTPS URL.
///
/// Uses the `url` crate for proper URL parsing and validates that the scheme
/// is either `http` or `https`. This prevents injection of other URL schemes
/// like `javascript:`, `data:`, or `file:`.
///
/// # Arguments
/// * `url_str` - The URL string to validate
///
/// # Returns
/// * `true` if the URL is valid and uses http/https scheme
/// * `false` otherwise
///
/// # Examples
/// ```
/// assert!(is_valid_http_url("https://example.com"));
/// assert!(is_valid_http_url("http://localhost:3000/path"));
/// assert!(!is_valid_http_url("javascript:alert(1)"));
/// assert!(!is_valid_http_url("not a url"));
/// ```
pub fn is_valid_http_url(url_str: &str) -> bool {
    parse_http_url(url_str).is_some()
}
/// Parse a string as an HTTP/HTTPS URL.
///
/// Returns `Some(Url)` if the string is a valid URL with http/https scheme,
/// `None` otherwise. Use this when you need both validation and the parsed URL.
///
/// # Arguments
/// * `url_str` - The URL string to parse
///
/// # Returns
/// * `Some(Url)` - Valid parsed URL with http/https scheme
/// * `None` - Invalid URL or non-http/https scheme
pub fn parse_http_url(url_str: &str) -> Option<Url> {
    Url::parse(url_str)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
}
/// A remote-supplied URL may only become a link when it is an absolute
/// http(s) URL. Returns the href to render, or `None` when the value must
/// not become a link (`javascript:`, `data:`, `vbscript:`, relative paths,
/// malformed values). Every anchor built from the result must carry
/// `target: "_blank"` and `rel: "noopener noreferrer"`.
///
/// The trimmed original string is returned (not the normalized [`Url`]
/// display) so the rendered text and href stay as authored.
///
/// # Examples
/// ```
/// let href = safe_external_href("https://example.com/a?b=1");
/// assert_eq!(href.as_deref(), Some("https://example.com/a?b=1"));
/// assert_eq!(safe_external_href("javascript:alert(1)"), None);
/// assert_eq!(safe_external_href("/relative"), None);
/// ```
pub fn safe_external_href(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = parse_http_url(trimmed)?;
    match parsed.host_str() {
        Some(host) if !host.is_empty() => Some(trimmed.to_string()),
        _ => None,
    }
}
/// Result type for signer validation operations
pub enum SignerValidationResult {
    /// Successfully retrieved user's public key
    Ok(PublicKey),
    /// No signer info available (user not signed in)
    NotSignedIn,
    /// Signer info present but public key is invalid
    InvalidPubkey,
}
/// Get the current user's public key from signer info if available.
///
/// This is a common pattern used in composers and other components that need
/// to validate the user is signed in before performing actions.
///
/// # Returns
/// - `SignerValidationResult::Ok(pubkey)` - User is signed in with valid pubkey
/// - `SignerValidationResult::NotSignedIn` - No signer info (user should sign in)
/// - `SignerValidationResult::InvalidPubkey` - Signer info present but malformed
pub fn get_current_user_pubkey() -> SignerValidationResult {
    match SIGNER_INFO.read().as_ref() {
        Some(info) => match PublicKey::from_hex(&info.public_key) {
            Ok(pk) => SignerValidationResult::Ok(pk),
            Err(_) => SignerValidationResult::InvalidPubkey,
        },
        None => SignerValidationResult::NotSignedIn,
    }
}
/// Get user's pubkey as Option for simpler cases where error details aren't needed.
#[allow(dead_code)]
pub fn try_get_current_user_pubkey() -> Option<PublicKey> {
    match get_current_user_pubkey() {
        SignerValidationResult::Ok(pk) => Some(pk),
        _ => None,
    }
}
/// Sanitize and validate a Lightning invoice for safe embedding in HTML/JS.
///
/// Lightning invoices (BOLT11) should only contain bech32 characters:
/// alphanumeric (excluding 1, b, i, o) but in practice invoices use
/// a broader alphanumeric set. This function ensures the invoice is safe
/// to embed in JavaScript strings to prevent XSS attacks.
///
/// # Arguments
/// * `invoice` - The Lightning invoice string to validate
///
/// # Returns
/// * `Some(String)` - Sanitized invoice (uppercase) if valid
/// * `None` - If invoice contains invalid characters or format
///
/// # Examples
/// ```
/// // Valid invoice
/// assert!(sanitize_lightning_invoice("lnbc100...").is_some());
///
/// // XSS attempt rejected
/// assert!(sanitize_lightning_invoice("lnbc'; alert('xss')").is_none());
/// ```
pub fn sanitize_lightning_invoice(invoice: &str) -> Option<String> {
    let lower = invoice.to_lowercase();
    if !lower.starts_with("lnbc")
        && !lower.starts_with("lntb")
        && !lower.starts_with("lnbcrt")
        && !lower.starts_with("lnsb")
    {
        return None;
    }
    let valid = invoice.chars().all(|c| c.is_ascii_alphanumeric());
    if !valid {
        return None;
    }
    if invoice.len() < 50 {
        return None;
    }
    Some(invoice.to_uppercase())
}

/// A payment request extracted from user input (NUT-23/NUT-25).
#[cfg(feature = "cashu")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaymentRequestInput {
    /// BOLT11 invoice (`lnbc…`), normalized uppercase.
    Bolt11(String),
    /// BOLT12 offer (`lno1…`), case preserved (offers are lowercase bech32).
    Bolt12Offer(String),
}

/// Parse a payment request from raw user input.
///
/// Accepts three shapes:
/// - bare BOLT11 invoices (`lnbc…`/`lntb…`/`lnbcrt…`/`lnsb…`),
/// - bare BOLT12 offers (`lno1…`, NUT-25),
/// - BIP-321 URIs (`bitcoin:…?lightning=lno1…`/`…&lightning=lnbc…`),
///   whose `lightning` query parameter is extracted.
///
/// BIP-321 on-chain-only URIs (address without a `lightning` param) return
/// `None` here; they belong to the NUT-30 on-chain flow, not this parser.
#[cfg(feature = "cashu")]
pub fn parse_payment_request(input: &str) -> Option<PaymentRequestInput> {
    let trimmed = input.trim();

    // BIP-321: pull the lightning= param out of a bitcoin: URI.
    if let Some(rest) = trimmed
        .strip_prefix("bitcoin:")
        .or_else(|| trimmed.strip_prefix("BITCOIN:"))
    {
        let query = rest.split('?').nth(1)?;
        for pair in query.split('&') {
            if let Some(value) = pair.strip_prefix("lightning=") {
                let decoded = percent_decode(value);
                return parse_payment_request(&decoded);
            }
        }
        return None;
    }

    if let Some(invoice) = sanitize_lightning_invoice(trimmed) {
        return Some(PaymentRequestInput::Bolt11(invoice));
    }

    // BOLT12 offers: bech32 with the lno1 (human-readable "lno") prefix.
    // `cdk::invoice::decode_invoice` performs the real offer parse (bech32 +
    // offer structure); on failure fall through to `None` so callers surface
    // their invalid-input error, exactly as before.
    let lower = trimmed.to_lowercase();
    if lower.starts_with("lno1") && trimmed.len() >= 20 {
        let valid = trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '='); // offers may end with '=' padding
        if valid && cdk::invoice::decode_invoice(&lower).is_ok() {
            return Some(PaymentRequestInput::Bolt12Offer(lower));
        }
    }
    None
}

/// Amount classification for a BOLT12 offer input (NUT-25).
///
/// `cdk` prefers an explicit `amountless_msat` override over the offer's own
/// amount, so the payer UI must distinguish the two offer shapes:
/// - [`Bolt12Amount::Fixed`] — hide the amount input, pass `None` at pay
///   time (the offer amount is authoritative);
/// - [`Bolt12Amount::Amountless`] — truly amountless *or* fiat-denominated
///   (`decode_invoice` yields `amount_msat: None` for both); show a required
///   amount input and pass its value at pay time.
#[cfg(feature = "cashu")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bolt12Amount {
    /// Offer carries a fixed BTC amount (millisatoshis).
    Fixed(u64),
    /// Offer is amountless or fiat-denominated — the payer must supply sats.
    Amountless,
    /// Not a decodable `lno1…` offer (invalid once other prefixes are ruled
    /// out by the caller).
    Undecodable,
}

/// Classify the amount of a `lno1…` BOLT12 offer via `cdk::invoice::decode_invoice`.
#[cfg(feature = "cashu")]
pub fn classify_bolt12_amount(input: &str) -> Bolt12Amount {
    let lower = input.trim().to_lowercase();
    if !lower.starts_with("lno1") {
        return Bolt12Amount::Undecodable;
    }
    match cdk::invoice::decode_invoice(&lower) {
        Ok(decoded) if decoded.payment_type == cdk::invoice::PaymentType::Bolt12 => {
            match decoded.amount_msat {
                Some(msat) => Bolt12Amount::Fixed(msat),
                None => Bolt12Amount::Amountless,
            }
        }
        _ => Bolt12Amount::Undecodable,
    }
}

/// Minimal percent-decoding for URI query values.
#[cfg(feature = "cashu")]
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(
                std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"),
                16,
            ) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
pub fn validate_blossom_server_url(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("URL cannot be empty".to_string());
    }
    let url_str = if !trimmed.starts_with("https://") {
        if trimmed.starts_with("http://") {
            return Err("Blossom servers must use HTTPS".to_string());
        }
        format!("https://{}", trimmed)
    } else {
        trimmed.to_string()
    };
    let url = url::Url::parse(&url_str).map_err(|e| format!("Invalid URL: {}", e))?;
    if url.scheme() != "https" {
        return Err("Blossom servers must use HTTPS".to_string());
    }
    if url_str.matches("://").count() > 1 {
        return Err("URL must not contain multiple scheme separators".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL must not contain embedded credentials".to_string());
    }
    if url.path() != "/" {
        return Err("Blossom server URLs should not include a path component. Remove the path and try again.".to_string());
    }
    let host = url.host_str().ok_or("URL must have a host")?;
    if host.is_empty() {
        return Err("URL must have a host".to_string());
    }
    if !is_public_host(&url) {
        return Err("Private/local addresses not allowed".to_string());
    }
    let mut normalized = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        normalized.push_str(&format!(":{}", port));
    }
    Ok(normalized)
}

/// Whether a media URL may be loaded: `https` only, no embedded
/// credentials, and a public host. The reader rule for story media, so a
/// story can never point the client at the user's own network.
pub fn is_public_media_url(input: &str) -> bool {
    let Ok(url) = url::Url::parse(input) else {
        return false;
    };
    if url.scheme() != "https" {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    is_public_host(&url)
}

/// The canonical host rules behind [`validate_blossom_server_url`],
/// [`is_public_media_url`], [`crate::utils::relay::is_public_relay_url`] and
/// the outbound-request helpers (LNURL callbacks): rejects loopback,
/// unspecified, private, shared-address (CGNAT), link-local, benchmarking,
/// documentation (TEST-NET), multicast, reserved and broadcast hosts of both
/// families — including IPv4-mapped IPv6 addresses — and the `localhost`,
/// `*.localhost` and `*.local` names.
///
/// This is the union of the two blocklists that used to live here and in
/// `utils::relay.rs`: each had ranges the other lacked (the relay list had no
/// IPv4-mapped IPv6 rule; this one had no TEST-NET, benchmarking, multicast or
/// `.local` rule), so a URL could pass one check and fail the other. A single
/// trailing dot is ignored for the name rules (`localhost.` names the same
/// host as `localhost`). Hostnames are checked by their literal prefix;
/// numeric hosts by address.
///
/// Crate-visible so outbound-request helpers can apply the same rules to
/// remote-controlled URLs instead of hand-rolled blocklists.
pub(crate) fn is_public_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => is_public_hostname(domain),
        Some(url::Host::Ipv4(addr)) => is_public_ipv4(&addr),
        Some(url::Host::Ipv6(addr)) => match addr.to_ipv4_mapped() {
            Some(v4) => is_public_ipv4(&v4),
            None => is_public_ipv6(&addr),
        },
        None => false,
    }
}

/// Loopback by name or by address of either family (IPv4-mapped included).
/// The one classification the "plain http is fine locally" rules need, so
/// they do not hand-roll a host list.
///
/// Gated with its only caller (the Cashu mint modal): the `playstore`
/// feature set compiles neither.
#[cfg(feature = "cashu")]
pub fn is_loopback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => {
            domain.strip_suffix('.').unwrap_or(domain).eq_ignore_ascii_case("localhost")
        }
        Some(url::Host::Ipv4(addr)) => addr.is_loopback(),
        Some(url::Host::Ipv6(addr)) => {
            addr.is_loopback() || addr.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        None => false,
    }
}

/// The name rules of both former blocklists. Numeric-looking hosts reach
/// [`is_public_ipv4`] instead: the URL parser has already turned every
/// dotted, abbreviated or hexadecimal IPv4 form into an address.
fn is_public_hostname(domain: &str) -> bool {
    let domain = domain.strip_suffix('.').unwrap_or(domain).to_ascii_lowercase();
    !(domain == "localhost"
        || domain == "0.0.0.0"
        || domain.ends_with(".localhost")
        || domain.ends_with(".local")
        || domain.starts_with("127.")
        || domain.starts_with("10.")
        || domain.starts_with("192.168.")
        || domain.starts_with("169.254."))
}

/// Public unicast IPv4: everything except the unspecified, loopback, RFC 1918
/// private, link-local, shared (100.64.0.0/10), benchmarking (198.18.0.0/15)
/// and documentation (TEST-NET) ranges, and the reserved/multicast/broadcast
/// block (224.0.0.0 and above).
fn is_public_ipv4(addr: &std::net::Ipv4Addr) -> bool {
    if addr.is_unspecified()
        || addr.is_loopback()
        || addr.is_private()
        || addr.is_link_local()
        || addr.is_documentation()
    {
        return false;
    }
    let o = addr.octets();
    !(o[0] == 100 && (o[1] & 0xc0) == 64
        || o[0] == 198 && (o[1] == 18 || o[1] == 19)
        || o[0] >= 224)
}

/// Public unicast IPv6: everything except loopback, the unspecified address,
/// unique-local (fc00::/7), link-local (fe80::/10) and multicast (ff00::/8).
/// IPv4-mapped addresses are classified by their embedded IPv4 address.
fn is_public_ipv6(addr: &std::net::Ipv6Addr) -> bool {
    if addr.is_loopback() || addr.is_unspecified() {
        return false;
    }
    let s = addr.segments();
    !((s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 || (s[0] & 0xff00) == 0xff00)
}

static CSS_DIMENSION_PATTERN: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^-?[0-9]*\.?[0-9]+(px|%|vh|vw|em|rem|pt|vmin|vmax)?$")
        .expect("Failed to compile CSS dimension regex")
});
/// Validate a URL for safe embedding in CSS `url()` context.
///
/// This function checks that:
/// 1. The URL is a valid HTTP/HTTPS URL (prevents javascript: etc.)
/// 2. The URL doesn't contain characters that could break out of CSS context
///
/// Use this when embedding user-provided URLs in inline styles.
///
/// # Arguments
/// * `url` - The URL string to validate
///
/// # Returns
/// * `Some(&str)` - The original URL if safe for CSS embedding
/// * `None` - If URL is invalid or contains dangerous characters
///
/// # Examples
/// ```
/// assert!(css_safe_url("https://example.com/image.jpg").is_some());
/// assert!(css_safe_url("'); background: url(javascript:").is_none());
/// ```
pub fn css_safe_url(url: &str) -> Option<&str> {
    if !is_valid_http_url(url) {
        return None;
    }
    if url.contains(['\'', '"', ')', '(', '\\']) {
        return None;
    }
    Some(url)
}
/// Validates a CSS dimension value to prevent CSS injection attacks.
///
/// Accepts numeric values with allowed units: px, %, vh, vw, em, rem, pt.
/// Also accepts pure numeric values (treated as pixels).
///
/// # Arguments
/// * `dimension` - The dimension string to validate
///
/// # Returns
/// * `Some(&str)` - The validated dimension if safe
/// * `None` - If the dimension contains potentially dangerous content
///
/// # Examples
/// ```
/// assert!(validate_css_dimension("400px").is_some());
/// assert!(validate_css_dimension("100%").is_some());
/// assert!(validate_css_dimension("50vh").is_some());
/// assert!(validate_css_dimension("expression(alert())").is_none());
/// assert!(validate_css_dimension("100px; background: red").is_none());
/// ```
pub fn validate_css_dimension(dimension: &str) -> Option<&str> {
    let trimmed = dimension.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains([';', '{', '}', '(', ')', '\'', '"', '\\', '<', '>']) {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if lower.contains("expression") || lower.contains("javascript") || lower.contains("url") {
        return None;
    }
    if CSS_DIMENSION_PATTERN.is_match(trimmed) {
        Some(trimmed)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Valid BOLT12 offer vectors from the lightning crate's offer tests.
    /// Offer with a fixed BTC amount.
    const FIXED_AMOUNT_OFFER: &str =
        "lno1pqpzwyq2p32x2um5ypmx2cm5dae8x93pqthvwfzadd7jejes8q9lhc4rvjxd022zv5l44g6qah82ru5rdpnpj";
    /// Offer with a description but no amount (truly amountless).
    const AMOUNTLESS_OFFER: &str =
        "lno1pgx9getnwss8vetrw3hhyuckyypwa3eyt44h6txtxquqh7lz5djge4afgfjn7k4rgrkuag0jsd5xvxg";
    /// Fiat-denominated offer (`decode_invoice` yields `amount_msat: None`).
    const FIAT_OFFER: &str =
        "lno1qcp4256ypqpzwyq2p32x2um5ypmx2cm5dae8x93pqthvwfzadd7jejes8q9lhc4rvjxd022zv5l44g6qah82ru5rdpnpj";

    #[test]
    fn parse_payment_request_accepts_valid_offers() {
        for offer in [FIXED_AMOUNT_OFFER, AMOUNTLESS_OFFER, FIAT_OFFER] {
            assert_eq!(
                parse_payment_request(offer),
                Some(PaymentRequestInput::Bolt12Offer(offer.to_string()))
            );
        }
    }

    #[test]
    fn parse_payment_request_rejects_malformed_lno1() {
        // Character set is fine but the offer does not decode → None (the
        // pre-decode behavior for invalid offers).
        assert_eq!(parse_payment_request("lno1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqq"), None);
        assert_eq!(parse_payment_request("lno1'; alert('xss')"), None);
    }

    #[test]
    fn bolt12_amount_classification_split() {
        use Bolt12Amount::*;
        // Fixed BTC amount offers report their msat.
        assert!(matches!(classify_bolt12_amount(FIXED_AMOUNT_OFFER), Fixed(_)));
        // Amountless and fiat-denominated offers both require payer input.
        assert_eq!(classify_bolt12_amount(AMOUNTLESS_OFFER), Amountless);
        assert_eq!(classify_bolt12_amount(FIAT_OFFER), Amountless);
        // Undecodable / non-offer inputs.
        assert_eq!(classify_bolt12_amount("lno1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqq"), Undecodable);
        assert_eq!(classify_bolt12_amount("lnbcrt100u1p…"), Undecodable);
    }

    #[test]
    fn media_urls_require_https_and_a_public_host() {
        assert!(is_public_media_url("https://cdn.example/abc.jpg"));
        assert!(is_public_media_url("https://cdn.example:8443/abc?x=1"));
        assert!(is_public_media_url("https://[2606:4700::6810:84e5]/abc.jpg"));
        assert!(is_public_media_url("https://93.184.216.34/abc.jpg"));

        // Scheme.
        assert!(!is_public_media_url("http://cdn.example/abc.jpg"));
        assert!(!is_public_media_url("ws://cdn.example/abc.jpg"));
        // Credentials.
        assert!(!is_public_media_url("https://user:pw@cdn.example/abc.jpg"));
        // Garbage.
        assert!(!is_public_media_url("not a url"));
        assert!(!is_public_media_url(""));
    }

    #[test]
    fn media_urls_reject_loopback_unspecified_private_shared_and_link_local_hosts() {
        let rejected = [
            "https://localhost/abc.jpg",
            "https://LOCALHOST/abc.jpg",
            "https://127.0.0.1/abc.jpg",
            "https://127.8.8.8/abc.jpg",
            "https://[::1]/abc.jpg",
            "https://0.0.0.0/abc.jpg",
            "https://[::]/abc.jpg",
            "https://10.1.2.3/abc.jpg",
            "https://172.16.0.1/abc.jpg",
            "https://172.31.255.255/abc.jpg",
            "https://192.168.1.1/abc.jpg",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/abc.jpg",
            "https://100.127.255.254/abc.jpg",
            "https://[fe80::1]/abc.jpg",
            "https://[fc00::1]/abc.jpg",
            "https://[fd12:3456:789a::1]/abc.jpg",
            // IPv4-mapped IPv6 forms of the above.
            "https://[::ffff:127.0.0.1]/abc.jpg",
            "https://[::ffff:10.0.0.1]/abc.jpg",
            "https://[::ffff:192.168.0.1]/abc.jpg",
            "https://[::ffff:169.254.1.1]/abc.jpg",
            "https://[::ffff:100.64.1.1]/abc.jpg",
            "https://[::ffff:0.0.0.0]/abc.jpg",
        ];
        for url in rejected {
            assert!(!is_public_media_url(url), "{url} must be rejected");
        }
        // Just outside each private range is public.
        assert!(is_public_media_url("https://172.15.0.1/abc.jpg"));
        assert!(is_public_media_url("https://172.32.0.1/abc.jpg"));
        assert!(is_public_media_url("https://100.63.0.1/abc.jpg"));
        assert!(is_public_media_url("https://100.128.0.1/abc.jpg"));
        assert!(is_public_media_url("https://11.0.0.1/abc.jpg"));
    }

    #[test]
    fn blossom_server_validation_keeps_its_messages_and_gains_the_unspecified_v6_rule() {
        assert_eq!(
            validate_blossom_server_url("https://media.example.com"),
            Ok("https://media.example.com".to_string())
        );
        assert_eq!(
            validate_blossom_server_url("http://media.example.com"),
            Err("Blossom servers must use HTTPS".to_string())
        );
        assert_eq!(
            validate_blossom_server_url("https://127.0.0.1"),
            Err("Private/local addresses not allowed".to_string())
        );
        // The rule the previous implementation missed.
        assert_eq!(
            validate_blossom_server_url("https://[::]"),
            Err("Private/local addresses not allowed".to_string())
        );
        assert_eq!(
            validate_blossom_server_url("https://0.0.0.0"),
            Err("Private/local addresses not allowed".to_string())
        );
    }

    #[test]
    fn host_rules_are_the_union_of_both_former_blocklists() {
        let public = |url: &str| url::Url::parse(url).is_ok_and(|u| is_public_host(&u));

        // Ranges only the relay list had: now enforced for media, blossom and
        // callback URLs too.
        for url in [
            "https://192.0.2.1",
            "https://198.51.100.1",
            "https://203.0.113.1",
            "https://198.18.0.1",
            "https://198.19.255.255",
            "https://224.0.0.1",
            "https://240.0.0.1",
            "https://255.255.255.255",
            "https://[ff02::1]",
            "https://db.localhost",
            "https://printer.local",
            "https://localhost.",
        ] {
            assert!(!public(url), "{url} must be rejected");
            assert!(!is_public_media_url(url), "{url} must be rejected as a media URL");
        }

        // The rule only this file had: now enforced for relay URLs too, over
        // the full IPv4 list.
        for url in [
            "https://[::ffff:127.0.0.1]",
            "https://[::ffff:10.0.0.1]",
            "https://[::ffff:192.0.2.1]",
            "https://[::ffff:198.18.0.1]",
            "https://[::ffff:224.0.0.1]",
        ] {
            assert!(!public(url), "{url} must be rejected");
            assert!(
                !crate::utils::relay::is_public_relay_url(url),
                "{url} must be rejected as a relay URL"
            );
        }

        // Still public: ordinary names and addresses, and a public IPv4
        // address in mapped form.
        for url in [
            "https://example.com",
            "https://example.com.",
            "https://93.184.216.34",
            "https://[2606:4700::6810:84e5]",
            "https://[::ffff:93.184.216.34]",
            "https://198.20.0.1",
            "https://100.128.0.1",
        ] {
            assert!(public(url), "{url} must be public");
            assert!(
                crate::utils::relay::is_public_relay_url(url),
                "{url} must be a public relay URL"
            );
        }
        // A URL without a host, or unparseable, is not public.
        assert!(!public("mailto:someone@example.com"));
        assert!(!crate::utils::relay::is_public_relay_url("not a url"));
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn loopback_host_covers_both_address_families_and_mapped_forms() {
        let loopback = |url: &str| url::Url::parse(url).is_ok_and(|u| is_loopback_host(&u));
        for url in [
            "http://localhost:11434",
            "http://LOCALHOST.:11434",
            "http://127.0.0.1:3338",
            "http://[::1]:3338",
            "http://[::ffff:127.0.0.1]:3338",
        ] {
            assert!(loopback(url), "{url} is loopback");
        }
        for url in [
            "http://10.0.0.1:3338",
            "http://example.com",
            "http://[2606:4700::6810:84e5]",
        ] {
            assert!(!loopback(url), "{url} is not loopback");
        }
    }

    #[test]
    fn safe_external_href_rejects_script_schemes_relative_paths_and_malformed_values() {
        // Script-bearing schemes, in any casing and with leading whitespace
        // or embedded control characters the URL parser strips.
        for rejected in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            " javascript:alert(1)",
            "java\tscript:alert(1)",
            "data:text/html,x",
            "vbscript:x",
            "file:///etc/passwd",
            "blob:https://example.com/id",
        ] {
            assert_eq!(safe_external_href(rejected), None, "{rejected:?} must be rejected");
        }
        // Relative, protocol-relative and host-less values.
        for rejected in [
            "/relative",
            "relative/path",
            "//example.com/x",
            "https://",
            "http://",
            "not a url",
            "",
            "   ",
        ] {
            assert_eq!(safe_external_href(rejected), None, "{rejected:?} must be rejected");
        }
    }

    #[test]
    fn safe_external_href_returns_absolute_http_urls_as_authored() {
        assert_eq!(
            safe_external_href("https://example.com/a?b=1"),
            Some("https://example.com/a?b=1".to_string())
        );
        assert_eq!(
            safe_external_href("http://example.com"),
            Some("http://example.com".to_string())
        );
        // Trimmed, but otherwise verbatim: the `Url` display form would add a
        // trailing slash, which must not leak into the rendered link.
        assert_eq!(
            safe_external_href("  https://example.com  "),
            Some("https://example.com".to_string())
        );
    }
}
