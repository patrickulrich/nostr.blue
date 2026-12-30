//! Cashu wallet utility functions
use nostr::types::url::Url;
/// Normalize a mint URL to prevent duplicates like "mint.coinos.io" vs "mint.coinos.io/"
/// This should be called when storing or comparing mint URLs.
pub fn normalize_mint_url(url: &str) -> String {
    let mut normalized = url.trim().to_string();
    while normalized.ends_with('/') {
        normalized.pop();
    }
    if !normalized.starts_with("http://") && !normalized.starts_with("https://") {
        normalized = format!("https://{}", normalized);
    }
    if let Ok(parsed) = Url::parse(&normalized)
        && let Some(host) = parsed.host_str() {
            let scheme = parsed.scheme();
            let port_str = parsed.port().map(|p| format!(":{}", p)).unwrap_or_default();
            let path = parsed.path();
            let path_str = if path == "/" { "" } else { path };
            normalized = format!("{}://{}{}{}", scheme, host, port_str, path_str);
        }
    normalized
}
/// Check if a mint URL matches a normalized mint URL
/// Used for filtering tokens where stored URLs might not be normalized
#[inline]
pub fn mint_matches(stored_mint: &str, other_mint: &str) -> bool {
    normalize_mint_url(stored_mint) == normalize_mint_url(other_mint)
}
/// Match every Cashu proof with its own NUT-07 mint state by `Y` point —
/// never by positional index — so an out-of-order or partial mint response
/// can never assign one proof's `Spent` state to a different unspent proof.
pub(crate) fn align_proof_states_by_y<'a, T>(
    proofs: &'a [T],
    secret_of: impl Fn(&T) -> &str,
    response: &[nostrblue_protocol::cashu_types::CashuProofStateEntry],
) -> Vec<(&'a T, Option<nostrblue_protocol::cashu_types::CashuProofState>)> {
    use std::collections::HashMap;
    let by_y: HashMap<&str, nostrblue_protocol::cashu_types::CashuProofState> = response
        .iter()
        .map(|s| (s.y_hex.as_str(), s.state))
        .collect();
    proofs
        .iter()
        .map(|proof| {
            let secret = secret_of(proof);
            let state = match nostrblue_protocol::cashu_types::cashu_secret_to_y_hex(secret) {
                Ok(y) => by_y.get(y.as_str()).copied(),
                Err(e) => {
                    let prefix: String = secret.chars().take(8).collect();
                    log::warn!("Could not derive y for proof {prefix}: {e}");
                    None
                }
            };
            (proof, state)
        })
        .collect()
}

/// Sanitize a Cashu token string by removing all whitespace, stripping any
/// optional NUT-00 `cashu:` / `cashu://` URI prefix, and validating the
/// `cashuA` / `cashuB` format prefix.
///
/// Returns the sanitized bare token string if valid, or an error message if invalid.
pub fn sanitize_and_validate_token(token_string: &str) -> Result<String, String> {
    let cleaned: String = token_string
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let sanitized = nostrblue_protocol::cashu_types::strip_cashu_uri_prefix(&cleaned).to_string();
    if sanitized.is_empty() {
        return Err("Token string is empty".to_string());
    }
    if !sanitized.starts_with("cashuA") && !sanitized.starts_with("cashuB") {
        return Err(format!(
            "Invalid token format. Must start with 'cashuA' or 'cashuB', got: '{}'",
            sanitized.chars().take(10).collect::<String>(),
        ));
    }
    Ok(sanitized)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_normalize_mint_url() {
        assert_eq!(
            normalize_mint_url("mint.example.com"),
            "https://mint.example.com"
        );
        assert_eq!(
            normalize_mint_url("https://mint.example.com/"),
            "https://mint.example.com",
        );
        assert_eq!(
            normalize_mint_url("https://MINT.Example.COM"),
            "https://mint.example.com",
        );
        assert_eq!(
            normalize_mint_url("  https://mint.example.com/  "),
            "https://mint.example.com",
        );
    }
    #[test]
    fn test_mint_matches() {
        assert!(mint_matches(
            "https://mint.example.com/",
            "https://mint.example.com"
        ));
        assert!(mint_matches("mint.example.com", "https://mint.example.com"));
        assert!(!mint_matches(
            "https://other.mint.com",
            "https://mint.example.com"
        ));
    }
    #[test]
    fn test_sanitize_and_validate_token() {
        assert_eq!(
            sanitize_and_validate_token("cashuAtoken123"),
            Ok("cashuAtoken123".to_string()),
        );
        assert_eq!(
            sanitize_and_validate_token("cashu:cashuAtoken123"),
            Ok("cashuAtoken123".to_string()),
        );
        assert_eq!(
            sanitize_and_validate_token("CASHU://cashuBtoken456\n"),
            Ok("cashuBtoken456".to_string()),
        );
        assert_eq!(
            sanitize_and_validate_token("  cashu: cashuBtoken789 "),
            Ok("cashuBtoken789".to_string()),
        );
        assert!(sanitize_and_validate_token("cashu:").is_err());
        assert_eq!(
            sanitize_and_validate_token("cashuBtoken456"),
            Ok("cashuBtoken456".to_string()),
        );
        assert_eq!(
            sanitize_and_validate_token("  cashuA token 123  "),
            Ok("cashuAtoken123".to_string()),
        );
        assert_eq!(
            sanitize_and_validate_token("cashuB\ntoken\t456"),
            Ok("cashuBtoken456".to_string()),
        );
        assert!(sanitize_and_validate_token("").is_err());
        assert!(sanitize_and_validate_token("   ").is_err());
        assert!(sanitize_and_validate_token("invalidtoken").is_err());
        assert!(sanitize_and_validate_token("cashu123").is_err());
    }
}
