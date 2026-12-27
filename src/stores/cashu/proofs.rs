//! Proof state management
//!
//! Functions for managing proof states, proof-to-event mapping,
//! and transaction lifecycle.
use super::signals::*;
use super::types::*;
use super::utils::mint_matches;
use dioxus::prelude::*;
use crate::platform::timestamp::now_secs;
/// Register proofs in the event map (called when adding new token events)
pub fn register_proofs_in_event_map(event_id: &str, proofs: &[ProofData]) {
    let mut map = PROOF_EVENT_MAP.write().unwrap_or_else(|e| e.into_inner());
    for proof in proofs {
        map.insert(proof.secret.clone(), event_id.to_string());
    }
}
/// Unregister proofs from the event map (called when proofs are spent)
pub fn unregister_proofs_from_event_map(proof_secrets: &[String]) {
    let mut map = PROOF_EVENT_MAP.write().unwrap_or_else(|e| e.into_inner());
    for secret in proof_secrets {
        map.remove(secret);
    }
}
/// Rebuild the proof-to-event map from WALLET_TOKENS (called on initialization)
pub fn rebuild_proof_event_map() {
    let new_map = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        let mut map = std::collections::HashMap::new();
        for token in tokens.iter() {
            for proof in &token.proofs {
                map.insert(proof.secret.clone(), token.event_id.clone());
            }
        }
        map
    };
    let count = new_map.len();
    *PROOF_EVENT_MAP.write().unwrap_or_else(|e| e.into_inner()) = new_map;
    log::debug!("Rebuilt proof-event map with {} entries", count);
}
/// Move proofs to Spent state
pub fn move_proofs_to_spent(proof_secrets: &[String]) {
    let store = WALLET_TOKENS.resolve();
    let mut data = store.data();
    let mut tokens = data.write();
    for token in tokens.iter_mut() {
        for proof in &mut token.proofs {
            if proof_secrets.contains(&proof.secret) {
                proof.state = ProofState::Spent;
                proof.transaction_id = None;
                proof.state_set_at = None;
            }
        }
    }
    unregister_proofs_from_event_map(proof_secrets);
    log::debug!("Marked {} proofs as Spent", proof_secrets.len());
}
/// Revert proofs to Unspent state (failed transaction recovery)
pub fn revert_proofs_to_spendable(proof_secrets: &[String]) {
    let store = WALLET_TOKENS.resolve();
    let mut data = store.data();
    let mut tokens = data.write();
    for token in tokens.iter_mut() {
        for proof in &mut token.proofs {
            if proof_secrets.contains(&proof.secret) {
                proof.state = ProofState::Unspent;
                proof.transaction_id = None;
                proof.state_set_at = None;
            }
        }
    }
    log::debug!("Reverted {} proofs to Unspent", proof_secrets.len());
}
/// Get all proofs for a mint (regardless of state)
pub fn get_all_proofs_for_mint(mint_url: &str) -> Vec<ProofData> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url))
        .flat_map(|t| &t.proofs)
        .cloned()
        .collect()
}
/// Register proofs as pending at the mint level (called when mint reports PENDING state)
/// This happens during lightning payments when the mint is processing the payment
///
/// CDK best practice: Store timestamp for TTL-based cleanup
pub fn register_proofs_pending_at_mint(proof_secrets: &[String]) {
    let now = now_secs();
    {
        let mut pending = PENDING_BY_MINT_SECRETS
            .write()
            .unwrap_or_else(|e| e.into_inner());
        for secret in proof_secrets {
            pending.insert(secret.clone(), now);
        }
    }
    log::debug!(
        "Registered {} proofs as pending at mint (ts={})",
        proof_secrets.len(),
        now
    );
    super::signals::schedule_persist_pending_secrets();
}
/// Remove proofs from pending-at-mint state (called when mint state changes to SPENT or UNSPENT)
pub fn remove_from_pending_at_mint(proof_secrets: &[String]) {
    {
        let mut pending = PENDING_BY_MINT_SECRETS
            .write()
            .unwrap_or_else(|e| e.into_inner());
        for secret in proof_secrets {
            pending.remove(secret);
        }
    }
    log::debug!(
        "Removed {} proofs from pending at mint",
        proof_secrets.len()
    );
    super::signals::schedule_persist_pending_secrets();
}
/// Check if a proof is pending at the mint level
pub fn is_proof_pending_at_mint(proof_secret: &str) -> bool {
    PENDING_BY_MINT_SECRETS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(proof_secret)
}
/// Cleanup stale pending-at-mint entries (TTL-based garbage collection)
///
/// CDK best practice: Lightning payments should complete within a reasonable time.
/// If a proof has been pending for too long, it's likely the payment failed silently.
/// This function removes entries older than MAX_PENDING_AGE_SECS.
///
/// Should be called periodically (e.g., at the start of sync_state_with_mint).
pub fn cleanup_old_pending_at_mint() {
    const MAX_PENDING_AGE_SECS: u64 = 600;
    let now = now_secs();
    let (before_count, after_count) = {
        let mut pending = PENDING_BY_MINT_SECRETS
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let before = pending.len();
        pending.retain(|_secret, timestamp| {
            let age = now.saturating_sub(*timestamp);
            if age > MAX_PENDING_AGE_SECS {
                log::debug!("Cleaning up stale pending proof (age={}s)", age);
                false
            } else {
                true
            }
        });
        (before, pending.len())
    };
    if before_count != after_count {
        log::info!(
            "Cleaned up {} stale pending-at-mint proofs",
            before_count - after_count
        );
    }
}
/// Update transaction status
pub fn update_transaction_status(
    tx_id: u64,
    status: TransactionStatus,
    message: Option<String>,
    fee_paid: Option<u64>,
) {
    let mut transactions = ACTIVE_TRANSACTIONS.write();
    if let Some(tx) = transactions.iter_mut().find(|t| t.id == tx_id) {
        let now = crate::platform::timestamp::now_secs();
        tx.status = status.clone();
        tx.updated_at = now;
        tx.history.push(TransactionStatusUpdate {
            status,
            timestamp: now,
            message,
            fee_paid,
        });
        log::debug!("Updated transaction {} status to {:?}", tx_id, tx.status);
    }
}
/// Get all pending transactions
pub fn get_pending_transactions() -> Vec<ActiveTransaction> {
    ACTIVE_TRANSACTIONS
        .read()
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                TransactionStatus::Draft | TransactionStatus::Prepared | TransactionStatus::Pending
            )
        })
        .cloned()
        .collect()
}
/// Convert ProofData to CDK Proof
pub fn proof_data_to_cdk_proof(data: &ProofData) -> Result<cdk::nuts::Proof, String> {
    use cdk::nuts::{Proof, PublicKey, SecretKey};
    use cdk::secret::Secret;
    use std::str::FromStr;
    let keyset_id = cdk::nuts::Id::from_str(&data.id)
        .map_err(|e| format!("Invalid keyset ID '{}': {}", data.id, e))?;
    let secret = Secret::from_str(&data.secret).map_err(|e| format!("Invalid secret: {}", e))?;
    let c = PublicKey::from_hex(&data.c).map_err(|e| format!("Invalid C point: {}", e))?;
    let witness = if let Some(ref w) = data.witness {
        Some(serde_json::from_str(w).map_err(|e| format!("Invalid witness JSON: {}", e))?)
    } else {
        None
    };
    let dleq = if let Some(ref d) = data.dleq {
        Some(cdk::nuts::ProofDleq {
            e: SecretKey::from_hex(&d.e).map_err(|e| format!("Invalid DLEQ e: {}", e))?,
            s: SecretKey::from_hex(&d.s).map_err(|e| format!("Invalid DLEQ s: {}", e))?,
            r: SecretKey::from_hex(&d.r).map_err(|e| format!("Invalid DLEQ r: {}", e))?,
        })
    } else {
        None
    };
    let p2pk_e = match data.p2pk_e.as_deref() {
        Some(hex_str) if !hex_str.is_empty() => {
            Some(PublicKey::from_hex(hex_str).map_err(|e| format!("Invalid p2pk_e: {}", e))?)
        }
        _ => None,
    };
    Ok(Proof {
        keyset_id,
        amount: cdk::Amount::from(data.amount),
        secret,
        c,
        witness,
        dleq,
        p2pk_e,
    })
}
/// Convert CDK Proof to ProofData (defaults to `ProofState::Unspent`).
pub fn cdk_proof_to_proof_data(proof: &cdk::nuts::Proof) -> ProofData {
    let witness = proof
        .witness
        .as_ref()
        .and_then(|w| serde_json::to_string(w).ok());
    let dleq = proof.dleq.as_ref().map(|d| DleqData {
        e: d.e.to_secret_hex(),
        s: d.s.to_secret_hex(),
        r: d.r.to_secret_hex(),
    });
    ProofData {
        id: proof.keyset_id.to_string(),
        amount: u64::from(proof.amount),
        secret: proof.secret.to_string(),
        c: proof.c.to_hex(),
        witness,
        dleq,
        p2pk_e: proof.p2pk_e.map(|pk| pk.to_hex()),
        state: ProofState::Unspent,
        transaction_id: None,
        state_set_at: None,
    }
}
/// Convert CDK `ProofInfo` to `ProofData`, preserving the true `ProofState`.
pub fn cdk_proof_info_to_proof_data(info: &cdk::types::ProofInfo) -> ProofData {
    let mut data = cdk_proof_to_proof_data(&info.proof);
    data.state = match info.state {
        cdk::nuts::State::Unspent => ProofState::Unspent,
        cdk::nuts::State::Reserved => ProofState::Reserved,
        cdk::nuts::State::Pending => ProofState::Pending,
        cdk::nuts::State::PendingSpent => ProofState::PendingSpent,
        cdk::nuts::State::Spent => ProofState::Spent,
    };
    data
}
