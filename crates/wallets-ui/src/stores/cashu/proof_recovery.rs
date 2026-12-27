//! Proof State Recovery
//!
//! Handles automatic recovery of proofs stuck in transient states.
//! Implements timeout-based recovery for Reserved/PendingSpent proofs.
//!
//! SAFETY: This module checks with mints before recovering proofs to prevent
//! fund loss from recovering proofs that are actually in-flight.
use nostrblue_protocol::CompactSortExt;
use super::internal::{
    build_preserved_non_unspent_tokens, get_non_spent_proofs_for_mint, get_or_create_wallet,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
};
use super::proofs::{cdk_proof_to_proof_data, proof_data_to_cdk_proof};
use super::signals::{
    try_acquire_mint_lock, IN_FLIGHT_MELT_REQUESTS, IN_FLIGHT_SEND_REQUESTS, SHARED_LOCALSTORE,
    WALLET_TOKENS,
};
use super::types::{
    ProofData, ProofState, TokenData, WalletTokensStoreStoreExt, IN_FLIGHT_MELT_TIMEOUT_SECS,
    PENDING_SPENT_TIMEOUT_SECS, RESERVED_PROOF_TIMEOUT_SECS,
};
use super::utils::normalize_mint_url;
use crate::platform::timestamp::now_secs;
use dioxus::prelude::{ReadableExt, WritableExt};
use std::collections::HashMap;
/// Default timeout for Reserved proofs before checking mint state
/// Uses the more aggressive timeout from types.rs for faster recovery
pub const RESERVED_TIMEOUT_SECS: u64 = RESERVED_PROOF_TIMEOUT_SECS;
/// Default timeout for PendingSpent proofs before checking mint state
pub const PENDING_SPENT_TIMEOUT_DEFAULT: u64 = PENDING_SPENT_TIMEOUT_SECS;
/// Short timeout for transactions (5 minutes) - for UI urgency display
pub const TRANSACTION_TIMEOUT_SECS: u64 = IN_FLIGHT_MELT_TIMEOUT_SECS;
/// Tracked proof state
#[derive(Debug, Clone)]
pub struct TrackedProofState {
    /// Proof secret (unique identifier)
    pub secret: String,
    /// Current state
    pub state: ProofState,
    /// Mint URL
    pub mint_url: String,
}
/// Detect proofs that are stuck in transient states for longer than timeout_secs
pub fn detect_stuck_proofs(timeout_secs: u64) -> Vec<TrackedProofState> {
    let now = now_secs();
    let mut stuck_proofs = Vec::new();
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    for token in tokens.iter() {
        for proof in &token.proofs {
            if proof.state.is_pending() {
                let is_stuck = match proof.state_set_at {
                    Some(set_at) => now.saturating_sub(set_at) > timeout_secs,
                    None => false,
                };
                if is_stuck {
                    stuck_proofs.push(TrackedProofState {
                        secret: proof.secret.clone(),
                        state: proof.state,
                        mint_url: token.mint.clone(),
                    });
                }
            }
        }
    }
    stuck_proofs
}
/// Find proofs in PendingSpent state
pub fn find_pending_spent_proofs() -> Vec<(String, ProofData)> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut pending_spent = Vec::new();
    for token in tokens.iter() {
        for proof in &token.proofs {
            if matches!(proof.state, ProofState::PendingSpent) {
                pending_spent.push((token.mint.clone(), proof.clone()));
            }
        }
    }
    pending_spent
}
/// Recovery result
#[derive(Debug, Clone, Default)]
pub struct ProofRecoveryResult {
    /// Number of proofs recovered
    pub recovered_count: usize,
    /// Total value recovered
    pub recovered_value: u64,
    /// Number of proofs confirmed spent
    pub spent_count: usize,
    /// Value confirmed spent
    pub spent_value: u64,
    /// Errors encountered
    pub errors: Vec<String>,
}
/// Urgency level for stuck proof display
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UrgencyLevel {
    /// < 5 min (TRANSACTION_TIMEOUT_SECS = 300s)
    Normal,
    /// 5-10 min (TRANSACTION_TIMEOUT_SECS to RESERVED_TIMEOUT_SECS)
    Warning,
    /// 10-30 min (RESERVED_TIMEOUT_SECS to PENDING_SPENT_TIMEOUT_DEFAULT)
    High,
    /// > 30 min (PENDING_SPENT_TIMEOUT_DEFAULT = 1800s)
    Critical,
}
/// Stuck proof info for UI display
#[derive(Debug, Clone, PartialEq)]
pub struct StuckProofInfo {
    /// Hashed identifier for stable UI keys (not the actual secret)
    /// CDK pattern: proofs are identified by y-value, not raw secret
    pub hashed_id: String,
    pub mint_url: String,
    pub amount: u64,
    pub state: ProofState,
    pub stuck_duration_secs: u64,
    pub transaction_id: Option<u64>,
    pub urgency: UrgencyLevel,
    pub can_recover: bool,
}
/// Hash a proof secret for stable UI identification
/// Uses truncated SHA-256 to avoid exposing raw secret in UI/logs
fn hash_proof_id(secret: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())[..16].to_string()
}
/// Pending outbound send saga loaded from CDK's `SHARED_LOCALSTORE`.
///
/// Only bearer pending sends (`is_bearer == true`) can be revoked via
/// `Wallet::revoke_send()`, because `cdk-0.18.8`'s `SendSaga::revoke()` executes
/// an unsigned swap that cannot spend proofs P2PK-locked to another party's key.
/// For P2PK / nutzap pending sends (`is_bearer == false`), UI exposes
/// "Check Claim Status" (`Wallet::check_send_status()`).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingSendInfo {
    pub operation_id: uuid::Uuid,
    pub mint_url: String,
    pub amount_sats: u64,
    pub memo: Option<String>,
    pub created_at: u64,
    pub age_secs: u64,
    pub is_bearer: bool,
}

