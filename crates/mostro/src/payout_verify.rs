//! Cryptographic verification of Mostro `Payload::PayoutProof` receipts
//! (`mostro-core 0.18.0` `Action::PurchaseCompleted`).
//!
//! Per `mostro-core`, clients MUST verify `SHA-256(preimage) == invoice.payment_hash()`
//! before displaying a payout receipt as verified.

use lightning_invoice::Bolt11Invoice;
use sha2::{Digest, Sha256};
use std::str::FromStr;

/// Result of cryptographically verifying a Lightning payout proof against its
/// BOLT-11 payment request and claimed settlement amount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PayoutVerificationStatus {
    /// `SHA-256(preimage) == bolt11.payment_hash()` and the invoice signature is valid.
    Verified {
        payment_hash_hex: String,
        invoice_sats: Option<u64>,
        /// True when `claimed_sats` is `None`, the invoice is amountless, or the
        /// invoice's whole-sat amount matches `claimed_sats`.
        amount_matches: bool,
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
    /// payment hash and (if both amounts are present) the satoshi amount matches.
    pub fn is_verified(&self) -> bool {
        matches!(
            self,
            PayoutVerificationStatus::Verified {
                amount_matches: true,
                ..
            }
        )
    }

    /// Returns `true` when the preimage matches the payment hash even if the
    /// claimed amount differs from the invoice amount.
    #[cfg(test)]
    pub fn is_hash_verified(&self) -> bool {
        matches!(self, PayoutVerificationStatus::Verified { .. })
    }
}

/// Verify that `preimage_hex` is the 32-byte SHA-256 preimage for `payment_request`.
///
/// Strips an optional `lightning:` URI prefix from `payment_request`. When
/// `claimed_sats` is `Some(sats)` and the invoice specifies an amount, checks
/// that `invoice_msats == sats * 1000`.
pub fn verify_payout_proof(
    payment_request: &str,
    preimage_hex: &str,
    claimed_sats: Option<u64>,
) -> PayoutVerificationStatus {
    let trimmed_preimage = preimage_hex.trim().strip_prefix("0x").unwrap_or(preimage_hex.trim());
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

    let pr_clean = payment_request.trim();
    let pr_no_scheme = pr_clean
        .strip_prefix("lightning:")
        .or_else(|| pr_clean.strip_prefix("LIGHTNING:"))
        .unwrap_or(pr_clean);

    let invoice = match Bolt11Invoice::from_str(pr_no_scheme) {
        Ok(inv) => inv,
        Err(e) => {
            return PayoutVerificationStatus::InvalidInvoice(format!("Invalid BOLT-11 invoice: {e}"));
        }
    };

    let computed = Sha256::digest(&preimage_bytes);
    let computed_bytes: &[u8] = computed.as_slice();
    let expected_bytes: &[u8] = invoice.payment_hash().as_ref();

    if computed_bytes != expected_bytes {
        return PayoutVerificationStatus::HashMismatch {
            expected_hash_hex: hex::encode(expected_bytes),
            computed_hash_hex: hex::encode(computed_bytes),
        };
    }

    let invoice_msats = invoice.amount_milli_satoshis();
    let invoice_sats = invoice_msats.map(|m| m / 1000);
    let amount_matches = match (claimed_sats, invoice_msats) {
        (Some(claimed), Some(actual_msats)) => claimed.checked_mul(1000) == Some(actual_msats),
        _ => true,
    };

    PayoutVerificationStatus::Verified {
        payment_hash_hex: hex::encode(expected_bytes),
        invoice_sats,
        amount_matches,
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
}
