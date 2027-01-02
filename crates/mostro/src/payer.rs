//! Payer-account canonicalisation and anti-triangulation hash helpers (`mostro-core 0.18.0`).
//!
//! A buyer commits to the fiat payment account they will send from by submitting
//! a hash-only [`mostro_core::payer::PayerDeclaration`] to Mostro while sending
//! the plaintext off-band to the seller over E2E chat.
//!
//! Privacy contract (see `mostro-core/src/payer.rs`):
//! - **Reputation mode** (`full_privacy == false`): uses [`mostro_core::payer::payment_hash`],
//!   which is stable across trades so Mostro can accumulate aggregate counters for
//!   `(buyer, payment_hash)`.
//! - **Full Privacy mode** (`full_privacy == true`): MUST use
//!   [`mostro_core::payer::order_bound_payment_hash`], binding the hash to `order_id`
//!   so Mostro cannot link the buyer's unlinkable trade keys across orders.

use mostro_core::payer::{
    is_valid_payment_hash, order_bound_payment_hash, payment_hash, BuyerMode,
};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

/// Collapse internal whitespace to single ASCII spaces, trim, NFKC-normalize, and uppercase.
fn normalize_text(input: &str) -> String {
    let nfkc: String = input.nfkc().collect();
    nfkc.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

/// Normalize a fiat account identifier (IBAN, CVU, CBU, PIX key, phone, routing/acct):
/// Unicode NFKC, uppercase, and strip common visual separators (` `, `-`, `_`, `.`, `/`).
fn normalize_identifier(input: &str) -> String {
    let nfkc: String = input.nfkc().collect();
    nfkc.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_' | '.' | '/'))
        .collect::<String>()
        .to_uppercase()
}

/// Canonicalize structured payer fields into `COUNTRY|METHOD|ACCOUNT_ID|HOLDER_NAME`.
///
/// Mirrors the protocol canonicalization rules (method prefix, Unicode NFKC,
/// uppercase, separators stripped from identifiers).
pub fn canonicalize_payer_fields(
    country: &str,
    method: &str,
    account_id: &str,
    holder_name: &str,
) -> Result<String, String> {
    let c = normalize_identifier(country);
    let m = normalize_text(method);
    let a = normalize_identifier(account_id);
    let h = normalize_text(holder_name);

    if m.is_empty() {
        return Err("Payment method is required (e.g., SEPA, PIX, Zelle, CVU).".to_string());
    }
    if a.is_empty() {
        return Err("Account identifier is required (e.g., IBAN, CVU, handle, email).".to_string());
    }
    if h.is_empty() {
        return Err("Account holder name is required.".to_string());
    }
    if c.is_empty() {
        Ok(format!("{m}|{a}|{h}"))
    } else {
        Ok(format!("{c}|{m}|{a}|{h}"))
    }
}

/// Canonicalize a free-form / pre-formatted canonical string (NFKC, trimmed,
/// collapsed whitespace, uppercased). When pipe-separated (`|`), routes 3-part
/// (`METHOD|ACCOUNT|HOLDER`) and 4-part (`COUNTRY|METHOD|ACCOUNT|HOLDER`)
/// strings through [`canonicalize_payer_fields`] so formatted IBANs, phones,
/// emails, and sort codes match the buyer's committed hash identically.
pub fn canonicalize_raw_payer(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Payer details cannot be empty.".to_string());
    }
    if trimmed.contains('|') {
        let raw_parts: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if raw_parts.len() == 4 {
            return canonicalize_payer_fields(
                raw_parts[0],
                raw_parts[1],
                raw_parts[2],
                raw_parts[3],
            );
        }
        if raw_parts.len() == 3 {
            return canonicalize_payer_fields("", raw_parts[0], raw_parts[1], raw_parts[2]);
        }
        let parts: Vec<String> = raw_parts
            .into_iter()
            .map(normalize_text)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() {
            return Err("Payer details cannot be empty.".to_string());
        }
        Ok(parts.join("|"))
    } else {
        Ok(normalize_text(trimmed))
    }
}

/// Compute the buyer's declaration hash according to their trade privacy mode.
///
/// - `full_privacy == false` → `payment_hash(canonical)` (reusable across trades)
/// - `full_privacy == true` → `order_bound_payment_hash(&order_id, canonical)` (unlinkable)
pub fn compute_buyer_payment_hash(order_id: Uuid, canonical: &str, full_privacy: bool) -> String {
    if full_privacy {
        order_bound_payment_hash(&order_id, canonical)
    } else {
        payment_hash(canonical)
    }
}

