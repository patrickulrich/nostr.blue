//! Cross-platform opener for payment URIs (NIP-A3 targets).
//!
//! Mirrors the `lightning.rs` dispatcher: web hands the URI to the browser
//! (custom schemes resolve to installed wallet handlers where registered),
//! desktop delegates to the OS default handler, and mobile launches an
//! Android intent with a handler pre-check so a missing wallet surfaces a
//! user-facing error instead of failing silently.

const MAX_PAYMENT_URI_LEN: usize = 4096;

/// Allowed non-HTTPS custom payment URI schemes that may be handed off to
/// external wallet applications.
const ALLOWED_PAYMENT_SCHEMES: &[&str] = &[
    "bitcoin",
    "lightning",
    "bitcoincash",
    "monero",
    "ethereum",
    "litecoin",
    "zcash",
    "nano",
    "solana",
    "scruple",
    "scash",
    "scruple-ecash",
    "cashu",
    "spark",
    "payto",
];

/// Validate a payment URI against the strict scheme allowlist before handing
/// it to `window.open`, `webbrowser::open`, or Android `Intent.ACTION_VIEW`.
///
/// Rejects `file://`, `javascript:`, `data:`, `http://`, `smb://`, whitespace,
/// control characters, oversized payloads, malformed `payto://` targets, and
/// non-public or credential-bearing `https://` URLs.
pub fn validate_payment_uri_for_open(uri: &str) -> Result<&str, String> {
    let uri = uri.trim();
    if uri.is_empty() {
        return Err("Payment URI is empty".to_string());
    }
    if uri.len() > MAX_PAYMENT_URI_LEN {
        return Err("Payment URI exceeds maximum allowed length".to_string());
    }
    if uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("Payment URI contains disallowed whitespace or control characters".to_string());
    }
    let Some((raw_scheme, rest)) = uri.split_once(':') else {
        return Err("Payment URI is missing a scheme".to_string());
    };
    if raw_scheme.is_empty() || rest.is_empty() {
        return Err("Malformed payment URI".to_string());
    }
    let scheme = raw_scheme.to_ascii_lowercase();
    if scheme == "https" {
        nostrblue_protocol::validation::validate_public_outbound_url(uri, false)
            .map_err(|e| format!("Invalid HTTPS payment URL: {e}"))?;
        return Ok(uri);
    }
    if !ALLOWED_PAYMENT_SCHEMES.contains(&scheme.as_str()) {
        return Err(format!("Unsupported payment URI scheme '{scheme}'"));
    }
    if scheme == "payto" {
        let Some(after_slashes) = rest.strip_prefix("//") else {
            return Err("RFC-8905 payto URI must start with 'payto://'".to_string());
        };
        let Some((target_type, target_path)) = after_slashes.split_once('/') else {
            return Err("RFC-8905 payto URI must include '<target-type>/<target>'".to_string());
        };
        let valid_type = !target_type.is_empty()
            && target_type.len() <= 32
            && !target_type.starts_with('-')
            && !target_type.ends_with('-')
            && target_type
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid_type || target_path.is_empty() {
            return Err("Invalid RFC-8905 payto URI target type or path".to_string());
        }
    }
    Ok(uri)
}

pub async fn open_payment_uri(uri: &str) -> Result<(), String> {
    let uri = validate_payment_uri_for_open(uri)?;

    #[cfg(feature = "web")]
    {
        let window = web_sys::window().ok_or_else(|| "No window".to_string())?;
        // Per the WHATWG HTML Living Standard, `window.open(..., "noopener,noreferrer")`
        // always returns `null` (`Ok(None)` in `web-sys`) even when the browser launches
        // the URI handler or opens a tab; treat `Ok(_)` as handed off and only fail on `Err`.
        window
            .open_with_url_and_target_and_features(uri, "_blank", "noopener,noreferrer")
            .map(|_| ())
            .map_err(|e| format!("Failed to open payment URI: {e:?}"))
    }

    #[cfg(feature = "desktop")]
    {
        webbrowser::open(uri)
            .map(|_| ())
            .map_err(|error| format!("Failed to open payment URI: {error}"))
    }

    #[cfg(all(feature = "mobile_platform", feature = "external_payment_uris"))]
    {
        crate::mobile::open_uri(uri)
    }

    #[cfg(all(feature = "mobile_platform", not(feature = "external_payment_uris")))]
    {
        let _ = uri;
        Err("External payment app handoff is disabled in this build — copy or scan the QR code instead".to_string())
    }

    #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
    {
        let _ = uri;
        Err("Payment URI opening is not supported on this platform".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payment_uri_allowlist_accepts_known_schemes_and_rejects_dangerous_ones() {
        for ok in [
            "bitcoin:bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k",
            "lightning:alice@example.com",
            "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603",
            "scruple:xsl1pqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq5u53sq",
            "cashu:cashuBabcdef",
            "payto://iban/DE75512108001245126199",
            "https://cash.app/$alice",
            "https://paypal.me/alice",
        ] {
            assert!(
                validate_payment_uri_for_open(ok).is_ok(),
                "expected {ok} to be allowed"
            );
        }

        for bad in [
            "",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "http://cash.app/$alice",
            "https://127.0.0.1/pay",
            "https://user:pass@cash.app/$alice",
            "smb://evil.example/share",
            "ssh://evil.example",
            "tel:+15551234567",
            "payto:iban/DE75",
            "payto://-bad/abc",
            "payto://bad-/abc",
            "payto://iban/",
            "bitcoin:bc1q\nfoo",
            "bitcoin:bc1q foo",
        ] {
            assert!(
                validate_payment_uri_for_open(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }
}
