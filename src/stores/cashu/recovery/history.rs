#![allow(unused_imports)]
use super::super::errors::CashuResult;
use super::super::events::fetch_tokens;
use super::super::history::fetch_history;
use super::super::init::is_wallet_initialized;
use super::super::internal::inject_nip60_proofs_to_cdk;
use super::super::mint_mgmt::get_mints;
use super::super::proofs::{
    cleanup_old_pending_at_mint, get_all_proofs_for_mint, get_pending_transactions,
    is_proof_pending_at_mint, move_proofs_to_spent, proof_data_to_cdk_proof,
    register_proofs_pending_at_mint, remove_from_pending_at_mint, revert_proofs_to_spendable,
    update_transaction_status,
};
use super::super::signals::{try_acquire_mint_lock, MAX_SYNC_INPUT_SIZE, PENDING_MELT_QUOTES, PENDING_MINT_QUOTES};
use super::super::types::{InFlightMeltRequest, *};
use super::*;
use crate::platform::timestamp::now_secs;
use crate::utils::format::safe_slice;
use cdk::nuts::State;
use dioxus::prelude::*;

/// Run a full wallet health check
///
/// Checks all pending proofs and quotes, recovering any stuck funds.
/// Uses CDK 0.14.2+ batch APIs for melt quote recovery.
/// Returns a summary of what was found and fixed.
pub async fn run_wallet_health_check() -> Result<WalletHealthReport, String> {
    use crate::stores::cashu_cdk_bridge;
    log::info!("Running wallet health check...");
    let (proofs_checked, spent_found, pending_found) = check_all_pending_proofs().await?;
    let (mint_quotes_checked, mint_quotes_paid, amount_minted) = check_all_mint_quotes().await?;
    let (melt_quotes_checked, melt_completed, melt_expired) = check_all_melt_quotes().await?;
    let melt_recovery = match check_pending_melt_quotes_batch().await {
        Ok(result) => result,
        Err(e) => {
            log::error!("Failed to check pending melt quotes batch: {}", e);
            MeltRecoveryResult::default()
        }
    };
    let _ = cashu_cdk_bridge::sync_wallet_state().await;
    let report = WalletHealthReport {
        proofs_checked,
        spent_proofs_found: spent_found,
        pending_proofs_found: pending_found,
        mint_quotes_checked,
        mint_quotes_paid,
        amount_minted_sats: amount_minted,
        melt_quotes_checked,
        melt_quotes_completed: melt_completed,
        melt_quotes_expired: melt_expired,
        change_recovered_sats: melt_recovery.change_recovered,
    };
    log::info!("Health check complete: {:?}", report);
    Ok(report)
}
/// Wallet health check report
#[derive(Debug, Clone)]
pub struct WalletHealthReport {
    /// Number of proofs checked
    pub proofs_checked: usize,
    /// Number of spent proofs found and cleaned
    pub spent_proofs_found: usize,
    /// Number of pending proofs found
    pub pending_proofs_found: usize,
    /// Number of mint quotes checked
    pub mint_quotes_checked: usize,
    /// Number of mint quotes that were paid
    pub mint_quotes_paid: usize,
    /// Amount minted from paid quotes (sats)
    pub amount_minted_sats: u64,
    /// Number of melt quotes checked
    pub melt_quotes_checked: usize,
    /// Number of melt quotes completed
    pub melt_quotes_completed: usize,
    /// Number of melt quotes expired
    pub melt_quotes_expired: usize,
    /// Amount of change recovered from melt quotes (sats) - CDK 0.14.2+
    pub change_recovered_sats: u64,
}
impl WalletHealthReport {
    /// Check if any issues were found
    pub fn has_issues(&self) -> bool {
        self.spent_proofs_found > 0
            || self.mint_quotes_paid > 0
            || self.melt_quotes_expired > 0
            || self.change_recovered_sats > 0
    }
    /// Get a human-readable summary
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.spent_proofs_found > 0 {
            parts.push(format!("{} spent proofs cleaned", self.spent_proofs_found));
        }
        if self.mint_quotes_paid > 0 {
            parts.push(format!(
                "{} quotes processed ({} sats minted)",
                self.mint_quotes_paid, self.amount_minted_sats,
            ));
        }
        if self.melt_quotes_expired > 0 {
            parts.push(format!(
                "{} expired quotes removed",
                self.melt_quotes_expired
            ));
        }
        if self.change_recovered_sats > 0 {
            parts.push(format!(
                "{} sats change recovered",
                self.change_recovered_sats
            ));
        }
        if parts.is_empty() {
            "Wallet is healthy - no issues found".to_string()
        } else {
            parts.join(", ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unknown_quote_gates_the_key_search_fallback() {
        // The one recoverable case: no local quote row.
        assert!(is_unknown_quote_error(&cdk::error::Error::UnknownQuote));
        // Everything else must propagate — including PaymentMethodRequired,
        // which is what cdk answers when the fallback is entered with the
        // wrong arguments (unstored quote + no payment method).
        assert!(!is_unknown_quote_error(&cdk::error::Error::PaymentMethodRequired));
        assert!(!is_unknown_quote_error(&cdk::error::Error::InvalidInvoice));
        assert!(!is_unknown_quote_error(&cdk::error::Error::Timeout));
    }

    #[test]
    fn payment_method_defaults_to_bolt11_and_derives_onchain_from_address() {
        // Untracked quote (restored wallet, empty signal) → BOLT11 default.
        assert_eq!(
            payment_method_for_unstored_quote(None),
            cdk::nuts::PaymentMethod::BOLT11
        );
        // Tracked lightning topup: `invoice` holds the BOLT11 request.
        let topup = MintQuoteInfo {
            quote_id: "topup".to_string(),
            invoice: "lnbcrt100u1p test not an address but starts lnbc".to_string(),
            amount: 100,
            expiry: Some(0),
            mint_url: "https://mint.example.com".to_string(),
        };
        assert_eq!(
            payment_method_for_unstored_quote(Some(&topup)),
            cdk::nuts::PaymentMethod::BOLT11
        );
        // Tracked NUT-30 deposit: `invoice` holds the BTC address
        // (see onchain::create_onchain_deposit_quote).
        let deposit = MintQuoteInfo {
            invoice: "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".to_string(),
            ..topup
        };
        assert_eq!(
            payment_method_for_unstored_quote(Some(&deposit)),
            cdk::nuts::PaymentMethod::Known(cdk_common::nut00::KnownMethod::Onchain)
        );
    }

    // ---- NUT-07 sync: proof ↔ state pairing (no runtime needed) ----

    /// A well-formed v1 keyset id exactly as CDK renders it (16 chars).
    const TEST_KEYSET_ID: &str = "009a1f293253e41e";
    /// A valid secp256k1 point (33-byte compressed, hex).
    const TEST_C_POINT: &str = "0203eaee4db749b0fc7c49870d082024b2c31d889f9bc3b32473d4f1dfa3625788";

    fn proof_data(id: &str, secret: &str, amount: u64) -> ProofData {
        ProofData {
            id: id.to_string(),
            amount,
            secret: secret.to_string(),
            c: TEST_C_POINT.to_string(),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: ProofState::Unspent,
            transaction_id: None,
            state_set_at: None,
        }
    }

    fn cdk_proof(secret: &str, amount: u64) -> cdk::nuts::Proof {
        use std::str::FromStr;
        cdk::nuts::Proof::new(
            cdk::Amount::from(amount),
            cdk::nuts::Id::from_str(TEST_KEYSET_ID).unwrap(),
            cdk::secret::Secret::from_str(secret).unwrap(),
            cdk::nuts::PublicKey::from_hex(TEST_C_POINT).unwrap(),
        )
    }

    fn state_of(proof: &cdk::nuts::Proof, state: State) -> cdk::nuts::ProofState {
        cdk::nuts::ProofState {
            y: proof.y().unwrap(),
            state,
            witness: None,
        }
    }

    #[test]
    fn convert_batch_keeps_slots_aligned_when_a_proof_is_malformed() {
        // Middle proof has a keyset id CDK's `Id::from_str` rejects.
        let batch = [
            proof_data(TEST_KEYSET_ID, "alpha", 1),
            proof_data("not-a-keyset-id", "beta", 2),
            proof_data(TEST_KEYSET_ID, "gamma", 4),
        ];
        let converted = convert_batch(&batch);
        assert_eq!(converted.len(), 3, "one slot per proof — nothing dropped");
        assert!(converted[0].is_some());
        assert!(
            converted[1].is_none(),
            "malformed proof must be None in its own slot"
        );
        assert!(converted[2].is_some());
    }

    #[test]
    fn align_states_by_y_matches_on_y_not_on_position() {
        let batch = [
            proof_data(TEST_KEYSET_ID, "alpha", 1),
            proof_data("not-a-keyset-id", "beta", 2),
            proof_data(TEST_KEYSET_ID, "gamma", 4),
        ];
        let converted = convert_batch(&batch);
        let alpha = cdk_proof("alpha", 1);
        let gamma = cdk_proof("gamma", 4);
        // The mint answers in reverse order, which NUT-07 does not forbid.
        let response = [
            state_of(&gamma, State::Spent),
            state_of(&alpha, State::Unspent),
        ];
        let states = align_states_by_y(&converted, &response);
        assert_eq!(states.len(), 3);
        assert_eq!(states[0], Some(State::Unspent), "alpha gets alpha's state");
        assert_eq!(states[1], None, "unconverted proof has no state");
        assert_eq!(states[2], Some(State::Spent), "gamma gets gamma's state");

        // A proof the mint did not answer for gets None, never a neighbour's state.
        let partial = align_states_by_y(&converted, &[state_of(&gamma, State::Pending)]);
        assert_eq!(partial[0], None);
        assert_eq!(partial[2], Some(State::Pending));
    }

    #[test]
    fn pair_proofs_with_states_never_lends_a_neighbours_state() {
        // Regression: the old code zipped the ORIGINAL batch against states that
        // were aligned to the *converted* subset, so with a malformed proof at
        // index 0 the Spent state of "alpha" landed on "beta" and "alpha" was
        // treated as Unspent.
        let batch = [
            proof_data("not-a-keyset-id", "beta", 2),
            proof_data(TEST_KEYSET_ID, "alpha", 1),
            proof_data(TEST_KEYSET_ID, "gamma", 4),
        ];
        let converted = convert_batch(&batch);
        let response = [
            state_of(&cdk_proof("alpha", 1), State::Spent),
            state_of(&cdk_proof("gamma", 4), State::Unspent),
        ];
        let states = align_states_by_y(&converted, &response);
        let pairs = pair_proofs_with_states(&batch, &converted, &states);
        assert_eq!(
            pairs.len(),
            2,
            "the malformed proof is skipped, not mislabelled"
        );
        assert_eq!(pairs[0].0.secret, "alpha");
        assert_eq!(pairs[0].1, State::Spent);
        assert_eq!(pairs[1].0.secret, "gamma");
        assert_eq!(pairs[1].1, State::Unspent);
        // No pair ever references the malformed proof.
        assert!(pairs.iter().all(|(p, _)| p.secret != "beta"));
    }

    #[test]
    fn pair_proofs_with_states_drops_a_position_missing_either_side() {
        let batch = [
            proof_data(TEST_KEYSET_ID, "alpha", 1),
            proof_data(TEST_KEYSET_ID, "beta", 2),
            proof_data(TEST_KEYSET_ID, "gamma", 4),
        ];
        let converted = convert_batch(&batch);
        assert!(converted.iter().all(Option::is_some));
        // Only alpha and gamma answered; beta's check failed.
        let response = [
            state_of(&cdk_proof("alpha", 1), State::PendingSpent),
            state_of(&cdk_proof("gamma", 4), State::Reserved),
        ];
        let states = align_states_by_y(&converted, &response);
        let pairs = pair_proofs_with_states(&batch, &converted, &states);
        assert_eq!(pairs.len(), 2);
        assert_eq!(
            (pairs[0].0.secret.as_str(), pairs[0].1),
            ("alpha", State::PendingSpent)
        );
        assert_eq!(
            (pairs[1].0.secret.as_str(), pairs[1].1),
            ("gamma", State::Reserved)
        );
        // A truncated state slice can only drop trailing items, never shift them.
        let short = pair_proofs_with_states(&batch, &converted, &states[..1]);
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].0.secret, "alpha");
    }

    // ---- unrecorded-proof recovery ----

    #[test]
    fn select_unrecorded_proofs_returns_only_unknown_secrets_and_their_sum() {
        use std::collections::HashSet;
        let held = [cdk_proof("s1", 1), cdk_proof("s2", 2), cdk_proof("s3", 4)];
        let known: HashSet<String> = ["s2"].iter().map(|s| s.to_string()).collect();
        let (unrecorded, amount) = select_unrecorded_proofs(&held, &known);
        let secrets: Vec<String> = unrecorded.iter().map(|p| p.secret.to_string()).collect();
        assert_eq!(secrets, vec!["s1".to_string(), "s3".to_string()]);
        assert_eq!(amount, 5);

        // Everything already recorded → nothing to do.
        let all_known: HashSet<String> = ["s1", "s2", "s3"].iter().map(|s| s.to_string()).collect();
        let (none, zero) = select_unrecorded_proofs(&held, &all_known);
        assert!(none.is_empty());
        assert_eq!(zero, 0);
    }
}
