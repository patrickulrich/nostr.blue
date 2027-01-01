//! Cryptographic verification of Mostro `Payload::PayoutProof` receipts
//! (`mostro-core 0.18.0` `Action::PurchaseCompleted`).
//!
//! Per `mostro-core`, clients MUST verify `SHA-256(preimage) == invoice.payment_hash()`
//! before displaying a payout receipt as verified.

use lightning_invoice::{Bolt11Invoice, Currency};
use sha2::{Digest, Sha256};
use std::str::FromStr;

/// Result of cryptographically verifying a Lightning payout proof against its
/// BOLT-11 payment request, daemon network, buyer's submitted invoice, and
/// claimed settlement amount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PayoutVerificationStatus {
    /// `SHA-256(preimage) == bolt11.payment_hash()`, invoice signature & network
    /// match, any pinned buyer BOLT-11 matches, and the invoice carries an explicit
    /// satoshi amount (`amount_matches` checks equality with claimed/expected sats).
    Verified {
        payment_hash_hex: String,
        invoice_sats: Option<u64>,
        /// True when the explicit invoice amount matches both `claimed_sats`
        /// (if present) and `expected_trade_net_sats` (if present).
        amount_matches: bool,
    },
    /// `SHA-256(preimage) == bolt11.payment_hash()` and network/invoice pin match,
    /// but the BOLT-11 invoice is **amountless** (allowed by `mostrod`), so the
    /// settled satoshi amount cannot be proven from the invoice alone.
    HashVerifiedAmountless {
        payment_hash_hex: String,
    },
    /// Invoice currency/network (e.g. testnet/signet) does not match the daemon's `lnd_networks`.
    NetworkMismatch {
        expected: Vec<String>,
        actual: String,
    },
    /// Proof invoice's `payment_hash` does not match the BOLT-11 invoice the buyer submitted.
    InvoiceMismatch {
        expected_hash_hex: String,
        actual_hash_hex: String,
    },
    /// The BOLT-11 invoice parsed, but `SHA-256(preimage)` did not match its `payment_hash`.
    HashMismatch {
        expected_hash_hex: String,
        computed_hash_hex: String,
    },
    /// The preimage string was not a valid 32-byte (64-hex-char) secret.
    InvalidPreimage(String),
    /// The BOLT-11 invoice could not be parsed or failed signature verification.
    InvalidInvoice(String),
}

impl PayoutVerificationStatus {
    /// Returns `true` only when the preimage cryptographically matches the invoice
    /// payment hash, network/pin match, and the explicit satoshi amount matches.
    pub fn is_verified(&self) -> bool {
        matches!(
            self,
            PayoutVerificationStatus::Verified {
                amount_matches: true,
                ..
            }
        )
    }

    /// Returns `true` when the preimage matches the payment hash (including amountless invoices).
    #[cfg(test)]
    pub fn is_hash_verified(&self) -> bool {
        matches!(
            self,
            PayoutVerificationStatus::Verified { .. }
                | PayoutVerificationStatus::HashVerifiedAmountless { .. }
        )
    }
}

fn allowed_currencies_from_lnd_networks(lnd_networks: &[String]) -> Vec<Currency> {
    if lnd_networks.is_empty() {
        return vec![Currency::Bitcoin];
    }
    let mut out = Vec::new();
    for net in lnd_networks {
        let mapped = match net.trim().to_ascii_lowercase().as_str() {
            "mainnet" | "bitcoin" => Some(Currency::Bitcoin),
            "testnet" | "testnet3" | "testnet4" => Some(Currency::BitcoinTestnet),
            "signet" => Some(Currency::Signet),
            "regtest" => Some(Currency::Regtest),
            "simnet" => Some(Currency::Simnet),
            _ => None,
        };
        if let Some(c) = mapped
            && !out.contains(&c)
        {
            out.push(c);
        }
    }
    if out.is_empty() {
        out.push(Currency::Bitcoin);
    }
    out
}

fn strip_lightning_scheme(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed
        .get(..10)
        .is_some_and(|p| p.eq_ignore_ascii_case("lightning:"))
    {
        trimmed[10..].trim().trim_start_matches("//").trim()
    } else {
        trimmed
    }
}

/// Verify that `preimage_hex` is the 32-byte SHA-256 preimage for `payment_request`.
pub fn verify_payout_proof(
    payment_request: &str,
    preimage_hex: &str,
    claimed_sats: Option<u64>,
) -> PayoutVerificationStatus {
    verify_payout_proof_full(payment_request, preimage_hex, claimed_sats, None, None, &[])
}