/// Verify seller-received plaintext payer details against the buyer's committed
/// `expected_hash` using the construction matching `buyer_mode`:
/// - `Some(BuyerMode::Reputation)` → checks `payment_hash(canonical)`
/// - `Some(BuyerMode::FullPrivacy)` → checks `order_bound_payment_hash(&order_id, canonical)`
/// - `Some(BuyerMode::Unknown)` or `None` (before `PaymentHistory` arrives) → accepts either
pub fn verify_seller_payment_hash(
    order_id: Uuid,
    canonical: &str,
    expected_hash: &str,
    buyer_mode: Option<BuyerMode>,
) -> bool {
    if !is_valid_payment_hash(expected_hash) || canonical.is_empty() {
        return false;
    }
    match buyer_mode {
        Some(BuyerMode::Reputation) => payment_hash(canonical) == expected_hash,
        Some(BuyerMode::FullPrivacy) => {
            order_bound_payment_hash(&order_id, canonical) == expected_hash
        }
        Some(BuyerMode::Unknown) | None => {
            payment_hash(canonical) == expected_hash
                || order_bound_payment_hash(&order_id, canonical) == expected_hash
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_fields_matches_protocol_vector() {
        let canonical = canonicalize_payer_fields(
            "eu",
            "sepa",
            "DE89 3704-0044 0532 0130 00",
            "  Alice   Smith ",
        )
        .unwrap();
        assert_eq!(canonical, "EU|SEPA|DE89370400440532013000|ALICE SMITH");

        let order = Uuid::parse_str("EDE61C96-4C13-4519-BF3A-DCF7F1E9D842").unwrap();
        let rep_hash = compute_buyer_payment_hash(order, &canonical, false);
        assert_eq!(
            rep_hash,
            "ee06af92c95429e7cb0cf8428636199a71a01e32bab7a8526d226161f0de9903"
        );
        let priv_hash = compute_buyer_payment_hash(order, &canonical, true);
        assert_eq!(
            priv_hash,
            "1f0616c3f355282b7fb73b54f172be84d023f1f63a8a7d7822c4d51f83528628"
        );
        assert_ne!(rep_hash, priv_hash);
    }

    #[test]
    fn seller_verification_respects_buyer_mode() {
        let order = Uuid::parse_str("EDE61C96-4C13-4519-BF3A-DCF7F1E9D842").unwrap();
        let canonical = "EU|SEPA|DE89370400440532013000|ALICE SMITH";
        let rep_hash = compute_buyer_payment_hash(order, canonical, false);
        let priv_hash = compute_buyer_payment_hash(order, canonical, true);

        assert!(verify_seller_payment_hash(
            order,
            canonical,
            &rep_hash,
            Some(BuyerMode::Reputation)
        ));
        assert!(!verify_seller_payment_hash(
            order,
            canonical,
            &priv_hash,
            Some(BuyerMode::Reputation)
        ));

        assert!(verify_seller_payment_hash(
            order,
            canonical,
            &priv_hash,
            Some(BuyerMode::FullPrivacy)
        ));
        assert!(!verify_seller_payment_hash(
            order,
            canonical,
            &rep_hash,
            Some(BuyerMode::FullPrivacy)
        ));

        // Unknown / None accepts either construction
        assert!(verify_seller_payment_hash(
            order,
            canonical,
            &rep_hash,
            Some(BuyerMode::Unknown)
        ));
        assert!(verify_seller_payment_hash(order, canonical, &priv_hash, None));
        assert!(!verify_seller_payment_hash(
            order,
            "EU|SEPA|DE89370400440532013000|MALLORY",
            &rep_hash,
            None
        ));
    }

    #[test]
    fn nfkc_normalization_equates_fullwidth_and_ascii() {
        // Fullwidth "ＡＬＩＣＥ" normalizes to "ALICE"
        let fullwidth = canonicalize_payer_fields("EU", "SEPA", "DE89-3704", "Ａｌｉｃｅ").unwrap();
        let ascii = canonicalize_payer_fields("eu", "sepa", "DE89 3704", "alice").unwrap();
        assert_eq!(fullwidth, ascii);
    }

    #[test]
    fn raw_payer_matches_structured_fields_with_formatted_iban_and_phone() {
        let order = Uuid::parse_str("EDE61C96-4C13-4519-BF3A-DCF7F1E9D842").unwrap();
        let buyer_canon = canonicalize_payer_fields(
            "eu",
            "sepa",
            "DE89 3704-0044 0532 0130 00",
            "Alice Smith",
        )
        .unwrap();
        let seller_canon =
            canonicalize_raw_payer("eu | sepa | DE89 3704-0044 0532 0130 00 | Alice   Smith")
                .unwrap();
        assert_eq!(buyer_canon, seller_canon);
        let hash = compute_buyer_payment_hash(order, &buyer_canon, false);
        assert!(verify_seller_payment_hash(
            order,
            &seller_canon,
            &hash,
            Some(BuyerMode::Reputation),
        ));

        // 3-part (no country prefix) also normalizes account identifier identically.
        let buyer_3 = canonicalize_payer_fields("", "Zelle", "555-123-4567", "Bob Jones").unwrap();
        let seller_3 = canonicalize_raw_payer("Zelle | 555-123-4567 | Bob Jones").unwrap();
        assert_eq!(buyer_3, seller_3);
    }
}