/// Authoritative wallet health snapshot grounded in CDK's `SHARED_LOCALSTORE`
/// saga and proof tables (`get_incomplete_sagas()` + `get_proofs(...)`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WalletHealthSnapshot {
    pub stats: WalletHealthStats,
    pub pending_sends: Vec<PendingSendInfo>,
    pub incomplete_saga_count: usize,
}

/// Returns `true` strictly when a pending send's proofs have NO NUT-10 spending
/// conditions (P2PK / HTLC), making it safe for `Wallet::revoke_send()`'s
/// unsigned swap.
pub(crate) fn is_send_saga_bearer(
    reserved_proofs: &[cdk::types::ProofInfo],
    saga_proofs: Option<&[cdk::nuts::Proof]>,
) -> bool {
    if reserved_proofs
        .iter()
        .any(|p| p.spending_condition.is_some())
    {
        return false;
    }
    if reserved_proofs
        .iter()
        .any(|p| cdk::nuts::nut10::Secret::try_from(p.proof.secret.clone()).is_ok())
    {
        return false;
    }
    if let Some(proofs) = saga_proofs
        && proofs
            .iter()
            .any(|p| cdk::nuts::nut10::Secret::try_from(p.secret.clone()).is_ok())
    {
        return false;
    }
    true
}