/// Full Mostro payout proof verification:
/// 1. Validates 32-byte hex preimage & BOLT-11 signature.
/// 2. Enforces `invoice.currency()` against the daemon's `lnd_networks` (default mainnet).
/// 3. When `my_payout_invoice` is a BOLT-11 invoice (not a Lightning Address / LNURL),
///    pins `invoice.payment_hash() == my_invoice.payment_hash()`.
/// 4. Verifies `SHA-256(preimage) == invoice.payment_hash()`.
/// 5. When `invoice.amount_milli_satoshis()` is `Some`, checks both `claimed_sats`
///    and `expected_trade_net_sats`; when `None`, returns [`PayoutVerificationStatus::HashVerifiedAmountless`].
pub fn verify_payout_proof_full(
    payment_request: &str,
    preimage_hex: &str,
    claimed_sats: Option<u64>,
    expected_trade_net_sats: Option<u64>,
    my_payout_invoice: Option<&str>,
    lnd_networks: &[String],
) -> PayoutVerificationStatus {
    let trimmed_preimage = preimage_hex
        .trim()
        .strip_prefix("0x")
        .unwrap_or(preimage_hex.trim());
    let preimage_bytes = match hex::decode(trimmed_preimage) {
        Ok(b) if b.len() == 32 => b,
        Ok(b) => {
            return PayoutVerificationStatus::InvalidPreimage(format!(
                "Expected 32-byte preimage, got {} bytes",
                b.len()
            ));
        }
        Err(e) => {
            return PayoutVerificationStatus::InvalidPreimage(format!(
                "Invalid hex preimage: {e}"
            ));
        }
    };

    let pr_no_scheme = strip_lightning_scheme(payment_request);

    let invoice = match Bolt11Invoice::from_str(pr_no_scheme) {
        Ok(inv) => inv,
        Err(e) => {
            return PayoutVerificationStatus::InvalidInvoice(format!(
                "Invalid BOLT-11 invoice: {e}"
            ));
        }
    };

    // Enforce Lightning network matches daemon's `lnd_networks` (default mainnet).
    let allowed = allowed_currencies_from_lnd_networks(lnd_networks);
    if !allowed.contains(&invoice.currency()) {
        let expected_names = if lnd_networks.is_empty() {
            vec!["mainnet".to_string()]
        } else {
            lnd_networks.to_vec()
        };
        return PayoutVerificationStatus::NetworkMismatch {
            expected: expected_names,
            actual: format!("{:?}", invoice.currency()),
        };
    }

    // Pin payment_hash against buyer's submitted BOLT-11 (skipping Lightning Address / LNURL
    // since Mostro resolves a fresh invoice at payout time).
    if let Some(mine_raw) = my_payout_invoice.map(str::trim).filter(|s| !s.is_empty()) {
        let mine_no_scheme = strip_lightning_scheme(mine_raw);
        let lower = mine_no_scheme.to_ascii_lowercase();
        let is_lnaddr_or_lnurl = lower.contains('@') || lower.starts_with("lnurl");
        if !is_lnaddr_or_lnurl
            && let Ok(my_inv) = Bolt11Invoice::from_str(mine_no_scheme)
            && my_inv.payment_hash() != invoice.payment_hash()
        {
            return PayoutVerificationStatus::InvoiceMismatch {
                expected_hash_hex: hex::encode(my_inv.payment_hash().as_ref() as &[u8]),
                actual_hash_hex: hex::encode(invoice.payment_hash().as_ref() as &[u8]),
            };
        }
    }

    let computed = Sha256::digest(&preimage_bytes);
    let computed_bytes: &[u8] = computed.as_slice();
    let expected_bytes: &[u8] = invoice.payment_hash().as_ref();

    if computed_bytes != expected_bytes {
        return PayoutVerificationStatus::HashMismatch {
            expected_hash_hex: hex::encode(expected_bytes),
            computed_hash_hex: hex::encode(computed_bytes),
        };
    }

    let payment_hash_hex = hex::encode(expected_bytes);
    let Some(actual_msats) = invoice.amount_milli_satoshis() else {
        return PayoutVerificationStatus::HashVerifiedAmountless { payment_hash_hex };
    };
    let invoice_sats = actual_msats / 1000;
    let claimed_ok = match claimed_sats {
        Some(claimed) => claimed.checked_mul(1000) == Some(actual_msats),
        None => true,
    };
    let trade_net_ok = match expected_trade_net_sats {
        Some(net) if net > 0 => invoice_sats.abs_diff(net) <= 1,
        _ => true,
    };

    PayoutVerificationStatus::Verified {
        payment_hash_hex,
        invoice_sats: Some(invoice_sats),
        amount_matches: claimed_ok && trade_net_ok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::hashes::Hash as _;
    use bitcoin::secp256k1::{ecdsa::RecoverableSignature, Message, Secp256k1, SecretKey};
    use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
    use std::time::Duration;

    fn build_signed_invoice(payment_hash_bytes: [u8; 32], msats: Option<u64>) -> String {
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[0x42; 32]).unwrap();
        let mut builder = InvoiceBuilder::new(Currency::Bitcoin)
            .description("Mostro payout test".to_string())
            .payment_hash(bitcoin::hashes::sha256::Hash::from_byte_array(
                payment_hash_bytes,
            ))
            .payment_secret(PaymentSecret([0x11; 32]))
            .duration_since_epoch(Duration::from_secs(1_700_000_000))
            .min_final_cltv_expiry_delta(144);
        if let Some(m) = msats {
            builder = builder.amount_milli_satoshis(m);
        }
        builder
            .build_signed(|hash: &Message| -> RecoverableSignature {
                secp.sign_ecdsa_recoverable(hash, &sk)
            })
            .unwrap()
            .to_string()
    }

    #[test]
    fn verifies_matching_preimage_and_amount() {
        let preimage = [0xab; 32];
        let hash: [u8; 32] = Sha256::digest(preimage).into();
        let pr = build_signed_invoice(hash, Some(50_000_000));

        let status = verify_payout_proof(&pr, &hex::encode(preimage), Some(50_000));
        assert!(status.is_verified());
        assert_eq!(
            status,
            PayoutVerificationStatus::Verified {
                payment_hash_hex: hex::encode(hash),
                invoice_sats: Some(50_000),
                amount_matches: true,
            }
        );

        // Strips lightning: URI prefix cleanly.
        let with_prefix = format!("lightning:{pr}");
        assert!(verify_payout_proof(&with_prefix, &hex::encode(preimage), Some(50_000)).is_verified());
    }

    #[test]
    fn rejects_mismatched_preimage_and_flags_amount_mismatch() {
        let preimage = [0xab; 32];
        let wrong_preimage = [0xcd; 32];
        let hash: [u8; 32] = Sha256::digest(preimage).into();
        let pr = build_signed_invoice(hash, Some(50_000_000));

        let mismatch = verify_payout_proof(&pr, &hex::encode(wrong_preimage), Some(50_000));
        assert!(!mismatch.is_verified());
        assert!(matches!(mismatch, PayoutVerificationStatus::HashMismatch { .. }));

        let wrong_amt = verify_payout_proof(&pr, &hex::encode(preimage), Some(99_000));
        assert!(!wrong_amt.is_verified());
        assert!(wrong_amt.is_hash_verified());
        assert!(matches!(
            wrong_amt,
            PayoutVerificationStatus::Verified {
                amount_matches: false,
                invoice_sats: Some(50_000),
                ..
            }
        ));
    }

    #[test]
    fn rejects_malformed_preimage_or_invoice() {
        assert!(matches!(
            verify_payout_proof("lnbc1invalid", "deadbeef", None),
            PayoutVerificationStatus::InvalidPreimage(_)
        ));
        assert!(matches!(
            verify_payout_proof("not-an-invoice", &hex::encode([0x11; 32]), None),
            PayoutVerificationStatus::InvalidInvoice(_)
        ));
    }

    #[test]
    fn full_verification_handles_amountless_network_and_invoice_pin() {
        let preimage = [0x55; 32];
        let hash: [u8; 32] = Sha256::digest(preimage).into();
        let amountless_pr = build_signed_invoice(hash, None);

        // Amountless invoice returns distinct HashVerifiedAmountless instead of falsely claiming amount match.
        let status = verify_payout_proof_full(
            &amountless_pr,
            &hex::encode(preimage),
            Some(50_000),
            Some(50_000),
            Some(&amountless_pr),
            &["mainnet".to_string()],
        );
        assert!(matches!(
            status,
            PayoutVerificationStatus::HashVerifiedAmountless { .. }
        ));
        assert!(!status.is_verified());
        assert!(status.is_hash_verified());

        // Network mismatch is rejected when daemon is on signet/testnet.
        let pr = build_signed_invoice(hash, Some(50_000_000));
        let net_err = verify_payout_proof_full(
            &pr,
            &hex::encode(preimage),
            Some(50_000),
            Some(50_000),
            None,
            &["signet".to_string()],
        );
        assert!(matches!(
            net_err,
            PayoutVerificationStatus::NetworkMismatch { .. }
        ));

        // Different submitted BOLT-11 payment_hash is rejected.
        let other_hash: [u8; 32] = Sha256::digest([0x99; 32]).into();
        let my_other_pr = build_signed_invoice(other_hash, Some(50_000_000));
        let pin_err = verify_payout_proof_full(
            &pr,
            &hex::encode(preimage),
            Some(50_000),
            Some(50_000),
            Some(&my_other_pr),
            &["mainnet".to_string()],
        );
        assert!(matches!(
            pin_err,
            PayoutVerificationStatus::InvoiceMismatch { .. }
        ));

        // Lightning Address skips BOLT-11 payment_hash pinning (Mostro resolves a fresh invoice).
        let lnaddr_ok = verify_payout_proof_full(
            &pr,
            &hex::encode(preimage),
            Some(50_000),
            Some(50_000),
            Some("buyer@example.com"),
            &["mainnet".to_string()],
        );
        assert!(lnaddr_ok.is_verified());

        // Simnet (`lnsb...`) is recognized when advertised in `lnd_networks`.
        assert_eq!(
            allowed_currencies_from_lnd_networks(&["simnet".to_string()]),
            vec![Currency::Simnet]
        );
    }
}
