//! Bolt11 (Lightning invoice) pre-payment validation.
//!
//! Every payment site hands the invoice it is about to pay to
//! [`validate_invoice`] together with an [`InvoiceExpectation`] describing
//! what the user approved: the payee chooses the invoice string, so its
//! currency, expiry, amount and — for zaps — description hash are
//! attacker-controlled until they are checked against that expectation.

use bitcoin::hashes::{Hash as _, sha256::Hash as Sha256};
use lightning_invoice::{Bolt11Invoice, Bolt11InvoiceDescriptionRef, Currency};

/// Seconds cut off an invoice's remaining lifetime when deciding whether it
/// is expired: the payment itself (wallet round trip, forwarding of the NWC
/// request) has to land before the payee's node rejects the HTLC.
const EXPIRY_SAFETY_MARGIN_SECS: u64 = 60;

/// Everything a payment site knows about the invoice it is about to pay.
#[derive(Debug, Clone, Copy, Default)]
pub struct InvoiceExpectation<'a> {
    /// The amount the user approved, in millisatoshis. When `Some`, the
    /// invoice amount must equal it exactly.
    pub expected_msats: Option<u64>,
    /// For zaps: the JSON of the kind-9734 zap request event. When `Some`,
    /// the invoice must carry `sha256(this string)` as its description hash.
    pub zap_request_json: Option<&'a str>,
    /// Allowed Lightning currencies. When `None`, defaults to mainnet Bitcoin
    /// only (`Currency::Bitcoin`). Signet/testnet/regtest daemons pass their
    /// advertised `lnd_networks` here.
    pub allowed_currencies: Option<&'a [Currency]>,
}

impl<'a> InvoiceExpectation<'a> {
    /// Expectation for a plain (non-zap) payment of `amount_sats` whole
    /// satoshis — the amount the user was shown (rounding fractional-sat
    /// invoices up via `div_ceil(1000)`). Sats are converted with a checked
    /// multiply so an overflow is an error, never a wrapped amount, and zero
    /// amounts are rejected.
    pub fn for_sats(amount_sats: u64) -> Result<Self, String> {
        if amount_sats == 0 {
            return Err("Expected amount must be greater than 0 sats".to_string());
        }
        Ok(Self {
            expected_msats: Some(
                amount_sats
                    .checked_mul(1000)
                    .ok_or_else(|| format!("Amount {amount_sats} sats is too large"))?,
            ),
            zap_request_json: None,
            allowed_currencies: None,
        })
    }

    /// Expectation for an exact millisatoshi payment (including fractional-sat
    /// invoices such as NIP-90 DVM quotes). Rejects zero-msat expectations.
    pub fn for_msats(amount_msats: u64) -> Result<Self, String> {
        if amount_msats == 0 {
            return Err("Expected amount must be greater than 0 msats".to_string());
        }
        Ok(Self {
            expected_msats: Some(amount_msats),
            zap_request_json: None,
            allowed_currencies: None,
        })
    }

    /// Expectation for a zap: the invoice must carry exactly `amount_msats`
    /// and be bound, via its description hash, to the kind-9734 request JSON
    /// `zap_request_json` that was sent to the LNURL callback.
    pub fn for_zap(amount_msats: u64, zap_request_json: &'a str) -> Self {
        Self {
            expected_msats: Some(amount_msats),
            zap_request_json: Some(zap_request_json),
            allowed_currencies: None,
        }
    }
}

/// Pure expiry predicate behind [`validate_invoice`]'s expiry check: `true`
/// when an invoice expiring at `expires_at_secs` (Unix time) has, at
/// `now_secs`, less than [`EXPIRY_SAFETY_MARGIN_SECS`] left — including when
/// it has already expired. Split out so the boundary is testable without a
/// clock.
fn invoice_is_expired(expires_at_secs: u64, now_secs: u64) -> bool {
    expires_at_secs <= now_secs.saturating_add(EXPIRY_SAFETY_MARGIN_SECS)
}