/// Load authoritative wallet health stats and pending send sagas from CDK's
/// `SHARED_LOCALSTORE`, using real `WalletSaga.created_at` timestamps instead
/// of the legacy `ProofData.state_set_at` field.
pub async fn load_wallet_health_snapshot() -> WalletHealthSnapshot {
    use cdk::nuts::State;
    use cdk_common::database::WalletDatabase;
    use cdk_common::wallet::{OperationData, SendSagaState, WalletSagaState};

    let spendable = crate::stores::cashu_cdk_bridge::WALLET_BALANCES
        .peek()
        .available;
    let Some(localstore) = SHARED_LOCALSTORE.peek().clone() else {
        return WalletHealthSnapshot {
            stats: get_wallet_health_stats(),
            pending_sends: Vec::new(),
            incomplete_saga_count: 0,
        };
    };

    let now = now_secs();
    let sagas = match localstore.get_incomplete_sagas().await {
        Ok(s) => s,
        Err(e) => {
            log::warn!("WalletHealth: failed to load incomplete sagas: {}", e);
            Vec::new()
        }
    };
    let incomplete_saga_count = sagas.len();
    let mut saga_created_at: HashMap<uuid::Uuid, u64> = HashMap::with_capacity(sagas.len());
    let mut pending_sends: Vec<PendingSendInfo> = Vec::new();

    for saga in &sagas {
        saga_created_at.insert(saga.id, saga.created_at);
        if matches!(
            saga.state,
            WalletSagaState::Send(SendSagaState::TokenCreated)
        ) {
            let reserved = localstore
                .get_reserved_proofs(&saga.id)
                .await
                .unwrap_or_default();
            let (memo, saga_proofs) = match &saga.data {
                OperationData::Send(data) => (data.memo.clone(), data.proofs.as_deref()),
                _ => (None, None),
            };
            let is_bearer = is_send_saga_bearer(&reserved, saga_proofs);
            let age_secs = now.saturating_sub(saga.created_at);
            pending_sends.push(PendingSendInfo {
                operation_id: saga.id,
                mint_url: normalize_mint_url(&saga.mint_url.to_string()),
                amount_sats: u64::from(saga.amount),
                memo,
                created_at: saga.created_at,
                age_secs,
                is_bearer,
            });
        }
    }
    pending_sends.sort_compact_by_key(|a| std::cmp::Reverse(a.age_secs));

    // Fall back to in-flight request timestamps for non-saga proofs.
    let mut in_flight_ts_by_secret: HashMap<String, u64> = HashMap::new();
    for req in IN_FLIGHT_MELT_REQUESTS.peek().iter() {
        for p in &req.proofs_used {
            in_flight_ts_by_secret.insert(p.secret.clone(), req.created_at);
        }
    }
    for req in IN_FLIGHT_SEND_REQUESTS.peek().iter() {
        for s in &req.proof_secrets {
            in_flight_ts_by_secret.insert(s.clone(), req.created_at);
        }
    }

    let non_unspent = match localstore
        .get_proofs(
            None,
            None,
            Some(vec![State::Reserved, State::Pending, State::PendingSpent]),
            None,
        )
        .await
    {
        Ok(ps) => ps,
        Err(e) => {
            log::warn!("WalletHealth: failed to load non-unspent proofs: {}", e);
            return WalletHealthSnapshot {
                stats: get_wallet_health_stats(),
                pending_sends,
                incomplete_saga_count,
            };
        }
    };

    let mut pending_balance = 0u64;
    let mut pending_count = 0usize;
    let mut stuck_proofs = Vec::new();

    for info in non_unspent {
        let state = match info.state {
            State::Reserved => ProofState::Reserved,
            State::Pending => ProofState::Pending,
            State::PendingSpent => ProofState::PendingSpent,
            State::Unspent | State::Spent => continue,
        };
        let secret = info.proof.secret.to_string();
        let amount = u64::from(info.proof.amount);
        let mint_url = normalize_mint_url(&info.mint_url.to_string());
        let created_ts = info
            .used_by_operation
            .and_then(|op_id| saga_created_at.get(&op_id).copied())
            .or_else(|| in_flight_ts_by_secret.get(&secret).copied());
        let orphaned_without_saga = info.used_by_operation.is_none()
            && created_ts.is_none()
            && matches!(state, ProofState::Reserved | ProofState::Pending);
        let duration = created_ts.map(|ts| now.saturating_sub(ts)).unwrap_or(0);
        let urgency = if orphaned_without_saga {
            UrgencyLevel::High
        } else {
            calculate_urgency(duration)
        };
        let can_recover = orphaned_without_saga || can_recover_proof(state, duration);
        if orphaned_without_saga || duration > TRANSACTION_TIMEOUT_SECS {
            stuck_proofs.push(StuckProofInfo {
                hashed_id: hash_proof_id(&secret),
                mint_url,
                amount,
                state,
                stuck_duration_secs: duration,
                transaction_id: None,
                urgency,
                can_recover,
            });
        } else {
            pending_balance = pending_balance.saturating_add(amount);
            pending_count += 1;
        }
    }

    let stuck_balance: u64 = stuck_proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, u64::saturating_add);
    let stuck_count = stuck_proofs.len();
    stuck_proofs.sort_compact_by(|a, b| {
        b.urgency
            .cmp(&a.urgency)
            .then_with(|| b.amount.cmp(&a.amount))
    });

    WalletHealthSnapshot {
        stats: WalletHealthStats {
            spendable_balance: spendable,
            pending_balance,
            pending_count,
            stuck_balance,
            stuck_count,
            stuck_proofs,
        },
        pending_sends,
        incomplete_saga_count,
    }
}

