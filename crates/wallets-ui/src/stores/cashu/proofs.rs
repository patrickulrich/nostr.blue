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
/// Convert `ProofData` to wire `CashuProofDto`.
pub fn proof_data_to_dto(data: &ProofData) -> nostrblue_protocol::cashu_types::CashuProofDto {
    use nostrblue_protocol::cashu_types::{CashuDleqData, CashuProofDto, CashuProofState};
    CashuProofDto {
        id: data.id.clone(),
        amount: data.amount,
        secret: data.secret.clone(),
        c: data.c.clone(),
        witness: data.witness.clone(),
        dleq: data.dleq.as_ref().map(|d| CashuDleqData {
            e: d.e.clone(),
            s: d.s.clone(),
            r: d.r.clone(),
        }),
        p2pk_e: data.p2pk_e.clone(),
        state: match data.state {
            ProofState::Unspent => CashuProofState::Unspent,
            ProofState::Pending => CashuProofState::Pending,
            ProofState::Reserved => CashuProofState::Reserved,
            ProofState::PendingSpent => CashuProofState::PendingSpent,
            ProofState::Spent => CashuProofState::Spent,
        },
    }
}

/// Convert wire `CashuProofDto` to `ProofData` (defaults to `ProofState::Unspent`).
pub fn dto_to_proof_data(proof: &nostrblue_protocol::cashu_types::CashuProofDto) -> ProofData {
    ProofData {
        id: proof.id.clone(),
        amount: proof.amount,
        secret: proof.secret.clone(),
        c: proof.c.clone(),
        witness: proof.witness.clone(),
        dleq: proof.dleq.as_ref().map(|d| DleqData {
            e: d.e.clone(),
            s: d.s.clone(),
            r: d.r.clone(),
        }),
        p2pk_e: proof.p2pk_e.clone(),
        state: ProofState::Unspent,
        transaction_id: None,
        state_set_at: None,
    }
}

/// Convert wire `CashuProofInfoDto` to `ProofData`, preserving the true `ProofState`.
pub fn proof_info_dto_to_proof_data(
    info: &nostrblue_protocol::cashu_types::CashuProofInfoDto,
) -> ProofData {
    use nostrblue_protocol::cashu_types::CashuProofState;
    let mut data = dto_to_proof_data(&info.proof);
    data.state = match info.state {
        CashuProofState::Unspent => ProofState::Unspent,
        CashuProofState::Reserved => ProofState::Reserved,
        CashuProofState::Pending => ProofState::Pending,
        CashuProofState::PendingSpent => ProofState::PendingSpent,
        CashuProofState::Spent => ProofState::Spent,
    };
    data
}