/// Validate an invoice against what the user approved before paying it.
///
/// Checks, in order:
///
/// 1. **Parse** — `Bolt11Invoice::from_str` verifies the invoice's recovery
///    signature, so a tampered string fails here.
/// 2. **Currency** — must be mainnet Bitcoin; a testnet/signet/regtest
///    invoice is not payable from a mainnet wallet.
/// 3. **Expiry** — an invoice whose `expires_at` is within the 60 s safety
///    margin of now (or past it) is rejected.
/// 4. **Amount** — when `expected_msats` is `Some` the invoice must carry
///    exactly that amount; a missing amount is rejected too.
/// 5. **Zap binding** — when `zap_request_json` is `Some` the invoice's
///    description must be `sha256(that string)` (NIP-57), which ties the
///    payment to the kind-9734 request the user's signer produced.
///
/// Returns the parsed invoice, or an error describing the first failed check.
pub fn validate_invoice(
    pr: &str,
    expected: InvoiceExpectation<'_>,
) -> Result<Bolt11Invoice, String> {
    // 1. Parse. `FromStr` verifies the recovery signature.
    let invoice: Bolt11Invoice = pr
        .parse()
        .map_err(|e| format!("Invalid bolt11 invoice: {}", e))?;

    // 2. Currency.
    if let Some(allowed) = expected.allowed_currencies {
        if !allowed.contains(&invoice.currency()) {
            return Err(format!(
                "Invoice network ({:?}) does not match expected network(s) {:?}",
                invoice.currency(),
                allowed
            ));
        }
    } else if invoice.currency() != Currency::Bitcoin {
        return Err("Not a mainnet Bitcoin invoice".to_string());
    }

    // 3. Expiry. `expires_at` is a pure accessor; the clock is the
    //    platform-safe `now_secs`. Never `invoice.is_expired()` /
    //    `would_expire(..)` with `SystemTime::now()`: `lightning-invoice`
    //    goes through `std::time::SystemTime`, which panics in the WASM
    //    build (see `platform::timestamp`). `None` means the timestamp
    //    overflowed, which the crate itself reads as "never expires".
    if let Some(expires_at) = invoice.expires_at()
        && invoice_is_expired(expires_at.as_secs(), crate::platform::timestamp::now_secs()) {
            return Err("Invoice has expired".to_string());
        }

    // 4. Amount.
    if let Some(expected_msats) = expected.expected_msats {
        match invoice.amount_milli_satoshis() {
            Some(0) => {
                return Err(format!(
                    "Invoice amount (0 msats) does not match the approved amount ({expected_msats} msats)"
                ));
            }
            Some(actual_msats) if actual_msats == expected_msats => {}
            // For non-zap whole-sat expectations (`for_sats(n)`), accept
            // fractional-sat invoices that round up (`div_ceil(1000)`) to the
            // approved whole satoshi count (strictly `((n - 1) * 1000)..=n*1000`
            // without ever permitting an overcharge above `expected_msats`).
            Some(actual_msats)
                if expected.zap_request_json.is_none()
                    && expected_msats > 0
                    && expected_msats.is_multiple_of(1000)
                    && actual_msats.div_ceil(1000) == expected_msats / 1000 => {}
            Some(actual_msats) => {
                return Err(format!(
                    "Invoice amount ({actual_msats} msats) does not match the approved amount ({expected_msats} msats)"
                ));
            }
            None => {
                return Err(format!(
                    "Invoice has no amount; the approved amount is {expected_msats} msats"
                ));
            }
        }
    }

    // 5. Zap binding. NIP-57: the description hash is `sha256` of the zap
    //    request JSON exactly as sent in the callback's `nostr` parameter.
    if let Some(zap_request_json) = expected.zap_request_json {
        match invoice.description() {
            Bolt11InvoiceDescriptionRef::Hash(hash)
                if *hash == lightning_invoice::Sha256(Sha256::hash(zap_request_json.as_bytes())) => {}
            _ => {
                return Err(
                    "Invoice description hash does not match the zap request".to_string(),
                );
            }
        }
    }

    Ok(invoice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::secp256k1::{Message, Secp256k1, SecretKey, ecdsa::RecoverableSignature};
    use lightning_invoice::{InvoiceBuilder, PaymentSecret};
    use std::time::Duration;

    /// Stand-in for the kind-9734 JSON a zap invoice is bound to. Only its
    /// exact bytes matter for the description-hash check.
    const ZAP_REQUEST_JSON: &str = r#"{"content":"zap!","created_at":1700000000,"id":"0f1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8","kind":9734,"pubkey":"a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9f0a1b2","sig":"0f1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f80f1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8","tags":[["amount","21000"],["p","a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9f0a1b2"],["relays","wss://relay.example"]]}"#;

    enum Desc<'a> {
        /// A `description` tag carrying this text.
        Direct(&'a str),
        /// A `description_hash` tag: `sha256(this text)`.
        HashOf(&'a str),
    }

    /// What a test invoice looks like.
    struct Spec<'a> {
        currency: Currency,
        msats: Option<u64>,
        description: Desc<'a>,
        /// Creation time, seconds since the Unix epoch.
        created_at: u64,
        /// `expiry` tag in seconds; `None` omits it (BOLT 11 default: 3600).
        expiry: Option<u64>,
    }

    impl Default for Spec<'_> {
        /// A mainnet invoice for 21 sats, bound to [`ZAP_REQUEST_JSON`],
        /// created two hours before now with no `expiry` tag — so, under the
        /// BOLT 11 default of one hour, already expired.
        fn default() -> Self {
            Self {
                currency: Currency::Bitcoin,
                msats: Some(21_000),
                description: Desc::HashOf(ZAP_REQUEST_JSON),
                created_at: crate::platform::timestamp::now_secs().saturating_sub(7_200),
                expiry: None,
            }
        }
    }

    impl Spec<'_> {
        /// The same invoice, created `secs_before_now` before the clock with
        /// an explicit `expiry` of `expiry_secs`.
        fn ageing(mut self, secs_before_now: u64, expiry_secs: u64) -> Self {
            self.created_at = crate::platform::timestamp::now_secs().saturating_sub(secs_before_now);
            self.expiry = Some(expiry_secs);
            self
        }
    }

    /// Build a real, signed bolt11 invoice — the recovery signature is what
    /// `validate_invoice`'s parse step verifies.
    fn build(spec: Spec<'_>) -> String {
        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&[0x11; 32]).unwrap();
        let mut builder = InvoiceBuilder::new(spec.currency);
        if let Some(msats) = spec.msats {
            builder = builder.amount_milli_satoshis(msats);
        }
        let builder = match spec.description {
            Desc::Direct(text) => builder.description(text.to_string()),
            Desc::HashOf(text) => builder.description_hash(Sha256::hash(text.as_bytes())),
        };
        let mut builder = builder
            .payment_hash(Sha256::hash(b"bolt11 test payment preimage"))
            .payment_secret(PaymentSecret([0x22; 32]))
            // A fixed timestamp keeps expiry deterministic; the `std`-only
            // `current_timestamp()` would read the system clock.
            .duration_since_epoch(Duration::from_secs(spec.created_at));
        if let Some(expiry) = spec.expiry {
            builder = builder.expiry_time(Duration::from_secs(expiry));
        }
        builder
            .min_final_cltv_expiry_delta(40)
            .build_signed(|hash: &Message| -> RecoverableSignature {
                secp.sign_ecdsa_recoverable(hash, &secret)
            })
            .unwrap()
            .to_string()
    }

    fn zap_expectation(msats: u64) -> InvoiceExpectation<'static> {
        InvoiceExpectation::for_zap(msats, ZAP_REQUEST_JSON)
    }

    #[test]
    fn valid_mainnet_invoice_passes() {
        let pr = build(Spec::default().ageing(0, 3_600));
        let invoice = validate_invoice(&pr, zap_expectation(21_000)).unwrap();
        assert_eq!(invoice.amount_milli_satoshis(), Some(21_000));
        assert_eq!(invoice.currency(), Currency::Bitcoin);
        // Without any expectation only currency and expiry are checked.
        assert!(validate_invoice(&pr, InvoiceExpectation::default()).is_ok());
        // A plain payment expectation (no zap binding) is satisfied too.
        let expectation = InvoiceExpectation::for_sats(21).unwrap();
        assert!(validate_invoice(&pr, expectation).is_ok());
    }

    #[test]
    fn testnet_and_regtest_invoices_are_rejected() {
        for currency in [Currency::BitcoinTestnet, Currency::Regtest] {
            let pr = build(Spec {
                currency,
                ..Spec::default().ageing(0, 3_600)
            });
            assert_eq!(
                validate_invoice(&pr, zap_expectation(21_000)).unwrap_err(),
                "Not a mainnet Bitcoin invoice"
            );
            // Even with nothing else expected: a non-mainnet invoice is
            // never payable from the user's mainnet wallet.
            assert_eq!(
                validate_invoice(&pr, InvoiceExpectation::default()).unwrap_err(),
                "Not a mainnet Bitcoin invoice"
            );
        }
    }

    #[test]
    fn expired_invoice_is_rejected() {
        // Created two hours ago with the BOLT 11 default one-hour expiry.
        let pr = build(Spec::default());
        assert_eq!(
            validate_invoice(&pr, zap_expectation(21_000)).unwrap_err(),
            "Invoice has expired"
        );
        // Same with an explicit, long-past expiry.
        let pr = build(Spec::default().ageing(7_200, 3_600));
        assert_eq!(
            validate_invoice(&pr, InvoiceExpectation::default()).unwrap_err(),
            "Invoice has expired"
        );
    }

    #[test]
    fn invoice_expiring_inside_the_safety_margin_is_rejected() {
        // Expires one second from now: within the 60 s margin.
        let pr = build(Spec::default().ageing(3_599, 3_600));
        assert_eq!(
            validate_invoice(&pr, zap_expectation(21_000)).unwrap_err(),
            "Invoice has expired"
        );
        // Expired five seconds ago despite a fresh-looking creation time.
        let pr = build(Spec::default().ageing(10, 5));
        assert_eq!(
            validate_invoice(&pr, InvoiceExpectation::default()).unwrap_err(),
            "Invoice has expired"
        );
    }

    #[test]
    fn invoice_is_expired_honours_the_safety_margin_boundary() {
        // Already expired.
        assert!(invoice_is_expired(0, 0));
        assert!(invoice_is_expired(999, 1_000));
        // Expiring exactly at the margin counts as expired ...
        assert!(invoice_is_expired(60, 0));
        assert!(invoice_is_expired(1_100, 1_040));
        // ... one second beyond it does not.
        assert!(!invoice_is_expired(61, 0));
        assert!(!invoice_is_expired(1_101, 1_040));
        assert!(!invoice_is_expired(u64::MAX, 1));
        // The margin must not overflow the clock.
        assert!(invoice_is_expired(u64::MAX, u64::MAX));
    }

    #[test]
    fn inflated_or_deflated_amount_is_rejected() {
        let approved = 21_000;
        for actual in [1_000, 20_999, 21_001, 1_000_000] {
            let pr = build(Spec {
                msats: Some(actual),
                ..Spec::default().ageing(0, 3_600)
            });
            assert_eq!(
                validate_invoice(&pr, zap_expectation(approved)).unwrap_err(),
                format!(
                    "Invoice amount ({actual} msats) does not match the approved amount ({approved} msats)"
                )
            );
        }
        // Plain whole-sat expectations still reject zero, under-sat, and ANY
        // overcharge (even 1 msat above the approved sat ceiling).
        for actual in [0, 1_000, 20_000, 21_001, 1_000_000] {
            let pr = build(Spec {
                msats: Some(actual),
                ..Spec::default().ageing(0, 3_600)
            });
            let expectation = InvoiceExpectation::for_sats(21).unwrap();
            assert!(
                validate_invoice(&pr, expectation).is_err(),
                "expected for_sats(21) to reject {actual} msats"
            );
        }
    }

    #[test]
    fn fractional_sat_msat_invoices_validated_accurately() {
        // Sub-sat DVM invoice (500 msats = 0.5 sats): passes for_sats(1) and
        // exact for_msats(500), but fails for_sats(2) and mismatched msats.
        let sub_sat = build(Spec {
            msats: Some(500),
            description: Desc::Direct("DVM sub-sat job"),
            ..Spec::default().ageing(0, 3_600)
        });
        assert!(validate_invoice(&sub_sat, InvoiceExpectation::for_sats(1).unwrap()).is_ok());
        assert!(validate_invoice(&sub_sat, InvoiceExpectation::for_sats(2).unwrap()).is_err());
        assert!(validate_invoice(&sub_sat, InvoiceExpectation::for_msats(500).unwrap()).is_ok());
        assert!(validate_invoice(&sub_sat, InvoiceExpectation::for_msats(501).unwrap()).is_err());

        // Fractional-sat DVM invoice (10_500 msats = 10.5 sats): rounds up to 11 sats.
        let frac_sat = build(Spec {
            msats: Some(10_500),
            description: Desc::Direct("DVM fractional-sat job"),
            ..Spec::default().ageing(0, 3_600)
        });
        assert!(validate_invoice(&frac_sat, InvoiceExpectation::for_sats(11).unwrap()).is_ok());
        // Never allow 10.5 sats to pass a 10-sat ceiling (would overcharge).
        assert!(validate_invoice(&frac_sat, InvoiceExpectation::for_sats(10).unwrap()).is_err());
        assert!(validate_invoice(&frac_sat, InvoiceExpectation::for_msats(10_500).unwrap()).is_ok());
        assert!(validate_invoice(&frac_sat, InvoiceExpectation::for_msats(10_000).unwrap()).is_err());

        // Zero expectations are rejected upfront.
        assert!(InvoiceExpectation::for_sats(0).is_err());
        assert!(InvoiceExpectation::for_msats(0).is_err());
    }

    #[test]
    fn missing_amount_is_rejected_when_an_amount_is_expected() {
        let pr = build(Spec {
            msats: None,
            ..Spec::default().ageing(0, 3_600)
        });
        assert_eq!(
            validate_invoice(&pr, zap_expectation(21_000)).unwrap_err(),
            "Invoice has no amount; the approved amount is 21000 msats"
        );
        // With no approved amount (a hold invoice) it is acceptable.
        assert!(validate_invoice(&pr, InvoiceExpectation::default()).is_ok());
    }

    #[test]
    fn wrong_description_hash_is_rejected() {
        // Hash of some other string than the zap request.
        let pr = build(Spec {
            description: Desc::HashOf(r#"{"kind":9734,"content":"something else"}"#),
            ..Spec::default().ageing(0, 3_600)
        });
        assert_eq!(
            validate_invoice(&pr, zap_expectation(21_000)).unwrap_err(),
            "Invoice description hash does not match the zap request"
        );
        // A plain `description` instead of a hash is not a zap invoice
        // either (NIP-57 always uses `description_hash`).
        let pr = build(Spec {
            description: Desc::Direct(ZAP_REQUEST_JSON),
            ..Spec::default().ageing(0, 3_600)
        });
        assert_eq!(
            validate_invoice(&pr, zap_expectation(21_000)).unwrap_err(),
            "Invoice description hash does not match the zap request"
        );
        // Neither is a one-byte difference in the request.
        let other = format!("{} ", ZAP_REQUEST_JSON);
        let pr = build(Spec {
            description: Desc::HashOf(&other),
            ..Spec::default().ageing(0, 3_600)
        });
        assert!(validate_invoice(&pr, zap_expectation(21_000)).is_err());
    }

    #[test]
    fn correct_description_hash_is_accepted() {
        let pr = build(Spec::default().ageing(0, 3_600));
        assert!(validate_invoice(&pr, zap_expectation(21_000)).is_ok());
        // A direct description is fine when no zap binding is expected.
        let pr = build(Spec {
            description: Desc::Direct("Shop order"),
            ..Spec::default().ageing(0, 3_600)
        });
        let expectation = InvoiceExpectation::for_sats(21).unwrap();
        assert!(validate_invoice(&pr, expectation).is_ok());
    }

    #[test]
    fn garbage_and_tampered_invoices_fail_at_parse() {
        assert!(
            validate_invoice("not an invoice", InvoiceExpectation::default())
                .unwrap_err()
                .starts_with("Invalid bolt11 invoice")
        );
        assert!(validate_invoice("", InvoiceExpectation::default()).is_err());

        // Flip the last bech32 character of a valid invoice: the recovery
        // signature (and checksum) no longer verifies.
        let valid = build(Spec::default().ageing(0, 3_600));
        let mut tampered = valid.clone();
        let last = tampered_last_char(&valid);
        tampered.pop();
        tampered.push(last);
        assert_ne!(tampered, valid);
        assert!(
            validate_invoice(&tampered, zap_expectation(21_000))
                .unwrap_err()
                .starts_with("Invalid bolt11 invoice")
        );
    }

    /// A bech32 character different from the invoice's last one.
    fn tampered_last_char(pr: &str) -> char {
        const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
        let last = pr.chars().last().unwrap();
        CHARSET
            .iter()
            .map(|c| *c as char)
            .find(|c| *c != last)
            .unwrap()
    }

    #[test]
    fn for_sats_converts_with_a_checked_multiply() {
        let expectation = InvoiceExpectation::for_sats(21).unwrap();
        assert_eq!(expectation.expected_msats, Some(21_000));
        assert_eq!(expectation.zap_request_json, None);
        // A wrapped amount must never become the expectation.
        assert!(InvoiceExpectation::for_sats(u64::MAX).is_err());
        assert_eq!(
            InvoiceExpectation::for_sats(u64::MAX).unwrap_err(),
            "Amount 18446744073709551615 sats is too large"
        );
    }

    #[test]
    fn for_zap_binds_amount_and_request_json() {
        let pr = build(Spec::default().ageing(0, 3_600));
        let expectation = InvoiceExpectation::for_zap(21_000, ZAP_REQUEST_JSON);
        assert_eq!(expectation.expected_msats, Some(21_000));
        assert_eq!(expectation.zap_request_json, Some(ZAP_REQUEST_JSON));
        assert!(validate_invoice(&pr, expectation).is_ok());
        // Bound to some other request JSON, the same invoice no longer matches.
        assert!(validate_invoice(&pr, InvoiceExpectation::for_zap(21_000, "{}")).is_err());
    }
}