/// Reclaim an unclaimed **bearer** pending send via `Wallet::revoke_send()`,
/// then reconcile NIP-60 token events and `WALLET_TOKENS`.
///
/// Refuses P2PK / HTLC locked sends because `cdk-0.18.8`'s `SendSaga::revoke()`
/// performs an unsigned swap.
pub async fn reclaim_bearer_send(mint_url: &str, operation_id: uuid::Uuid) -> Result<u64, String> {
    use cdk_common::database::WalletDatabase;
    use cdk_common::wallet::{OperationData, SendSagaState, WalletSagaState};

    let norm_mint = normalize_mint_url(mint_url);
    let _lock_guard = try_acquire_mint_lock(&norm_mint)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", norm_mint))?;
    let localstore = SHARED_LOCALSTORE
        .peek()
        .clone()
        .ok_or_else(|| "Cashu localstore not initialized".to_string())?;
    let saga = localstore
        .get_saga(&operation_id)
        .await
        .map_err(|e| format!("Failed to read send saga: {}", e))?
        .ok_or_else(|| "Pending send saga not found (may already be settled)".to_string())?;
    if !matches!(
        saga.state,
        WalletSagaState::Send(SendSagaState::TokenCreated)
    ) {
        return Err("Operation is no longer a pending unclaimed send".to_string());
    }
    let reserved = localstore
        .get_reserved_proofs(&operation_id)
        .await
        .unwrap_or_default();
    let saga_proofs = match &saga.data {
        OperationData::Send(data) => data.proofs.as_deref(),
        _ => None,
    };
    if !is_send_saga_bearer(&reserved, saga_proofs) {
        return Err(
            "P2PK/locked sends cannot be revoked automatically; check claim status instead."
                .to_string(),
        );
    }

    let event_secrets_before = snapshot_mint_event_secrets(&norm_mint);
    let wallet = crate::stores::cashu_cdk_bridge::get_wallet(&norm_mint).await?;
    let reclaimed = wallet
        .revoke_send(operation_id)
        .await
        .map_err(|e| format!("Failed to reclaim unclaimed send: {}", e))?;
    let reclaimed_sats = u64::from(reclaimed);

    // Publish reclaimed unspent proofs to NIP-60 while keeping any other pending sends protected.
    let unit_str = wallet.unit.to_string();
    let non_spent = get_non_spent_proofs_for_mint(&norm_mint, wallet.unit.clone()).await?;
    let retained_secrets: std::collections::HashSet<String> = non_spent
        .unspent
        .iter()
        .map(|p| p.secret.to_string())
        .collect();
    let unspent_proof_data: Vec<ProofData> = non_spent
        .unspent
        .iter()
        .map(cdk_proof_to_proof_data)
        .collect();
    let mut replacement_tokens = build_preserved_non_unspent_tokens(
        &norm_mint,
        &unit_str,
        &event_secrets_before,
        &non_spent.non_unspent,
        &non_spent.protected_secrets,
    );
    let mut replacement_published = false;
    if !unspent_proof_data.is_empty() {
        let del_candidates = safe_nip09_deletion_event_ids(
            &event_secrets_before,
            &retained_secrets,
            &non_spent.protected_secrets,
            true,
        );
        let event_id = match super::events::publish_token_event(
            &norm_mint,
            &unit_str,
            &unspent_proof_data,
            del_candidates,
            None,
        )
        .await
        {
            Ok(id) => {
                replacement_published = true;
                id
            }
            Err(e) => {
                log::warn!(
                    "Reclaimed {} sats on {} but NIP-60 publish failed ({}); recording pending placeholder",
                    reclaimed_sats,
                    norm_mint,
                    e
                );
                format!("pending_{}", uuid::Uuid::new_v4())
            }
        };
        replacement_tokens.push(TokenData {
            event_id,
            mint: norm_mint.clone(),
            unit: unit_str,
            proofs: unspent_proof_data,
            created_at: now_secs(),
        });
    } else {
        replacement_published = true;
    }
    let safe_deletions = safe_nip09_deletion_event_ids(
        &event_secrets_before,
        &retained_secrets,
        &non_spent.protected_secrets,
        replacement_published,
    );
    let event_ids_to_replace: Vec<String> = event_secrets_before
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    if let Err(e) = super::signals::atomic_token_replace(replacement_tokens, &event_ids_to_replace)
    {
        log::warn!("Failed to replace WALLET_TOKENS after send reclaim: {}", e);
    } else {
        super::proofs::rebuild_proof_event_map();
    }
    let deleted: Vec<nostr::event::EventId> = safe_deletions
        .iter()
        .filter_map(|id| nostr::event::EventId::from_hex(id).ok())
        .collect();
    if !deleted.is_empty()
        && let Err(e) = super::events::publish_deletion_request(&deleted, "").await
    {
        log::warn!("Failed to queue deletion after send reclaim: {}", e);
    }
    let _ = crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
    recalculate_balance();
    Ok(reclaimed_sats)
}

