//! NIP-98: HTTP Auth
//!
//! Utility functions for creating NIP-98 authorization headers.
//!
//! ## References
//! - NIP-98: https://github.com/nostr-protocol/nips/blob/master/98.md
use crate::stores::nostr_client;
use nostr_sdk::prelude::*;
/// Result of creating a NIP-98 auth header, includes the signed URL for consistency
pub struct AuthResult {
    /// The authorization header value: `Nostr <base64>`
    pub header: String,
    /// The exact URL that was signed (use this for the HTTP request)
    pub signed_url: String,
}

/// Parse the URL a NIP-98 header will be signed for, refusing anything that
/// is not `https`.
///
/// A kind 27235 event signs the full request URL, and the resulting header
/// is a bearer credential for that URL. Over plaintext `http` both the
/// signature and the header travel in the clear, so a URL taken from a
/// remote-controlled source (a Blossom server list, a file pointer) could
/// turn a signed request into a credential leak. Only the scheme is echoed
/// in the error: the URL itself may carry query secrets.
fn parse_https_auth_url(url: &str) -> Result<Url, String> {
    let parsed = Url::parse(url).map_err(|e| format!("Invalid URL: {}", e))?;
    if parsed.scheme() != "https" {
        return Err(format!(
            "Refusing to create NIP-98 auth for a non-HTTPS URL (scheme: {})",
            parsed.scheme()
        ));
    }
    Ok(parsed)
}
/// Create a NIP-98 authorization header for HTTP requests.
///
/// This creates a kind 27235 event with the URL and method, signs it with the
/// current user's signer, and returns both the header and the exact URL that was signed.
///
/// IMPORTANT: Use `result.signed_url` for the HTTP request to ensure URL consistency
/// with the signed NIP-98 event. URL parsing can normalize URLs slightly differently.
///
/// # Arguments
/// * `url` - The absolute URL being requested. Must be `https`.
/// * `method` - The HTTP method (GET, POST, etc.)
///
/// # Returns
/// * `Ok(AuthResult)` - The authorization header and signed URL
/// * `Err(String)` - Error message if auth creation fails, or the URL is
///   not `https`
pub async fn create_auth_header(
    url: &str,
    method: nip98::HttpMethod,
) -> Result<AuthResult, String> {
    // Refuse before touching the signer: a plaintext URL must never prompt
    // for (or spend) a signature.
    let parsed_url = parse_https_auth_url(url)?;
    let signer = nostr_client::get_signer()
        .ok_or_else(|| "Not authenticated. Please sign in to access this feature.".to_string())?;
    let signed_url = parsed_url.to_string();
    let http_data = nip98::HttpData::new(parsed_url, method);
    let header = match signer {
        crate::stores::signer::SignerType::Keys(keys) => http_data
            .to_authorization(&keys)
            .await
            .map_err(|e| format!("Failed to create NIP-98 auth: {}", e))?,
        #[cfg(target_family = "wasm")]
        crate::stores::signer::SignerType::BrowserExtension(browser_signer) => http_data
            .to_authorization(browser_signer.as_ref())
            .await
            .map_err(|e| format!("Failed to create NIP-98 auth: {}", e))?,
        crate::stores::signer::SignerType::NostrConnect(nostr_connect) => http_data
            .to_authorization(nostr_connect.as_ref())
            .await
            .map_err(|e| format!("Failed to create NIP-98 auth: {}", e))?,
        #[cfg(feature = "mobile_platform")]
        crate::stores::signer::SignerType::AndroidSigner(android_signer) => http_data
            .to_authorization(android_signer.as_ref())
            .await
            .map_err(|e| format!("Failed to create NIP-98 auth: {}", e))?,
    };
    Ok(AuthResult { header, signed_url })
}
/// Create a NIP-98 authorization header with a payload hash.
///
/// Used for POST/PUT/PATCH requests that include a body.
///
/// IMPORTANT: Use `result.signed_url` for the HTTP request to ensure URL consistency
/// with the signed NIP-98 event.
///
/// # Arguments
/// * `url` - The absolute URL being requested. Must be `https`.
/// * `method` - The HTTP method
/// * `payload_hash` - SHA-256 hash of the request body
///
/// # Returns
/// * `Ok(AuthResult)` - The authorization header and signed URL
/// * `Err(String)` - Error message if auth creation fails, or the URL is
///   not `https`
#[allow(dead_code)]
pub async fn create_auth_header_with_payload(
    url: &str,
    method: nip98::HttpMethod,
    payload_hash: nostr::nips::nip98::Sha256Hash,
) -> Result<AuthResult, String> {
    // Refuse before touching the signer: a plaintext URL must never prompt
    // for (or spend) a signature.
    let parsed_url = parse_https_auth_url(url)?;
    let signer = nostr_client::get_signer()
        .ok_or_else(|| "Not authenticated. Please sign in to access this feature.".to_string())?;
    let signed_url = parsed_url.to_string();
    let http_data = nip98::HttpData::new(parsed_url, method).payload(payload_hash);
    let header = match signer {
        crate::stores::signer::SignerType::Keys(keys) => http_data
            .to_authorization(&keys)
            .await
            .map_err(|e| format!("Failed to create NIP-98 auth: {}", e))?,
        #[cfg(target_family = "wasm")]
        crate::stores::signer::SignerType::BrowserExtension(browser_signer) => http_data
            .to_authorization(browser_signer.as_ref())
            .await
            .map_err(|e| format!("Failed to create NIP-98 auth: {}", e))?,
        crate::stores::signer::SignerType::NostrConnect(nostr_connect) => http_data
            .to_authorization(nostr_connect.as_ref())
            .await
            .map_err(|e| format!("Failed to create NIP-98 auth: {}", e))?,
        #[cfg(feature = "mobile_platform")]
        crate::stores::signer::SignerType::AndroidSigner(android_signer) => http_data
            .to_authorization(android_signer.as_ref())
            .await
            .map_err(|e| format!("Failed to create NIP-98 auth: {}", e))?,
    };
    Ok(AuthResult { header, signed_url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_auth_url_is_refused() {
        let err = parse_https_auth_url("http://example.com/upload").unwrap_err();
        assert!(err.contains("non-HTTPS"), "{err}");
        // The error names the scheme only — never the URL, whose query
        // string may carry secrets.
        assert!(!err.contains("example.com"), "{err}");
    }

    #[test]
    fn https_auth_url_is_accepted() {
        let url = parse_https_auth_url("https://example.com/upload?x=1")
            .expect("https must be accepted");
        assert_eq!(url.scheme(), "https");
        // The signed URL is the parsed URL verbatim, so callers keep using
        // `signed_url` for the request.
        assert_eq!(url.as_str(), "https://example.com/upload?x=1");
    }

    #[test]
    fn non_http_schemes_are_refused() {
        for url in [
            "ws://example.com",
            "wss://example.com",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://example.com/f",
        ] {
            assert!(
                parse_https_auth_url(url).is_err(),
                "{url} must be refused"
            );
        }
    }

    #[test]
    fn unparseable_url_is_refused() {
        assert!(parse_https_auth_url("not a url").is_err());
        assert!(parse_https_auth_url("").is_err());
    }
}
