//! Validation utilities (re-exports pure validators from `nostrblue_protocol::validation`).
pub use nostrblue_protocol::validation::*;


#[cfg(test)]
mod relay_url_tests {
    #[test]
    fn public_relay_url_shares_ssrf_rules() {
        for url in [
            "https://[::ffff:127.0.0.1]",
            "https://[::ffff:10.0.0.1]",
            "https://[::ffff:192.0.2.1]",
            "https://[::ffff:198.18.0.1]",
            "https://[::ffff:224.0.0.1]",
        ] {
            assert!(
                !crate::utils::relay::is_public_relay_url(url),
                "{url} must be rejected as a relay URL"
            );
        }
        for url in [
            "https://example.com",
            "https://example.com.",
            "https://93.184.216.34",
            "https://[2606:4700::6810:84e5]",
            "https://[::ffff:93.184.216.34]",
            "https://198.20.0.1",
            "https://100.128.0.1",
        ] {
            assert!(
                crate::utils::relay::is_public_relay_url(url),
                "{url} must be a public relay URL"
            );
        }
        assert!(!crate::utils::relay::is_public_relay_url("not a url"));
    }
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

/// Non-recursive parser for a bare BOLT11 invoice or BOLT12 offer (`lno1…`).
#[cfg(feature = "cashu")]
fn parse_bare_payment_request(trimmed: &str) -> Option<PaymentRequestInput> {
    let bare = nostrblue_protocol::nips::spark_uri::strip_lightning_uri_prefix(trimmed);
    if let Some(invoice) = sanitize_lightning_invoice(bare) {
        return Some(PaymentRequestInput::Bolt11(invoice));
    }

    // BOLT12 offers: pure-Rust unchecksummed bech32 + BigSize TLV decode
    // (supports `+` continuations; rejects non-mainnet explicit `offer_chains`).
    let lower = bare.to_ascii_lowercase();
    if lower.starts_with("lno1") && bare.len() >= 20 {
        let valid = bare
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '=' || c == '+' || c.is_ascii_whitespace());
        if valid
            && nostrblue_protocol::nips::bolt12::decode_mainnet_bolt12_offer(&lower).is_ok()
        {
            return Some(PaymentRequestInput::Bolt12Offer(lower));
        }
    }
    None
}

/// Parse a payment request from raw user input without recursion.
///
/// Accepts three shapes:
/// - bare BOLT11 invoices (`lnbc…`/`lntb…`/`lnbcrt…`/`lnsb…`),
/// - bare BOLT12 offers (`lno1…`, NUT-25),
/// - BIP-321 URIs (`bitcoin:…?lightning=…` / `…?lno=…` / `…?b12=…`),
///   strictly stripped of `#fragment` and rejecting unknown `req-*` parameters.
#[cfg(feature = "cashu")]
pub fn parse_payment_request(input: &str) -> Option<PaymentRequestInput> {
    let trimmed = input.trim();

    if nostrblue_protocol::wallet_uri::strip_ascii_prefix_ci(trimmed, "bitcoin:").is_some() {
        let bip = nostrblue_protocol::wallet_uri::parse_bip321_uri(trimmed)?;
        if let Some(offer) = bip.bolt12_offer.as_deref()
            && let Some(parsed) = parse_bare_payment_request(offer)
        {
            return Some(parsed);
        }
        if let Some(ln) = bip.lightning.as_deref() {
            return parse_bare_payment_request(ln);
        }
        return None;
    }

    parse_bare_payment_request(trimmed)
}

#[cfg(feature = "cashu")]
pub use nostrblue_protocol::nips::bolt12::{classify_bolt12_amount, Bolt12Amount};

#[cfg(all(test, feature = "cashu"))]
mod bolt12_tests {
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
    fn parse_payment_request_handles_bip321_without_recursion() {
        // Nested bitcoin: URIs must fail cleanly in O(1) stack depth without recursion.
        let mut nested = format!("bitcoin:?lightning={FIXED_AMOUNT_OFFER}");
        for _ in 0..16 {
            let encoded = nested.replace('%', "%25").replace('?', "%3F").replace('=', "%3D");
            nested = format!("bitcoin:?lightning={encoded}");
        }
        assert_eq!(parse_payment_request(&nested), None);

        // `lno=`, `b12=`, `lightning=lno1...`, mixed-case `Bitcoin:`/`LIGHTNING=`.
        assert_eq!(
            parse_payment_request(&format!("bitcoin:?lno={FIXED_AMOUNT_OFFER}")),
            Some(PaymentRequestInput::Bolt12Offer(FIXED_AMOUNT_OFFER.to_string()))
        );
        assert_eq!(
            parse_payment_request(&format!("Bitcoin:?LIGHTNING={FIXED_AMOUNT_OFFER}")),
            Some(PaymentRequestInput::Bolt12Offer(FIXED_AMOUNT_OFFER.to_string()))
        );
        assert_eq!(
            parse_payment_request(&format!("bitcoin:?b12={AMOUNTLESS_OFFER}")),
            Some(PaymentRequestInput::Bolt12Offer(AMOUNTLESS_OFFER.to_string()))
        );
        // `#fragment` must be rejected fail-closed on payment URIs (P0-16 / W1-P1-14).
        assert_eq!(
            parse_payment_request(&format!("Bitcoin:?LIGHTNING={FIXED_AMOUNT_OFFER}#frag")),
            None
        );
        assert_eq!(
            parse_payment_request(&format!("bitcoin:?b12={AMOUNTLESS_OFFER}#note")),
            None
        );
        // Unknown mandatory `req-*` parameter must be rejected.
        assert_eq!(
            parse_payment_request(&format!("bitcoin:?req-unknown=1&lno={FIXED_AMOUNT_OFFER}")),
            None
        );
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

}