/// Check whether a pending send (bearer or P2PK/nutzap) has been claimed at the mint
/// via `Wallet::check_send_status()`, reconciling wallet state if settled.
pub async fn check_pending_send_claim_status(
    mint_url: &str,
    operation_id: uuid::Uuid,
) -> Result<bool, String> {
    let norm_mint = normalize_mint_url(mint_url);
    let _lock_guard = try_acquire_mint_lock(&norm_mint)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", norm_mint))?;
    let wallet = crate::stores::cashu_cdk_bridge::get_wallet(&norm_mint).await?;
    let claimed = wallet
        .check_send_status(operation_id)
        .await
        .map_err(|e| format!("Failed to check send status: {}", e))?;
    let _ = crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
    recalculate_balance();
    Ok(claimed)
}

/// Health stats for UI display
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WalletHealthStats {
    pub spendable_balance: u64,
    pub pending_balance: u64,
    pub pending_count: usize,
    pub stuck_balance: u64,
    pub stuck_count: usize,
    pub stuck_proofs: Vec<StuckProofInfo>,
}
/// Recover stuck Reserved proofs by checking with mint first
///
/// SAFETY: Only recovers proofs that are:
/// 1. Older than RESERVED_TIMEOUT_SECS (10 minutes)
/// 2. NOT in PENDING_BY_MINT_SECRETS (not actively being processed)
/// 3. NOT part of an active transaction (checked via ACTIVE_OPERATIONS)
/// 4. Confirmed unspent by the mint
///
/// This prevents fund loss from recovering proofs that are actually in-flight.
pub async fn recover_reserved_proofs() -> ProofRecoveryResult {
    use super::signals::PENDING_BY_MINT_SECRETS;
    let stuck_proofs = detect_stuck_proofs(RESERVED_TIMEOUT_SECS);
    let reserved_stuck: Vec<_> = stuck_proofs
        .into_iter()
        .filter(|p| matches!(p.state, ProofState::Reserved))
        .collect();
    if reserved_stuck.is_empty() {
        return ProofRecoveryResult::default();
    }
    let mut safe_to_recover: Vec<_> = {
        let pending_secrets = PENDING_BY_MINT_SECRETS
            .read()
            .unwrap_or_else(|e| e.into_inner());
        reserved_stuck
            .into_iter()
            .filter(|p| !pending_secrets.contains_key(&p.secret))
            .collect()
    };
    {
        let in_flight = IN_FLIGHT_MELT_REQUESTS.read();
        let in_flight_secrets: std::collections::HashSet<&str> = in_flight
            .iter()
            .flat_map(|req| req.proofs_used.iter().map(|p| p.secret.as_str()))
            .collect();
        let before_count = safe_to_recover.len();
        safe_to_recover.retain(|p| !in_flight_secrets.contains(p.secret.as_str()));
        let filtered = before_count - safe_to_recover.len();
        if filtered > 0 {
            log::debug!("Excluded {} proofs from active melt operations", filtered);
        }
    }
    {
        let in_flight_sends = IN_FLIGHT_SEND_REQUESTS.read();
        let send_secrets: std::collections::HashSet<&str> = in_flight_sends
            .iter()
            .flat_map(|req| req.proof_secrets.iter().map(|s| s.as_str()))
            .collect();
        let before_count = safe_to_recover.len();
        safe_to_recover.retain(|p| !send_secrets.contains(p.secret.as_str()));
        let filtered = before_count - safe_to_recover.len();
        if filtered > 0 {
            log::debug!(
                "Excluded {} proofs from active send/swap operations",
                filtered
            );
        }
    }
    if safe_to_recover.is_empty() {
        log::debug!("All reserved proofs are still pending at mint or in active operations");
        return ProofRecoveryResult::default();
    }
    log::info!(
        "Checking {} timed-out reserved proofs with mints",
        safe_to_recover.len()
    );
    let mut result = ProofRecoveryResult::default();
    let proof_data_by_mint: std::collections::HashMap<String, Vec<ProofData>> = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        let mut by_mint: std::collections::HashMap<String, Vec<ProofData>> =
            std::collections::HashMap::new();
        for tracked in &safe_to_recover {
            for token in tokens.iter() {
                if super::utils::mint_matches(&token.mint, &tracked.mint_url) {
                    for proof in &token.proofs {
                        if proof.secret == tracked.secret {
                            by_mint
                                .entry(tracked.mint_url.clone())
                                .or_default()
                                .push(proof.clone());
                        }
                    }
                }
            }
        }
        by_mint
    };
    for (mint_url, proof_data) in proof_data_by_mint {
        let norm_mint = normalize_mint_url(&mint_url);
        let Some(_lock_guard) = try_acquire_mint_lock(&norm_mint) else {
            result
                .errors
                .push(format!("{}: operation already in progress", norm_mint));
            continue;
        };
        match check_and_recover_proofs(&norm_mint, proof_data).await {
            Ok(mint_result) => {
                result.recovered_count += mint_result.recovered_count;
                result.recovered_value += mint_result.recovered_value;
                result.spent_count += mint_result.spent_count;
                result.spent_value += mint_result.spent_value;
                let _ =
                    crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
            }
            Err(e) => {
                result.errors.push(format!("{}: {}", norm_mint, e));
            }
        }
    }
    if result.recovered_count > 0 || result.spent_count > 0 {
        recalculate_balance();
        log::info!(
            "Recovered {} reserved proofs worth {} sats (confirmed unspent by mint)",
            result.recovered_count,
            result.recovered_value
        );
    }
    result
}
/// Check PendingSpent proofs with mint and recover or mark spent
pub async fn recover_pending_spent_proofs() -> ProofRecoveryResult {
    let pending_spent = find_pending_spent_proofs();
    if pending_spent.is_empty() {
        return ProofRecoveryResult::default();
    }
    log::info!("Checking {} pending spent proofs", pending_spent.len());
    let mut result = ProofRecoveryResult::default();
    let mut by_mint: HashMap<String, Vec<ProofData>> = HashMap::new();
    for (mint, proof) in pending_spent {
        by_mint.entry(mint).or_default().push(proof);
    }
    for (mint_url, proofs) in by_mint {
        let norm_mint = normalize_mint_url(&mint_url);
        let Some(_lock_guard) = try_acquire_mint_lock(&norm_mint) else {
            result
                .errors
                .push(format!("{}: operation already in progress", norm_mint));
            continue;
        };
        match check_and_recover_proofs(&norm_mint, proofs).await {
            Ok(mint_result) => {
                result.recovered_count += mint_result.recovered_count;
                result.recovered_value += mint_result.recovered_value;
                result.spent_count += mint_result.spent_count;
                result.spent_value += mint_result.spent_value;
                let _ =
                    crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
            }
            Err(e) => {
                result.errors.push(format!("{}: {}", norm_mint, e));
            }
        }
    }
    recalculate_balance();
    result
}
/// Check proofs with mint and recover unspent ones
async fn check_and_recover_proofs(
    mint_url: &str,
    proofs: Vec<ProofData>,
) -> Result<ProofRecoveryResult, String> {
    let wallet = get_or_create_wallet(mint_url).await?;
    let conversion_results: Vec<_> = proofs
        .iter()
        .enumerate()
        .map(|(idx, p)| (idx, proof_data_to_cdk_proof(p)))
        .collect();
    let mut cdk_proofs = Vec::new();
    let mut conversion_errors = 0usize;
    for (idx, result) in conversion_results {
        match result {
            Ok(proof) => cdk_proofs.push(proof),
            Err(e) => {
                conversion_errors += 1;
                log::warn!("Failed to convert proof {} for recovery: {}", idx, e);
            }
        }
    }
    if conversion_errors > 0 {
        log::warn!(
            "Skipped {} proofs due to conversion errors",
            conversion_errors
        );
    }
    if cdk_proofs.is_empty() {
        return Ok(ProofRecoveryResult::default());
    }
    let states = wallet
        .check_proofs_spent(cdk_proofs.clone())
        .await
        .map_err(|e| format!("Failed to check proof states: {}", e))?;
    let mut recovered_secrets = Vec::new();
    let mut spent_secrets = Vec::new();
    let mut recovered_value = 0u64;
    let mut spent_value = 0u64;
    for (proof, state_opt) in super::utils::align_cdk_proof_states(&cdk_proofs, &states) {
        let Some(proof_state) = state_opt else {
            continue;
        };
        let secret_str = proof.secret.to_string();
        let amount = u64::from(proof.amount);
        match proof_state {
            cdk::nuts::State::Unspent => {
                recovered_secrets.push(secret_str);
                recovered_value += amount;
            }
            cdk::nuts::State::Spent => {
                spent_secrets.push(secret_str);
                spent_value += amount;
            }
            cdk::nuts::State::Pending | cdk::nuts::State::PendingSpent => {}
            cdk::nuts::State::Reserved => {
                // Log only a short prefix: browser-console logs outlive the
                // tab in some setups and get attached to bug reports — a
                // full proof secret is a spendable credential for whoever
                // holds it (recovery.rs already truncates the same way).
                let secret_prefix: String = proof.secret.to_string().chars().take(8).collect();
                log::warn!(
                    "Proof {}… is reserved at mint",
                    secret_prefix
                );
            }
        }
    }
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        for token in tokens.iter_mut() {
            if super::utils::mint_matches(&token.mint, mint_url) {
                for proof in token.proofs.iter_mut() {
                    if recovered_secrets.contains(&proof.secret) {
                        proof.state = ProofState::Unspent;
                        proof.transaction_id = None;
                        log::info!("Recovered proof: {} sats", proof.amount);
                    } else if spent_secrets.contains(&proof.secret) {
                        proof.state = ProofState::Spent;
                        log::info!("Confirmed spent proof: {} sats", proof.amount);
                    }
                }
            }
        }
        for token in tokens.iter_mut() {
            if super::utils::mint_matches(&token.mint, mint_url) {
                token.proofs.retain(|p| !spent_secrets.contains(&p.secret));
            }
        }
        tokens.retain(|t| !t.proofs.is_empty());
    }
    Ok(ProofRecoveryResult {
        recovered_count: recovered_secrets.len(),
        recovered_value,
        spent_count: spent_secrets.len(),
        spent_value,
        errors: Vec::new(),
    })
}
/// Run full proof & saga recovery across CDK localstore and NIP-60.
///
/// 1. Drives CDK `recover_incomplete_sagas()` (and releases orphaned mint-quote reservations)
/// 2. Checks all pending proofs at mints via CDK `check_all_pending_proofs()`
/// 3. Publishes any orphaned CDK proofs back to NIP-60 (`sync_orphaned_cdk_proofs_to_nostr()`)
/// 4. Runs legacy timeout-guarded reserved/pending-spent checks
/// 5. Reconciles `WALLET_TOKENS` and `WALLET_BALANCES` via `sync_wallet_state()`
pub async fn run_full_recovery() -> ProofRecoveryResult {
    log::info!("Running full proof and saga recovery");
    let saga_report = super::recovery::recover_cdk_sagas().await;
    let (_wallets_checked, _still_pending_sats) = super::recovery::check_cdk_orphan_proofs().await;
    let orphan_report = super::recovery::sync_orphaned_cdk_proofs_to_nostr()
        .await
        .unwrap_or_default();
    let reserved_result = recover_reserved_proofs().await;
    let pending_result = recover_pending_spent_proofs().await;
    if let Err(e) = crate::stores::cashu_cdk_bridge::sync_wallet_state().await {
        log::warn!("Failed to sync wallet state after full recovery: {}", e);
    }
    recalculate_balance();

    let total_recovered = reserved_result.recovered_count
        + pending_result.recovered_count
        + orphan_report.proofs_recovered
        + saga_report.recovered
        + saga_report.compensated;
    let total_recovered_value = reserved_result
        .recovered_value
        .saturating_add(pending_result.recovered_value)
        .saturating_add(orphan_report.sats_recovered);
    let total_spent = reserved_result.spent_count + pending_result.spent_count;
    let mut errors = [
        reserved_result.errors,
        pending_result.errors,
        orphan_report.errors,
    ]
    .concat();
    if saga_report.failed > 0 {
        errors.push(format!("{} saga recovery failure(s)", saga_report.failed));
    }
    if total_recovered > 0 || total_spent > 0 {
        log::info!(
            "Proof & saga recovery complete: {} recovered ({} sats), {} confirmed spent",
            total_recovered,
            total_recovered_value,
            total_spent
        );
    }
    ProofRecoveryResult {
        recovered_count: total_recovered,
        recovered_value: total_recovered_value,
        spent_count: total_spent,
        spent_value: reserved_result
            .spent_value
            .saturating_add(pending_result.spent_value),
        errors,
    }
}
/// Recalculate and update wallet balance
pub(crate) fn recalculate_balance() {
    super::signals::update_wallet_balances();
}
/// Calculate urgency level based on how long proof has been stuck
///
/// Thresholds (checked in descending order, inclusive boundaries):
/// - >= 1800s (30 min, PENDING_SPENT_TIMEOUT_DEFAULT) = Critical
/// - >= 600s (10 min, RESERVED_TIMEOUT_SECS) = High
/// - >= 300s (5 min, TRANSACTION_TIMEOUT_SECS) = Warning
/// - < 300s = Normal
fn calculate_urgency(duration_secs: u64) -> UrgencyLevel {
    if duration_secs >= PENDING_SPENT_TIMEOUT_DEFAULT {
        UrgencyLevel::Critical
    } else if duration_secs >= RESERVED_TIMEOUT_SECS {
        UrgencyLevel::High
    } else if duration_secs >= TRANSACTION_TIMEOUT_SECS {
        UrgencyLevel::Warning
    } else {
        UrgencyLevel::Normal
    }
}
/// Determine if a proof can be recovered based on its state and duration
fn can_recover_proof(state: ProofState, duration_secs: u64) -> bool {
    match state {
        ProofState::PendingSpent => duration_secs >= PENDING_SPENT_TIMEOUT_DEFAULT,
        _ => duration_secs >= RESERVED_TIMEOUT_SECS,
    }
}
/// Get comprehensive wallet health stats for UI
///
/// Returns stats about pending and stuck proofs, categorized by urgency.
/// Proofs are considered "stuck" if they've been pending longer than TRANSACTION_TIMEOUT_SECS.
pub fn get_wallet_health_stats() -> WalletHealthStats {
    let now = now_secs();
    let spendable = crate::stores::cashu_cdk_bridge::WALLET_BALANCES
        .read()
        .available;
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut pending_balance = 0u64;
    let mut pending_count = 0usize;
    let mut stuck_proofs = Vec::new();
    for token in tokens.iter() {
        for proof in &token.proofs {
            if proof.state.is_pending() {
                let duration = proof
                    .state_set_at
                    .map(|t| now.saturating_sub(t))
                    .unwrap_or(0);
                let urgency = calculate_urgency(duration);
                let can_recover = can_recover_proof(proof.state, duration);
                if duration > TRANSACTION_TIMEOUT_SECS {
                    stuck_proofs.push(StuckProofInfo {
                        hashed_id: hash_proof_id(&proof.secret),
                        mint_url: token.mint.clone(),
                        amount: proof.amount,
                        state: proof.state,
                        stuck_duration_secs: duration,
                        transaction_id: proof.transaction_id,
                        urgency,
                        can_recover,
                    });
                } else {
                    pending_balance = pending_balance.saturating_add(proof.amount);
                    pending_count += 1;
                }
            }
        }
    }
    let stuck_balance: u64 = stuck_proofs.iter().map(|p| p.amount).sum();
    let stuck_count = stuck_proofs.len();
    stuck_proofs.sort_compact_by(|a, b| {
        b.urgency
            .cmp(&a.urgency)
            .then_with(|| b.amount.cmp(&a.amount))
    });
    WalletHealthStats {
        spendable_balance: spendable,
        pending_balance,
        pending_count,
        stuck_balance,
        stuck_count,
        stuck_proofs,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn test_recovery_result_default() {
        let result = ProofRecoveryResult::default();
        assert_eq!(result.recovered_count, 0);
        assert_eq!(result.recovered_value, 0);
    }

    #[test]
    fn send_saga_bearer_detection_distinguishes_bearer_from_p2pk() {
        let mint_url = cdk::mint_url::MintUrl::from_str("https://mint.example.com").unwrap();
        let keyset_id = cdk::nuts::Id::from_str("009a1f293253e41e").unwrap();
        let c = cdk::nuts::PublicKey::from_hex(
            "0203eaee4db749b0fc7c49870d082024b2c31d889f9bc3b32473d4f1dfa3625788",
        )
        .unwrap();

        let bearer_proof = cdk::nuts::Proof::new(
            cdk::Amount::from(10),
            keyset_id,
            cdk::secret::Secret::generate(),
            c,
        );
        let bearer_info = cdk::types::ProofInfo::new(
            bearer_proof.clone(),
            mint_url.clone(),
            cdk::nuts::State::PendingSpent,
            cdk::nuts::CurrencyUnit::Sat,
        )
        .unwrap();
        assert!(is_send_saga_bearer(&[bearer_info], Some(&[bearer_proof])));

        let p2pk_nut10 = cdk::nuts::nut10::Secret::new(
            cdk::nuts::nut10::Kind::P2PK,
            cdk::nuts::nut10::SecretData::new(c.to_hex(), None::<Vec<Vec<String>>>),
        );
        let p2pk_secret: cdk::secret::Secret = p2pk_nut10.try_into().unwrap();
        let p2pk_proof = cdk::nuts::Proof::new(cdk::Amount::from(10), keyset_id, p2pk_secret, c);
        let p2pk_info = cdk::types::ProofInfo::new(
            p2pk_proof.clone(),
            mint_url,
            cdk::nuts::State::PendingSpent,
            cdk::nuts::CurrencyUnit::Sat,
        )
        .unwrap();
        assert!(!is_send_saga_bearer(
            &[p2pk_info],
            Some(std::slice::from_ref(&p2pk_proof)),
        ));
        assert!(!is_send_saga_bearer(&[], Some(&[p2pk_proof])));
    }
}
