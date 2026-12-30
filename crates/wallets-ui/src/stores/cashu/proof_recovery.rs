//! Proof State Recovery
use super::engine_client;
use super::internal::{
    build_preserved_non_unspent_tokens, ensure_mint_in_engine, get_non_spent_proofs_for_mint,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
};
use super::proofs::{dto_to_proof_data, proof_data_to_dto};
use super::signals::{
    try_acquire_mint_lock, IN_FLIGHT_MELT_REQUESTS, IN_FLIGHT_SEND_REQUESTS, WALLET_TOKENS,
};
use super::types::{
    ProofData, ProofState, TokenData, WalletTokensStoreStoreExt, IN_FLIGHT_MELT_TIMEOUT_SECS,
    PENDING_SPENT_TIMEOUT_SECS, RESERVED_PROOF_TIMEOUT_SECS,
};
use super::utils::normalize_mint_url;
use crate::platform::timestamp::now_secs;
use crate::stores::cashu_cdk_bridge;
use dioxus::prelude::{ReadableExt, WritableExt};
use nostrblue_protocol::cashu_types::{
    cashu_secret_to_y_hex, CashuCurrencyUnit, CashuProofDto, CashuProofState, CashuWorkerRequest,
    CashuWorkerResponse,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::{HashMap, HashSet};

pub const RESERVED_TIMEOUT_SECS: u64 = RESERVED_PROOF_TIMEOUT_SECS;
pub const PENDING_SPENT_TIMEOUT_DEFAULT: u64 = PENDING_SPENT_TIMEOUT_SECS;
pub const TRANSACTION_TIMEOUT_SECS: u64 = IN_FLIGHT_MELT_TIMEOUT_SECS;

#[derive(Debug, Clone)]
pub struct TrackedProofState {
    pub secret: String,
    pub state: ProofState,
    pub mint_url: String,
}

fn collect_in_flight_timestamps_by_secret() -> HashMap<String, u64> {
    let mut map = HashMap::new();
    for req in IN_FLIGHT_MELT_REQUESTS.peek().iter() {
        for p in &req.proofs_used {
            map.insert(p.secret.clone(), req.created_at);
        }
    }
    for req in IN_FLIGHT_SEND_REQUESTS.peek().iter() {
        for s in &req.proof_secrets {
            map.insert(s.clone(), req.created_at);
        }
    }
    map
}

/// Derive the best available timestamp for a pending proof even when
/// `proof.state_set_at` was never populated (falling back to tracked in-flight
/// operation start time, then the owning token's `created_at`).
fn effective_pending_timestamp(
    proof: &ProofData,
    token_created_at: u64,
    in_flight_ts_by_secret: &HashMap<String, u64>,
) -> Option<u64> {
    proof
        .state_set_at
        .or_else(|| in_flight_ts_by_secret.get(&proof.secret).copied())
        .or_else(|| (token_created_at > 0).then_some(token_created_at))
}

/// Only `Reserved` and `Pending` proofs may ever be reverted to `Unspent`
/// locally after a mint NUT-07 `Unspent` check. `PendingSpent` proofs belong
/// to an external bearer/send token and MUST NEVER be flipped locally to
/// `Unspent` — they must be reclaimed atomically via `wallet.revoke_send` swap.
fn allow_local_unspent_revert_for_state(state: ProofState) -> bool {
    matches!(state, ProofState::Reserved | ProofState::Pending)
}

pub fn detect_stuck_proofs(timeout_secs: u64) -> Vec<TrackedProofState> {
    let now = now_secs();
    let in_flight_ts = collect_in_flight_timestamps_by_secret();
    let mut stuck_proofs = Vec::new();
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    for token in tokens.iter() {
        for proof in &token.proofs {
            if proof.state.is_pending() {
                let is_stuck = match effective_pending_timestamp(proof, token.created_at, &in_flight_ts) {
                    Some(set_at) => now.saturating_sub(set_at) > timeout_secs,
                    None => matches!(proof.state, ProofState::Reserved | ProofState::Pending),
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

#[derive(Debug, Clone, Default)]
pub struct ProofRecoveryResult {
    pub recovered_count: usize,
    pub recovered_value: u64,
    pub spent_count: usize,
    pub spent_value: u64,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UrgencyLevel {
    Normal,
    Warning,
    High,
    Critical,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StuckProofInfo {
    pub hashed_id: String,
    pub mint_url: String,
    pub amount: u64,
    pub state: ProofState,
    pub stuck_duration_secs: u64,
    pub transaction_id: Option<u64>,
    pub urgency: UrgencyLevel,
    pub can_recover: bool,
}

fn hash_proof_id(secret: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())[..16].to_string()
}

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

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WalletHealthSnapshot {
    pub stats: WalletHealthStats,
    pub pending_sends: Vec<PendingSendInfo>,
    pub incomplete_saga_count: usize,
}

/// Load authoritative wallet health stats and pending send sagas from the Cashu engine.
pub async fn load_wallet_health_snapshot() -> WalletHealthSnapshot {
    let spendable = cashu_cdk_bridge::WALLET_BALANCES.peek().available;
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return WalletHealthSnapshot {
            stats: get_wallet_health_stats(),
            pending_sends: Vec::new(),
            incomplete_saga_count: 0,
        };
    }

    let snapshot = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::LoadWalletHealthSnapshot,
    )
    .await
    {
        Ok(CashuWorkerResponse::HealthSnapshot { snapshot }) => snapshot,
        Ok(_) => {
            return WalletHealthSnapshot {
                stats: get_wallet_health_stats(),
                pending_sends: Vec::new(),
                incomplete_saga_count: 0,
            };
        }
        Err(e) => {
            log::warn!("WalletHealth: failed to load snapshot: {}", e);
            return WalletHealthSnapshot {
                stats: get_wallet_health_stats(),
                pending_sends: Vec::new(),
                incomplete_saga_count: 0,
            };
        }
    };

    let now = now_secs();
    let incomplete_saga_count = snapshot.incomplete_saga_count;
    let mut pending_sends: Vec<PendingSendInfo> = snapshot
        .pending_sends
        .into_iter()
        .filter_map(|s| {
            let op_id = uuid::Uuid::parse_str(&s.operation_id).ok()?;
            Some(PendingSendInfo {
                operation_id: op_id,
                mint_url: normalize_mint_url(&s.mint_url),
                amount_sats: s.amount_sats,
                memo: s.memo,
                created_at: s.created_at,
                age_secs: now.saturating_sub(s.created_at),
                is_bearer: s.is_bearer,
            })
        })
        .collect();
    pending_sends.sort_compact_by_key(|a| std::cmp::Reverse(a.age_secs));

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

    let mut pending_balance = 0u64;
    let mut pending_count = 0usize;
    let mut stuck_proofs = Vec::new();

    for info in snapshot.non_unspent_proofs {
        let state = match info.state {
            CashuProofState::Reserved => ProofState::Reserved,
            CashuProofState::Pending => ProofState::Pending,
            CashuProofState::PendingSpent => ProofState::PendingSpent,
            CashuProofState::Unspent | CashuProofState::Spent => continue,
        };
        let secret = info.proof.secret;
        let amount = info.proof.amount;
        let mint_url = normalize_mint_url(&info.mint_url);
        let created_ts = info
            .used_by_operation
            .as_deref()
            .and_then(|op_id| snapshot.saga_created_at.get(op_id).copied())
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

/// Reclaim an unclaimed bearer pending send via `RevokeSend`, then reconcile NIP-60.
pub async fn reclaim_bearer_send(mint_url: &str, operation_id: uuid::Uuid) -> Result<u64, String> {
    let norm_mint = normalize_mint_url(mint_url);
    let _lock_guard = try_acquire_mint_lock(&norm_mint)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", norm_mint))?;
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err("Cashu localstore not initialized".to_string());
    }
    let event_secrets_before = snapshot_mint_event_secrets(&norm_mint, "sat");
    let reclaimed_sats = match engine_client::call_cashu_engine_str(CashuWorkerRequest::RevokeSend {
        mint_url: norm_mint.clone(),
        operation_id: operation_id.to_string(),
    })
    .await?
    {
        CashuWorkerResponse::U64 { value } => value,
        other => return Err(format!("Unexpected response revoking send: {other:?}")),
    };

    let unit_str = "sat".to_string();
    let non_spent = get_non_spent_proofs_for_mint(&norm_mint, CashuCurrencyUnit::Sat).await?;
    let retained_secrets: std::collections::HashSet<String> = non_spent
        .unspent
        .iter()
        .map(|p| p.secret.clone())
        .collect();
    let mut replacement_tokens = build_preserved_non_unspent_tokens(
        &norm_mint,
        &unit_str,
        &event_secrets_before,
        &non_spent.non_unspent,
        &non_spent.protected_secrets,
    );
    let mut replacement_published = false;
    if !non_spent.unspent.is_empty() {
        let del_candidates = safe_nip09_deletion_event_ids(
            &event_secrets_before,
            &retained_secrets,
            &non_spent.protected_secrets,
            true,
        );
        let event_id = match super::events::publish_token_event(
            &norm_mint,
            &unit_str,
            &non_spent.unspent,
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
            proofs: non_spent.unspent,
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
    if !safe_deletions.is_empty()
        && let Err(e) =
            super::events::publish_token_deletion(&safe_deletions, "Reclaimed send token").await
    {
        log::warn!("Failed to queue deletion after send reclaim: {}", e);
    }
    let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
    recalculate_balance();
    Ok(reclaimed_sats)
}

/// Check whether a pending send has been claimed at the mint.
pub async fn check_pending_send_claim_status(
    mint_url: &str,
    operation_id: uuid::Uuid,
) -> Result<bool, String> {
    let norm_mint = normalize_mint_url(mint_url);
    let _lock_guard = try_acquire_mint_lock(&norm_mint)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", norm_mint))?;
    let claimed = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckSendStatus {
        mint_url: norm_mint.clone(),
        operation_id: operation_id.to_string(),
    })
    .await
    .map_err(|e| format!("Failed to check send status: {}", e))?
    {
        CashuWorkerResponse::SendClaimed { claimed } => claimed,
        other => return Err(format!("Unexpected response checking send status: {other:?}")),
    };
    let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
    recalculate_balance();
    Ok(claimed)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WalletHealthStats {
    pub spendable_balance: u64,
    pub pending_balance: u64,
    pub pending_count: usize,
    pub stuck_balance: u64,
    pub stuck_count: usize,
    pub stuck_proofs: Vec<StuckProofInfo>,
}

pub async fn recover_reserved_proofs() -> ProofRecoveryResult {
    use super::signals::PENDING_BY_MINT_SECRETS;
    let now = now_secs();
    let mut candidates_by_mint: HashMap<String, Vec<ProofData>> = HashMap::new();
    let mut seen_secrets: HashSet<String> = HashSet::new();

    // 1. Authoritative source: CDK localstore reserved/pending proofs without an active
    //    incomplete saga (or exceeding RESERVED_TIMEOUT_SECS).
    if cashu_cdk_bridge::is_wallet_engine_ready()
        && let Ok(CashuWorkerResponse::HealthSnapshot { snapshot }) =
            engine_client::call_cashu_engine_str(CashuWorkerRequest::LoadWalletHealthSnapshot)
                .await
    {
        for info in snapshot.non_unspent_proofs {
            if !matches!(
                info.state,
                CashuProofState::Reserved | CashuProofState::Pending
            ) {
                continue;
            }
            let age_exceeds = info
                .used_by_operation
                .as_deref()
                .and_then(|op_id| snapshot.saga_created_at.get(op_id).copied())
                .is_some_and(|ts| now.saturating_sub(ts) > RESERVED_TIMEOUT_SECS);
            let orphaned = info.used_by_operation.is_none();
            if !(orphaned || age_exceeds) {
                continue;
            }
            let mut proof = dto_to_proof_data(&info.proof);
            proof.state = match info.state {
                CashuProofState::Reserved => ProofState::Reserved,
                _ => ProofState::Pending,
            };
            if seen_secrets.insert(proof.secret.clone()) {
                candidates_by_mint
                    .entry(normalize_mint_url(&info.mint_url))
                    .or_default()
                    .push(proof);
            }
        }
    }

    // 2. Supplement with any stuck Reserved proofs tracked in WALLET_TOKENS.
    let stuck_proofs = detect_stuck_proofs(RESERVED_TIMEOUT_SECS);
    let reserved_stuck: Vec<_> = stuck_proofs
        .into_iter()
        .filter(|p| matches!(p.state, ProofState::Reserved))
        .collect();
    if !reserved_stuck.is_empty() {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        for tracked in &reserved_stuck {
            for token in tokens.iter() {
                if super::utils::mint_matches(&token.mint, &tracked.mint_url) {
                    for proof in &token.proofs {
                        if proof.secret == tracked.secret
                            && seen_secrets.insert(proof.secret.clone())
                        {
                            candidates_by_mint
                                .entry(normalize_mint_url(&tracked.mint_url))
                                .or_default()
                                .push(proof.clone());
                        }
                    }
                }
            }
        }
    }

    if candidates_by_mint.is_empty() {
        return ProofRecoveryResult::default();
    }

    // Exclude proofs currently tracked as pending at the mint or in active local operations.
    let excluded_secrets: HashSet<String> = {
        let mut excluded = HashSet::new();
        {
            let pending_secrets = PENDING_BY_MINT_SECRETS
                .read()
                .unwrap_or_else(|e| e.into_inner());
            excluded.extend(pending_secrets.keys().cloned());
        }
        for req in IN_FLIGHT_MELT_REQUESTS.peek().iter() {
            for p in &req.proofs_used {
                excluded.insert(p.secret.clone());
            }
        }
        for req in IN_FLIGHT_SEND_REQUESTS.peek().iter() {
            excluded.extend(req.proof_secrets.iter().cloned());
        }
        excluded
    };

    let mut proof_data_by_mint: HashMap<String, Vec<ProofData>> = HashMap::new();
    for (mint_url, proofs) in candidates_by_mint {
        let filtered: Vec<ProofData> = proofs
            .into_iter()
            .filter(|p| !excluded_secrets.contains(&p.secret))
            .collect();
        if !filtered.is_empty() {
            proof_data_by_mint.insert(mint_url, filtered);
        }
    }

    if proof_data_by_mint.is_empty() {
        log::debug!("All reserved proofs are still pending at mint or in active operations");
        return ProofRecoveryResult::default();
    }

    let total_candidates: usize = proof_data_by_mint.values().map(Vec::len).sum();
    log::info!(
        "Checking {} orphaned/timed-out reserved proofs with mints",
        total_candidates
    );
    let mut result = ProofRecoveryResult::default();
    for (mint_url, proof_data) in proof_data_by_mint {
        let norm_mint = normalize_mint_url(&mint_url);
        let Some(_lock_guard) = try_acquire_mint_lock(&norm_mint) else {
            result
                .errors
                .push(format!("{}: operation already in progress", norm_mint));
            continue;
        };
        match check_and_recover_proofs(&norm_mint, proof_data, true).await {
            Ok(mint_result) => {
                result.recovered_count += mint_result.recovered_count;
                result.recovered_value += mint_result.recovered_value;
                result.spent_count += mint_result.spent_count;
                result.spent_value += mint_result.spent_value;
                let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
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

/// Reconcile `PendingSpent` proofs against CDK pending send sagas and mint NUT-07 state.
///
/// Safety invariant: NEVER locally flip `PendingSpent -> Unspent` when a mint
/// reports `Unspent`, because the external recipient may still hold the bearer
/// token and redeem it at any time. Tracked pending sends are checked via
/// `CheckSendStatus` (cleaning up claimed sends and leaving unclaimed sends for
/// explicit user revocation via [`reclaim_bearer_send`] / `wallet.revoke_send`);
/// orphaned `PendingSpent` proofs are checked via NUT-07 solely to prune
/// confirmed `Spent` proofs.
pub async fn recover_pending_spent_proofs() -> ProofRecoveryResult {
    let mut result = ProofRecoveryResult::default();
    let mut checked_pending_send_ops: HashSet<String> = HashSet::new();
    let mut orphaned_by_mint: HashMap<String, Vec<ProofData>> = HashMap::new();
    let mut seen_secrets: HashSet<String> = HashSet::new();

    if cashu_cdk_bridge::is_wallet_engine_ready()
        && let Ok(CashuWorkerResponse::HealthSnapshot { snapshot }) =
            engine_client::call_cashu_engine_str(CashuWorkerRequest::LoadWalletHealthSnapshot)
                .await
    {
        for send in snapshot.pending_sends {
            let norm_mint = normalize_mint_url(&send.mint_url);
            checked_pending_send_ops.insert(send.operation_id.clone());
            let Some(_lock_guard) = try_acquire_mint_lock(&norm_mint) else {
                result
                    .errors
                    .push(format!("{}: operation already in progress", norm_mint));
                continue;
            };
            match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckSendStatus {
                mint_url: norm_mint.clone(),
                operation_id: send.operation_id.clone(),
            })
            .await
            {
                Ok(CashuWorkerResponse::SendClaimed { claimed: true }) => {
                    result.spent_count += 1;
                    result.spent_value = result.spent_value.saturating_add(send.amount_sats);
                    let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
                }
                Ok(CashuWorkerResponse::SendClaimed { claimed: false }) => {
                    log::debug!(
                        "Pending send {} ({} sats at {}) is still unclaimed at mint; awaiting recipient claim or explicit revoke_send swap",
                        send.operation_id,
                        send.amount_sats,
                        norm_mint
                    );
                }
                Ok(other) => {
                    result.errors.push(format!(
                        "{}: unexpected CheckSendStatus response: {other:?}",
                        norm_mint
                    ));
                }
                Err(e) => {
                    result
                        .errors
                        .push(format!("{}: failed checking send status: {}", norm_mint, e));
                }
            }
        }

        // Collect any orphaned PendingSpent proofs not bound to a tracked send saga.
        for info in snapshot.non_unspent_proofs {
            if info.state != CashuProofState::PendingSpent {
                continue;
            }
            if let Some(ref op_id) = info.used_by_operation
                && checked_pending_send_ops.contains(op_id)
            {
                continue;
            }
            let mut proof = dto_to_proof_data(&info.proof);
            proof.state = ProofState::PendingSpent;
            if seen_secrets.insert(proof.secret.clone()) {
                orphaned_by_mint
                    .entry(normalize_mint_url(&info.mint_url))
                    .or_default()
                    .push(proof);
            }
        }
    }

    // Also inspect any PendingSpent proofs lingering in WALLET_TOKENS.
    for (mint, proof) in find_pending_spent_proofs() {
        if seen_secrets.insert(proof.secret.clone()) {
            orphaned_by_mint
                .entry(normalize_mint_url(&mint))
                .or_default()
                .push(proof);
        }
    }

    if !orphaned_by_mint.is_empty() {
        let count: usize = orphaned_by_mint.values().map(Vec::len).sum();
        log::info!(
            "Checking {} orphaned PendingSpent proofs via NUT-07 (spent-cleanup only; no unsafe local Unspent flip)",
            count
        );
        for (mint_url, proofs) in orphaned_by_mint {
            let norm_mint = normalize_mint_url(&mint_url);
            let Some(_lock_guard) = try_acquire_mint_lock(&norm_mint) else {
                result
                    .errors
                    .push(format!("{}: operation already in progress", norm_mint));
                continue;
            };
            // NEVER allow local PendingSpent -> Unspent revert (`allow_local_unspent_revert = false`).
            match check_and_recover_proofs(&norm_mint, proofs, false).await {
                Ok(mint_result) => {
                    result.spent_count += mint_result.spent_count;
                    result.spent_value = result
                        .spent_value
                        .saturating_add(mint_result.spent_value);
                    let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
                }
                Err(e) => {
                    result.errors.push(format!("{}: {}", norm_mint, e));
                }
            }
        }
    }

    recalculate_balance();
    result
}

async fn check_and_recover_proofs(
    mint_url: &str,
    proofs: Vec<ProofData>,
    allow_local_unspent_revert: bool,
) -> Result<ProofRecoveryResult, String> {
    if proofs.is_empty() {
        return Ok(ProofRecoveryResult::default());
    }
    let norm_mint = normalize_mint_url(mint_url);
    ensure_mint_in_engine(&norm_mint).await?;
    let dtos: Vec<CashuProofDto> = proofs.iter().map(proof_data_to_dto).collect();
    let states = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckProofsSpent {
        mint_url: norm_mint.clone(),
        proofs: dtos,
        fallback_individual: false,
    })
    .await
    .map_err(|e| format!("Failed to check proof states: {}", e))?
    {
        CashuWorkerResponse::ProofStates { states } => states,
        other => return Err(format!("Unexpected response checking proof states: {other:?}")),
    };
    let mut recovered_secrets: HashSet<String> = HashSet::new();
    let mut recovered_ys: Vec<String> = Vec::new();
    let mut spent_secrets: HashSet<String> = HashSet::new();
    let mut spent_ys: Vec<String> = Vec::new();
    let mut recovered_value = 0u64;
    let mut spent_value = 0u64;
    for (proof, state_opt) in
        super::utils::align_proof_states_by_y(&proofs, |p| p.secret.as_str(), &states)
    {
        let Some(proof_state) = state_opt else {
            continue;
        };
        match proof_state {
            CashuProofState::Unspent => {
                if allow_local_unspent_revert && allow_local_unspent_revert_for_state(proof.state) {
                    if let Ok(y) = cashu_secret_to_y_hex(&proof.secret) {
                        recovered_ys.push(y);
                    }
                    recovered_secrets.insert(proof.secret.clone());
                    recovered_value = recovered_value.saturating_add(proof.amount);
                } else {
                    log::debug!(
                        "Mint reports PendingSpent proof ({} sats) still unspent; refusing unsafe local flip to Unspent (requires mint swap / revoke_send)",
                        proof.amount
                    );
                }
            }
            CashuProofState::Spent => {
                if let Ok(y) = cashu_secret_to_y_hex(&proof.secret) {
                    spent_ys.push(y);
                }
                spent_secrets.insert(proof.secret.clone());
                spent_value = spent_value.saturating_add(proof.amount);
            }
            CashuProofState::Pending | CashuProofState::PendingSpent => {}
            CashuProofState::Reserved => {
                let secret_prefix: String = proof.secret.chars().take(8).collect();
                log::warn!("Proof {}… is reserved at mint", secret_prefix);
            }
        }
    }

    // Persist state updates to CDK localstore so sync_wallet_state_for_mint reflects them.
    if !recovered_ys.is_empty()
        && let Err(e) =
            engine_client::call_cashu_engine_str(CashuWorkerRequest::RevertProofsUnspentInDb {
                mint_url: norm_mint.clone(),
                y_hexes: recovered_ys,
            })
            .await
    {
        return Err(format!("Failed reverting reserved proofs in localstore: {e}"));
    }
    if !spent_ys.is_empty()
        && let Err(e) =
            engine_client::call_cashu_engine_str(CashuWorkerRequest::MarkProofsSpentInDb {
                mint_url: norm_mint.clone(),
                y_hexes: spent_ys,
            })
            .await
    {
        log::warn!("Failed marking confirmed spent proofs in localstore: {e}");
    }

    if !recovered_secrets.is_empty() || !spent_secrets.is_empty() {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        for token in tokens.iter_mut() {
            if super::utils::mint_matches(&token.mint, &norm_mint) {
                for proof in token.proofs.iter_mut() {
                    if recovered_secrets.contains(&proof.secret)
                        && allow_local_unspent_revert_for_state(proof.state)
                    {
                        proof.state = ProofState::Unspent;
                        proof.transaction_id = None;
                        log::info!("Recovered reserved proof: {} sats", proof.amount);
                    } else if spent_secrets.contains(&proof.secret) {
                        proof.state = ProofState::Spent;
                        log::info!("Confirmed spent proof: {} sats", proof.amount);
                    }
                }
            }
        }
        for token in tokens.iter_mut() {
            if super::utils::mint_matches(&token.mint, &norm_mint) {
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

pub async fn run_full_recovery() -> ProofRecoveryResult {
    log::info!("Running full proof and saga recovery");
    let saga_report = super::recovery::recover_cdk_sagas().await;
    let (_wallets_checked, _still_pending_sats) = super::recovery::check_cdk_orphan_proofs().await;
    let orphan_report = super::recovery::sync_orphaned_cdk_proofs_to_nostr()
        .await
        .unwrap_or_default();
    let reserved_result = recover_reserved_proofs().await;
    let pending_result = recover_pending_spent_proofs().await;
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state().await {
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

pub(crate) fn recalculate_balance() {
    super::signals::update_wallet_balances();
}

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

fn can_recover_proof(state: ProofState, duration_secs: u64) -> bool {
    match state {
        ProofState::PendingSpent => duration_secs >= PENDING_SPENT_TIMEOUT_DEFAULT,
        _ => duration_secs >= RESERVED_TIMEOUT_SECS,
    }
}

pub fn get_wallet_health_stats() -> WalletHealthStats {
    let now = now_secs();
    let in_flight_ts = collect_in_flight_timestamps_by_secret();
    let spendable = cashu_cdk_bridge::WALLET_BALANCES.read().available;
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut pending_balance = 0u64;
    let mut pending_count = 0usize;
    let mut stuck_proofs = Vec::new();
    for token in tokens.iter() {
        for proof in &token.proofs {
            if proof.state.is_pending() {
                let effective_ts =
                    effective_pending_timestamp(proof, token.created_at, &in_flight_ts);
                let duration = effective_ts.map(|t| now.saturating_sub(t)).unwrap_or(0);
                let orphaned = effective_ts.is_none()
                    && matches!(proof.state, ProofState::Reserved | ProofState::Pending);
                let urgency = if orphaned {
                    UrgencyLevel::High
                } else {
                    calculate_urgency(duration)
                };
                let can_recover = orphaned || can_recover_proof(proof.state, duration);
                if orphaned || duration > TRANSACTION_TIMEOUT_SECS {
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

    #[test]
    fn test_recovery_result_default() {
        let result = ProofRecoveryResult::default();
        assert_eq!(result.recovered_count, 0);
        assert_eq!(result.recovered_value, 0);
    }

    #[test]
    fn pending_spent_never_allows_local_unspent_revert() {
        assert!(!allow_local_unspent_revert_for_state(
            ProofState::PendingSpent
        ));
        assert!(!allow_local_unspent_revert_for_state(ProofState::Spent));
        assert!(!allow_local_unspent_revert_for_state(ProofState::Unspent));
        assert!(allow_local_unspent_revert_for_state(ProofState::Reserved));
        assert!(allow_local_unspent_revert_for_state(ProofState::Pending));
    }

    #[test]
    fn effective_pending_timestamp_falls_back_when_state_set_at_is_none() {
        let mut proof = ProofData {
            id: "009a1f293253e41e".to_string(),
            amount: 100,
            secret: "sec-1".to_string(),
            c: "02".to_string(),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: ProofState::Reserved,
            transaction_id: None,
            state_set_at: None,
        };
        let mut in_flight = HashMap::new();
        in_flight.insert("sec-1".to_string(), 1_700_000_500);

        // Prefers in-flight map over token.created_at when state_set_at is None
        assert_eq!(
            effective_pending_timestamp(&proof, 1_700_000_100, &in_flight),
            Some(1_700_000_500)
        );
        // Falls back to token.created_at when not in in-flight map
        assert_eq!(
            effective_pending_timestamp(&proof, 1_700_000_100, &HashMap::new()),
            Some(1_700_000_100)
        );
        // Prefers explicit state_set_at when populated
        proof.state_set_at = Some(1_700_000_900);
        assert_eq!(
            effective_pending_timestamp(&proof, 1_700_000_100, &in_flight),
            Some(1_700_000_900)
        );
    }
}
