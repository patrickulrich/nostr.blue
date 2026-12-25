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
/// Match every CDK proof with its own NUT-07 mint state by `Y` point —
/// never by positional index — so an out-of-order or partial mint response
/// can never assign one proof's `Spent` state to a different unspent proof.
pub(crate) fn align_cdk_proof_states<'a>(
    proofs: &'a [cdk::nuts::Proof],
    response: &[cdk::nuts::ProofState],
) -> Vec<(&'a cdk::nuts::Proof, Option<cdk::nuts::State>)> {
    use std::collections::HashMap;
    let by_y: HashMap<cdk::nuts::PublicKey, cdk::nuts::State> =
        response.iter().map(|s| (s.y, s.state)).collect();
    proofs
        .iter()
        .map(|proof| {
            let state = match proof.y() {
                Ok(y) => by_y.get(&y).copied(),
                Err(e) => {
                    let prefix: String = proof.secret.to_string().chars().take(8).collect();
                    log::warn!("Could not derive y for proof {prefix}: {e}");
                    None
                }
            };
            (proof, state)
        })
        .collect()
}

/// Select the minimal subset of CDK proofs needed to cover `amount` plus the
/// mint's exact input fee for the selected proofs.
///
/// Returns `(selected_proofs, unselected_proofs, fee_sats)`.
pub(crate) async fn select_cdk_proofs_with_fee(
    mint_url: &str,
    all_proofs: Vec<cdk::nuts::Proof>,
    amount: u64,
) -> Result<(Vec<cdk::nuts::Proof>, Vec<cdk::nuts::Proof>, u64), String> {
    let mut indexed: Vec<(usize, cdk::nuts::Proof)> = all_proofs.into_iter().enumerate().collect();
    // Largest proofs first minimizes input count (and therefore input fee).
    indexed.sort_by_key(|(_, p)| std::cmp::Reverse(u64::from(p.amount)));

    let fee_wallet = super::internal::create_ephemeral_wallet(mint_url, vec![]).await?;
    let mut selected: Vec<cdk::nuts::Proof> = Vec::new();
    let mut selected_sum: u64 = 0;

    for (pos, (_, proof)) in indexed.iter().enumerate() {
        selected.push(proof.clone());
        selected_sum = selected_sum
            .checked_add(u64::from(proof.amount))
            .ok_or("Balance overflow while selecting proofs")?;
        if selected_sum >= amount {
            let fee = fee_wallet
                .get_proofs_fee(&selected)
                .await
                .map_err(|e| format!("Failed to calculate fee: {}", e))?;
            let fee_u64 = u64::from(fee.total);
            let required = amount
                .checked_add(fee_u64)
                .ok_or("Amount overflow when adding fee")?;
            if selected_sum >= required {
                let unselected: Vec<cdk::nuts::Proof> = indexed
                    .into_iter()
                    .skip(pos + 1)
                    .map(|(_, p)| p)
                    .collect();
                return Ok((selected, unselected, fee_u64));
            }
        }
    }

    let fee = fee_wallet
        .get_proofs_fee(&selected)
        .await
        .map_err(|e| format!("Failed to calculate fee: {}", e))?;
    let fee_u64 = u64::from(fee.total);
    let required = amount
        .checked_add(fee_u64)
        .ok_or("Amount overflow when adding fee")?;
    Err(format!(
        "Insufficient funds: need {} + {} fee = {}, have {}",
        amount, fee_u64, required, selected_sum
    ))
}

/// Sanitize a Cashu token string by removing all whitespace
/// and validating the format prefix.
///
/// Returns the sanitized token string if valid, or an error message if invalid.
pub fn sanitize_and_validate_token(token_string: &str) -> Result<String, String> {
    let sanitized: String = token_string
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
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
