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

/// Refresh wallet data by re-fetching tokens and history from Nostr
pub async fn refresh_wallet() -> Result<(), String> {
    if !is_wallet_initialized() {
        return Err("Wallet not initialized".to_string());
    }
    log::info!("Refreshing wallet data");
    fetch_tokens().await?;
    if let Err(e) = inject_nip60_proofs_to_cdk().await {
        log::warn!("Failed to inject refreshed proofs to CDK: {}", e);
    }
    fetch_history().await?;
    Ok(())
}
/// Sync local proof states with all mints (NUT-07)
///
/// This function validates proof states with each mint to detect proofs that
/// were spent elsewhere. Wrapper around sync_state_with_all_mints.
pub async fn sync_proofs_with_mints() -> Result<SyncResult, String> {
    if !is_wallet_initialized() {
        return Ok(SyncResult::default());
    }
    sync_state_with_all_mints().await.map_err(|e| e.to_string())
}
/// Cleanup spent proofs for a specific mint
///
/// Checks proof states at the mint and removes spent/reserved/pending proofs.
/// The lock is acquired internally by sync_state_with_mint.
pub async fn cleanup_spent_proofs(mint_url: String) -> Result<(usize, u64), String> {
    let result = sync_state_with_mint(&mint_url)
        .await
        .map_err(|e| e.to_string())?;
    Ok((result.proofs_cleaned, result.sats_cleaned))
}
/// Convert a batch of proofs, keeping positions aligned with `batch`.
///
/// A failed conversion is recorded as `None` in that proof's slot (and logged)
/// rather than dropped, so no later step can shift a state onto a different
/// proof. Pure: no runtime or network access.
pub(super) fn convert_batch(batch: &[ProofData]) -> Vec<Option<cdk::nuts::Proof>> {
    batch
        .iter()
        .map(|p| match proof_data_to_cdk_proof(p) {
            Ok(cdk_proof) => Some(cdk_proof),
            Err(e) => {
                log::warn!(
                    "Skipping proof with malformed data in mint sync ({} sats): {}",
                    p.amount,
                    e
                );
                None
            }
        })
        .collect()
}
/// Align the mint's NUT-07 reply with the request batch, keyed by `y`.
///
/// Returns one slot per batch item holding `Some(state)` only when the mint
/// answered for exactly that proof's `y`. The reply is a set of `{Y, state}`
/// entries whose order is not guaranteed to follow the request, so matching by
/// `y` — never by position — is what keeps a proof from receiving another
/// proof's state. `None` marks a proof that failed to convert, whose `y` could
/// not be derived (logged), or for which the mint did not answer. Pure.
pub(super) fn align_states_by_y(
    cdk_proofs: &[Option<cdk::nuts::Proof>],
    response: &[cdk::nuts::ProofState],
) -> Vec<Option<State>> {
    use std::collections::HashMap;
    let by_y: HashMap<cdk::nuts::PublicKey, State> =
        response.iter().map(|s| (s.y, s.state)).collect();
    cdk_proofs
        .iter()
        .map(|converted| match converted {
            None => None,
            Some(proof) => match proof.y() {
                Ok(y) => by_y.get(&y).copied(),
                Err(e) => {
                    log::warn!(
                        "Could not derive y for proof {}: {}",
                        safe_slice(&proof.secret.to_string(), 8),
                        e
                    );
                    None
                }
            },
        })
        .collect()
}
/// Pair every proof with ITS OWN mint state.
///
/// All three slices are position-aligned to the source batch. A position is
/// dropped when either its conversion or its state lookup failed, so a proof
/// is never acted on with another proof's state. `zip` also stops at the
/// shortest slice, which can only drop trailing items — the safe direction.
/// Pure.
pub(super) fn pair_proofs_with_states<'a>(
    batch: &'a [ProofData],
    cdk_proofs: &[Option<cdk::nuts::Proof>],
    states: &[Option<State>],
) -> Vec<(&'a ProofData, State)> {
    batch
        .iter()
        .zip(cdk_proofs.iter())
        .zip(states.iter())
        .filter_map(|((proof, converted), state)| match (converted, state) {
            (Some(_), Some(state)) => Some((proof, *state)),
            _ => None,
        })
        .collect()
}
/// Sync state with a specific mint using NUT-07
///
/// Implements batch pagination (MAX_SYNC_INPUT_SIZE = 200 proofs per batch)
/// to avoid mint API limits and timeouts on large wallets.
///
/// Handles three proof states:
/// - SPENT: Mark as spent, complete associated transactions
/// - PENDING: Register in PENDING_BY_MINT_SECRETS (lightning in-flight)
/// - UNSPENT: If was pending, payment failed - revert to spendable
///
/// Automatically acquires mint lock to prevent race conditions.
/// If lock is unavailable, returns early without syncing.
pub async fn sync_state_with_mint(mint_url: &str) -> CashuResult<SyncResult> {
    use crate::stores::cashu_cdk_bridge;
    const MAX_RETRIES: u32 = 3;
    let _lock_guard = {
        let mut guard = None;
        for attempt in 0..MAX_RETRIES {
            match try_acquire_mint_lock(mint_url) {
                Some(g) => {
                    guard = Some(g);
                    break;
                }
                None => {
                    if attempt < MAX_RETRIES - 1 {
                        let delay_ms = 100 * 2_u32.pow(attempt);
                        log::debug!(
                            "Lock busy for {}, retrying in {}ms (attempt {}/{})",
                            mint_url,
                            delay_ms,
                            attempt + 1,
                            MAX_RETRIES
                        );
                        crate::platform::timer::sleep_ms(delay_ms).await;
                    }
                }
            }
        }
        match guard {
            Some(g) => g,
            None => {
                log::debug!(
                    "Could not acquire lock for {} after {} attempts, skipping sync",
                    mint_url,
                    MAX_RETRIES
                );
                return Ok(SyncResult::default());
            }
        }
    };
    log::info!("Syncing state with mint: {}", mint_url);
    cleanup_old_pending_at_mint();
    let mut result = SyncResult::default();
    let proofs = get_all_proofs_for_mint(mint_url);
    if proofs.is_empty() {
        log::debug!("No proofs to sync for mint {}", mint_url);
        return Ok(result);
    }
    log::debug!(
        "Syncing {} proofs for mint {} in batches of {}",
        proofs.len(),
        mint_url,
        MAX_SYNC_INPUT_SIZE
    );
    let wallet = cashu_cdk_bridge::get_wallet(mint_url).await.map_err(|e| {
        super::super::errors::CashuWalletError::MintConnection {
            mint_url: mint_url.to_string(),
            message: e,
        }
    })?;
    let batch_size = match wallet.fetch_mint_info().await {
        Ok(Some(info)) => {
            if info.nuts.nut07.supported {
                log::debug!(
                    "Mint {} supports NUT-07, using default batch size",
                    mint_url
                );
            }
            MAX_SYNC_INPUT_SIZE
        }
        Ok(None) => {
            log::debug!(
                "No mint info available for {}, using default batch size",
                mint_url
            );
            MAX_SYNC_INPUT_SIZE
        }
        Err(e) => {
            log::debug!(
                "Could not fetch mint info for {}: {}, using default batch size",
                mint_url,
                e
            );
            MAX_SYNC_INPUT_SIZE
        }
    };
    for (batch_idx, batch) in proofs.chunks(batch_size).enumerate() {
        log::debug!(
            "Processing batch {} ({} proofs) for mint {}",
            batch_idx + 1,
            batch.len(),
            mint_url
        );
        // Position-aligned with `batch`; `None` = proof could not be converted.
        let cdk_proofs = convert_batch(batch);
        let converted: Vec<cdk::nuts::Proof> = cdk_proofs.iter().flatten().cloned().collect();
        if converted.is_empty() {
            log::warn!("Batch {}: no convertible proofs, skipping", batch_idx);
            continue;
        }
        let response_states: Vec<cdk::nuts::ProofState> =
            match wallet.check_proofs_spent(converted.clone()).await {
                Ok(s) => s,
                Err(e) => {
                    log::warn!(
                        "Batch {} check failed: {}, trying individual proofs",
                        batch_idx,
                        e
                    );
                    let mut individual_states = Vec::new();
                    let mut failed_proofs = 0;
                    for proof in &converted {
                        match wallet.check_proofs_spent(vec![proof.clone()]).await {
                            Ok(s) => individual_states.extend(s),
                            Err(individual_err) => {
                                log::warn!(
                                    "Individual proof check failed for {}: {}",
                                    safe_slice(&proof.secret.to_string(), 8),
                                    individual_err
                                );
                                failed_proofs += 1;
                            }
                        }
                    }
                    if individual_states.is_empty() {
                        log::warn!(
                            "Batch {}: all {} proofs failed individual check, skipping",
                            batch_idx,
                            failed_proofs
                        );
                        continue;
                    }
                    log::info!(
                        "Batch {}: recovered {} states of {} proofs via individual checks",
                        batch_idx,
                        individual_states.len(),
                        converted.len()
                    );
                    individual_states
                }
            };
        let states = align_states_by_y(&cdk_proofs, &response_states);
        let pairs = pair_proofs_with_states(batch, &cdk_proofs, &states);
        let skipped = batch.len().saturating_sub(pairs.len());
        if skipped > 0 {
            log::warn!(
                "Batch {}: skipped {} of {} proofs that had no state of their own (will retry next sync)",
                batch_idx,
                skipped,
                batch.len()
            );
        }
        for (proof, state) in &pairs {
            match state {
                State::Spent => {
                    move_proofs_to_spent(std::slice::from_ref(&proof.secret));
                    result.spent_found += 1;
                    result.sats_cleaned += proof.amount;
                    if is_proof_pending_at_mint(&proof.secret) {
                        remove_from_pending_at_mint(std::slice::from_ref(&proof.secret));
                    }
                    log::debug!(
                        "Proof {} marked as spent ({} sats)",
                        safe_slice(&proof.secret, 8),
                        proof.amount
                    );
                }
                State::Pending => {
                    result.pending_found += 1;
                    if !is_proof_pending_at_mint(&proof.secret) {
                        register_proofs_pending_at_mint(std::slice::from_ref(&proof.secret));
                        log::debug!(
                            "Proof {} registered as pending at mint",
                            safe_slice(&proof.secret, 8)
                        );
                    }
                }
                State::Unspent => {
                    if is_proof_pending_at_mint(&proof.secret) {
                        remove_from_pending_at_mint(std::slice::from_ref(&proof.secret));
                        revert_proofs_to_spendable(std::slice::from_ref(&proof.secret));
                        log::info!(
                            "Proof {} reverted to spendable (payment failed)",
                            safe_slice(&proof.secret, 8)
                        );
                    }
                }
                State::Reserved => {
                    if proof.transaction_id.is_some() {
                        log::debug!(
                            "Proof {} is Reserved but has active transaction - skipping revert",
                            safe_slice(&proof.secret, 8)
                        );
                    } else {
                        revert_proofs_to_spendable(std::slice::from_ref(&proof.secret));
                        log::info!(
                            "Proof {} reverted from Reserved to Unspent (orphaned reserve)",
                            safe_slice(&proof.secret, 8)
                        );
                    }
                }
                State::PendingSpent => {
                    result.pending_found += 1;
                    if !is_proof_pending_at_mint(&proof.secret) {
                        register_proofs_pending_at_mint(std::slice::from_ref(&proof.secret));
                        log::debug!(
                            "Proof {} registered as pending (PendingSpent)",
                            safe_slice(&proof.secret, 8)
                        );
                    }
                }
            }
        }
        result.proofs_cleaned += pairs.len();
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state().await {
        log::warn!("Failed to sync wallet state after NUT-07 check: {}", e);
    }
    log::info!(
        "Sync complete for {}: {} spent, {} sats cleaned",
        mint_url,
        result.spent_found,
        result.sats_cleaned
    );
    Ok(result)
}
/// Sync state with all mints
///
/// Uses parallel execution across mints for improved performance.
/// Each mint has its own lock via `try_acquire_mint_lock()`, so parallel ops are safe.
pub async fn sync_state_with_all_mints() -> CashuResult<SyncResult> {
    let mints = get_mints();
    if mints.is_empty() {
        return Ok(SyncResult::default());
    }
    let futures: Vec<_> = mints
        .iter()
        .map(|mint_url| sync_state_with_mint(mint_url))
        .collect();
    let results = futures::future::join_all(futures).await;
    let mut total_result = SyncResult::default();
    for (mint_url, result) in mints.iter().zip(results) {
        match result {
            Ok(r) => {
                total_result.spent_found += r.spent_found;
                total_result.proofs_cleaned += r.proofs_cleaned;
                total_result.sats_cleaned += r.sats_cleaned;
                total_result.pending_found += r.pending_found;
            }
            Err(e) => {
                log::warn!("Failed to sync with mint {}: {}", mint_url, e);
            }
        }
    }
    Ok(total_result)
}
/// Recover pending operations on startup
///
/// Recovers all pending operations when the
/// app starts. This ensures no payments get stuck due to app crashes or
/// network issues.
///
/// Handles:
/// - Pending topups (mint quotes)
/// - Pending transfers (melt quotes)
/// - Pending sends
pub async fn recover_pending_operations() -> CashuResult<()> {
    log::info!("Recovering pending operations...");
    let pending_txs = get_pending_transactions();
    if pending_txs.is_empty() {
        log::debug!("No app-level pending transactions; proceeding to Stage S2 native-ledger sweep");
    } else {
        log::info!(
            "Found {} pending transactions to recover",
            pending_txs.len()
        );
    }
    for tx in pending_txs {
        match tx.tx_type {
            TransactionType::Topup => {
                if let Some(ref quote_id) = tx.quote_id {
                    match recover_mint_quote(&tx.mint_url, quote_id).await {
                        Ok(result) => {
                            if result.recovered_amount > 0 {
                                log::info!(
                                    "Recovered {} sats from mint quote {}",
                                    result.recovered_amount,
                                    quote_id
                                );
                                update_transaction_status(
                                    tx.id,
                                    TransactionStatus::Recovered,
                                    result.message,
                                    None,
                                );
                            }
                        }
                        Err(e) => {
                            log::warn!("Failed to recover mint quote {}: {}", quote_id, e);
                        }
                    }
                }
            }
            TransactionType::Transfer => {
                if let Some(ref quote_id) = tx.quote_id {
                    match recover_melt_quote_change(&tx.mint_url, quote_id).await {
                        Ok(result) => {
                            if result.recovered_amount > 0 {
                                log::info!(
                                    "Recovered {} sats change from melt quote {}",
                                    result.recovered_amount,
                                    quote_id
                                );
                                update_transaction_status(
                                    tx.id,
                                    TransactionStatus::Recovered,
                                    result.message,
                                    None,
                                );
                            }
                        }
                        Err(e) => {
                            log::warn!("Failed to recover melt quote change {}: {}", quote_id, e);
                        }
                    }
                }
            }
            TransactionType::Send => match sync_state_with_mint(&tx.mint_url).await {
                Ok(result) => {
                    if result.spent_found > 0 {
                        log::info!("Send tx {} completed (proofs spent at mint)", tx.id);
                        update_transaction_status(
                            tx.id,
                            TransactionStatus::Completed,
                            Some("Proofs confirmed spent at mint".to_string()),
                            None,
                        );
                    }
                }
                Err(e) => {
                    log::warn!("Failed to sync for pending send {}: {}", tx.id, e);
                }
            },
            _ => {
                let _ = sync_state_with_mint(&tx.mint_url).await;
            }
        }
    }
    // Dual-read sweep (native saga adoption, stage S2): quote-bearing
    // operations that ONLY cdk's native transaction ledger knows about — a
    // crash between the wallet call and our signal/ActiveTransaction write,
    // or a restored wallet replaying sagas — would be invisible to the loop
    // above. Actions reuse the same recovery primitives; no status records
    // are updated because the app-level ledger never saw these.
    let merged = super::super::recovery_union::collect_pending_operations().await;
    let uncovered = super::super::recovery_union::native_only_quote_ops(&merged);
    if !uncovered.is_empty() {
        log::info!(
            "Dual-read: {} pending operation(s) known only to the native ledger",
            uncovered.len()
        );
    }
    for op in uncovered {
        let Some(quote_id) = op.quote_id.as_deref() else {
            continue;
        };
        match op.kind {
            super::super::recovery_union::PendingOpKind::Mint => {
                match recover_mint_quote(&op.mint_url, quote_id).await {
                    Ok(result) => {
                        if result.recovered_amount > 0 {
                            log::info!(
                                "Recovered {} sats from native-ledger mint quote {}",
                                result.recovered_amount,
                                quote_id
                            );
                        }
                    }
                    Err(e) => {
                        log::warn!(
                            "Failed to recover native-ledger mint quote {}: {}",
                            quote_id,
                            e
                        );
                    }
                }
            }
            super::super::recovery_union::PendingOpKind::Melt => {
                match recover_melt_quote_change(&op.mint_url, quote_id).await {
                    Ok(result) => {
                        if result.recovered_amount > 0 {
                            log::info!(
                                "Recovered {} sats change from native-ledger melt quote {}",
                                result.recovered_amount,
                                quote_id
                            );
                        }
                    }
                    Err(e) => {
                        log::warn!(
                            "Failed to recover native-ledger melt quote {}: {}",
                            quote_id,
                            e
                        );
                    }
                }
            }
            _ => {}
        }
    }
    log::info!("Pending operation recovery complete");
    Ok(())
}
/// Maximum proofs per batch for NUT-07 state check
const ORPHAN_SYNC_BATCH_SIZE: usize = 100;
/// Maximum errors per mint before stopping orphan sync to prevent unbounded accumulation
const MAX_ERRORS_PER_MINT: usize = 5;
/// Maximum age for in-flight melt requests before forced cleanup (24 hours)
/// CDK keeps sagas indefinitely, but client-side wallets need expiry for UX.
pub(super) const IN_FLIGHT_MAX_AGE_SECS: u64 = 24 * 60 * 60;
/// Sync orphaned proofs from CDK to NIP-60
///
/// Detects proofs that exist in CDK's IndexedDB but are not in WALLET_TOKENS.
/// Uses Y values (not secrets) for proof identification per CDK pattern.
/// Verifies with mint before assuming proofs are orphaned (NUT-07).
///
/// This function recovers proofs from crashed send/melt operations:
/// - CDK's confirm() commits proofs to IndexedDB
/// - If app crashes before Nostr publish, proofs exist only in CDK
/// - This function detects and publishes those orphaned proofs
///
/// CRITICAL SAFETY: Never publishes proofs without mint verification.
pub async fn sync_orphaned_cdk_proofs_to_nostr() -> CashuResult<OrphanSyncResult> {
    use super::super::proofs::cdk_proof_to_proof_data;
    use super::super::signals::WALLET_TOKENS;
    use crate::stores::cashu_cdk_bridge;
    use cdk::dhke::hash_to_curve;
    use std::collections::HashSet;
    log::info!("Checking for orphaned CDK proofs not in NIP-60...");
    let mut result = OrphanSyncResult::default();
    let mut known_ys: HashSet<String> = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        tokens
            .iter()
            // Only proofs backed by a real 64-hex NIP-60 event_id count as synced;
            // proofs hydrated from CDK localstore (`""`) or unpublished local
            // placeholders (`pending_*` / `local-*`) must still be published.
            .filter(|t| super::super::events::is_published_nip60_event_id(&t.event_id))
            .flat_map(|t| {
                t.proofs.iter().filter_map(|p| {
                    hash_to_curve(p.secret.as_bytes())
                        .ok()
                        .map(|y| y.to_string())
                })
            })
            .collect()
    };
    let multi_wallet = match cashu_cdk_bridge::MULTI_WALLET.read().clone() {
        Some(w) => w,
        None => {
            log::debug!("WalletRepository not initialized, skipping orphan sync");
            return Ok(result);
        }
    };
    let wallets = multi_wallet.get_wallets().await;
    for wallet in wallets.iter() {
        let mint_url = wallet.mint_url.to_string();
        let cdk_proofs = match wallet.get_unspent_proofs().await {
            Ok(proofs) => proofs,
            Err(e) => {
                log::warn!("Failed to get CDK proofs for {}: {}", mint_url, e);
                continue;
            }
        };
        let potentially_orphaned: Vec<_> = cdk_proofs
            .iter()
            .filter(|p| {
                match p.y() {
                    Ok(y) => !known_ys.contains(&y.to_string()),
                    Err(e) => {
                        log::warn!(
                            "Y_VALUE_COMPUTATION_FAILED in orphan check: proof_amount={}, error='{}' - skipping",
                            u64::from(p.amount), e
                        );
                        false
                    }
                }
            })
            .cloned()
            .collect();
        if potentially_orphaned.is_empty() {
            continue;
        }
        log::info!(
            "Found {} potentially orphaned proofs in CDK for {}, verifying with mint...",
            potentially_orphaned.len(),
            mint_url
        );
        let mut confirmed_orphaned = Vec::new();
        let mut per_mint_errors = 0;
        for chunk in potentially_orphaned.chunks(ORPHAN_SYNC_BATCH_SIZE) {
            match wallet.check_proofs_spent(chunk.to_vec()).await {
                Ok(states) => {
                    if states.len() != chunk.len() {
                        log::warn!(
                            "Mint {} returned {} states for {} proofs - using per-proof fallback",
                            mint_url,
                            states.len(),
                            chunk.len()
                        );
                        for proof in chunk {
                            match wallet.check_proofs_spent(vec![proof.clone()]).await {
                                Ok(single_states) if !single_states.is_empty() => {
                                    if single_states[0].state == cdk::nuts::State::Unspent {
                                        confirmed_orphaned.push(proof.clone());
                                    } else {
                                        log::debug!(
                                            "Proof Y={} is {:?}, skipping",
                                            proof.y().map(|y| y.to_string()).unwrap_or_default(),
                                            single_states[0].state
                                        );
                                    }
                                }
                                Ok(_) => log::warn!("Empty state returned for proof"),
                                Err(e) => log::warn!("Per-proof check failed: {}", e),
                            }
                        }
                        continue;
                    }
                    for (proof, state_opt) in super::super::utils::align_cdk_proof_states(chunk, &states) {
                        if state_opt == Some(cdk::nuts::State::Unspent) {
                            confirmed_orphaned.push(proof.clone());
                        } else {
                            log::debug!(
                                "Proof Y={} is {:?} at mint, skipping (not truly orphaned)",
                                proof.y().map(|y| y.to_string()).unwrap_or_default(),
                                state_opt
                            );
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Failed to verify proofs with mint {}: {}", mint_url, e);
                    result
                        .errors
                        .push(format!("Mint verification failed for {}: {}", mint_url, e));
                    per_mint_errors += 1;
                    if per_mint_errors >= MAX_ERRORS_PER_MINT {
                        log::warn!(
                            "Stopping orphan sync for {} after {} errors",
                            mint_url,
                            per_mint_errors
                        );
                        break;
                    }
                }
            }
        }
        if confirmed_orphaned.is_empty() {
            continue;
        }
        let orphaned_amount: u64 = confirmed_orphaned
            .iter()
            .map(|p| u64::from(p.amount))
            .fold(0, |acc, a| acc.saturating_add(a));
        log::info!(
            "Confirmed {} orphaned proofs ({} sats) in CDK for {}, publishing to Nostr...",
            confirmed_orphaned.len(),
            orphaned_amount,
            mint_url
        );
        let proof_data: Vec<ProofData> = confirmed_orphaned
            .iter()
            .map(cdk_proof_to_proof_data)
            .collect();
        let unit = wallet.unit.to_string();
        match super::super::events::publish_orphaned_proofs_event(&mint_url, &proof_data, &unit).await {
            Ok(event_id) => {
                log::info!("Published orphaned proofs to Nostr: {}", event_id);
                super::super::proofs::register_proofs_in_event_map(&event_id, &proof_data);
                for proof in &confirmed_orphaned {
                    if let Ok(y) = proof.y() {
                        known_ys.insert(y.to_string());
                    }
                }
                result.proofs_recovered += confirmed_orphaned.len();
                result.sats_recovered += orphaned_amount;
            }
            Err(e) => {
                log::warn!("Failed to publish orphaned proofs: {}", e);
                result.errors.push(e);
            }
        }
    }
    if result.proofs_recovered > 0 {
        log::info!(
            "Recovered {} orphaned proofs ({} sats) from CDK to NIP-60",
            result.proofs_recovered,
            result.sats_recovered
        );
    }
    Ok(result)
}

/// Split CDK-held proofs into those with no local record.
///
/// A proof is "unrecorded" when its secret is absent from `known_secrets`
/// (the secrets of every `WALLET_TOKENS` proof for the mint). Returns the
/// unrecorded proofs and their total amount (saturating). Pure.
pub(super) fn select_unrecorded_proofs(
    cdk_proofs: &[cdk::nuts::Proof],
    known_secrets: &std::collections::HashSet<String>,
) -> (Vec<cdk::nuts::Proof>, u64) {
    let unrecorded: Vec<cdk::nuts::Proof> = cdk_proofs
        .iter()
        .filter(|p| !known_secrets.contains(&p.secret.to_string()))
        .cloned()
        .collect();
    let amount = unrecorded
        .iter()
        .map(|p| u64::from(p.amount))
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    (unrecorded, amount)
}
/// Publish recovered proofs as a kind-7375 token event so other devices see them.
///
/// Nothing is deleted (`del: vec![]`): the recovered proofs are additive.
/// Returns the signed event id.
pub(super) async fn publish_recovered_proofs_token(
    mint_url: &str,
    unit: &str,
    proofs: &[ProofData],
) -> Result<String, String> {
    use super::super::utils::normalize_mint_url;
    super::super::events::publish_token_event(
        &normalize_mint_url(mint_url),
        unit,
        proofs,
        vec![],
        None,
    )
    .await
}
/// Attribute freshly recovered proofs to their new token event, exactly once.
///
/// `sync_wallet_state` has just rebuilt `WALLET_TOKENS` from CDK, so the
/// recovered proofs already sit inside the mint's aggregated token under a
/// borrowed (older) event id that does not contain them on Nostr. Copying them
/// into a new token would count them twice; instead they are *moved* —
/// stripped from the existing tokens of that mint and re-added under
/// `event_id` — so the balance is unchanged and the proof→event map points at
/// the event that really carries them. Should the sync have failed, nothing is
/// stripped and the proofs are simply added. Same `TokenData` shape as the
/// post-cleanup bookkeeping in `internal.rs`.
pub(super) fn record_recovered_token(
    event_id: &str,
    mint_url: &str,
    unit: &str,
    proofs: &[ProofData],
) {
    use super::super::signals::{update_wallet_balances, WALLET_TOKENS};
    use super::super::utils::{mint_matches, normalize_mint_url};
    let recovered_secrets: std::collections::HashSet<&str> =
        proofs.iter().map(|p| p.secret.as_str()).collect();
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        for token in tokens.iter_mut() {
            if mint_matches(&token.mint, mint_url) {
                token
                    .proofs
                    .retain(|p| !recovered_secrets.contains(p.secret.as_str()));
            }
        }
        tokens.push(TokenData {
            event_id: event_id.to_string(),
            mint: normalize_mint_url(mint_url),
            unit: unit.to_string(),
            proofs: proofs.to_vec(),
            created_at: now_secs(),
        });
    }
    super::super::proofs::register_proofs_in_event_map(event_id, proofs);
    update_wallet_balances();
}
/// Recover any unrecorded proofs from CDK database
///
/// Compares CDK's stored proofs with our known proofs and adds any missing ones.
/// The recovered proofs are also published as a kind-7375 token event so that
/// other devices learn about them; a publish failure is logged, not fatal.
pub(super) async fn recover_unrecorded_proofs(mint_url: &str) -> CashuResult<RecoveryResult> {
    use super::super::proofs::cdk_proof_to_proof_data;
    use crate::stores::cashu_cdk_bridge;
    let wallet = cashu_cdk_bridge::get_wallet(mint_url).await.map_err(|e| {
        super::super::errors::CashuWalletError::MintConnection {
            mint_url: mint_url.to_string(),
            message: e,
        }
    })?;
    let cdk_proofs = wallet
        .get_unspent_proofs()
        .await
        .map_err(super::super::errors::CashuWalletError::Cdk)?;
    let known_proofs = get_all_proofs_for_mint(mint_url);
    let known_secrets: std::collections::HashSet<String> =
        known_proofs.iter().map(|p| p.secret.clone()).collect();
    let (recovered, recovered_amount) = select_unrecorded_proofs(&cdk_proofs, &known_secrets);
    if recovered.is_empty() {
        return Ok(RecoveryResult::none());
    }
    log::info!(
        "Found {} unrecorded proofs ({} sats) for mint {}",
        recovered.len(),
        recovered_amount,
        mint_url
    );
    let _ = cashu_cdk_bridge::sync_wallet_state().await;
    // The proofs now exist only in this device's local state. Publish them as a
    // token event (NIP-60 source of truth) and attribute them to it locally.
    let proof_data: Vec<ProofData> = recovered.iter().map(cdk_proof_to_proof_data).collect();
    let unit = wallet.unit.to_string();
    let publish_note = match publish_recovered_proofs_token(mint_url, &unit, &proof_data).await {
        Ok(event_id) => {
            record_recovered_token(&event_id, mint_url, &unit, &proof_data);
            log::info!(
                "Published {} recovered proofs ({} sats) as token event {}",
                proof_data.len(),
                recovered_amount,
                event_id
            );
            String::new()
        }
        Err(e) => {
            log::warn!(
                "Recovered {} proofs ({} sats) locally but failed to publish their token event: {}",
                proof_data.len(),
                recovered_amount,
                e
            );
            " (token event not published)".to_string()
        }
    };
    Ok(RecoveryResult {
        recovered_amount,
        message: Some(format!(
            "Recovered {} unrecorded proofs ({} sats){}",
            recovered.len(),
            recovered_amount,
            publish_note
        )),
    })
}

/// Internal version that recovers and publishes missing proofs to Nostr
///
/// Finds proofs in CDK that aren't in WALLET_TOKENS and publishes them to Nostr.
/// This ensures change proofs from melt operations are properly synced.
pub(super) async fn recover_unrecorded_proofs_internal(mint_url: &str) -> Result<u64, String> {
    use super::super::proofs::cdk_proof_to_proof_data;
    use crate::stores::cashu_cdk_bridge;
    let wallet = cashu_cdk_bridge::get_wallet(mint_url)
        .await
        .map_err(|e| format!("Failed to get wallet: {}", e))?;
    let cdk_proofs = wallet
        .get_unspent_proofs()
        .await
        .map_err(|e| format!("Failed to get proofs: {}", e))?;
    use cdk::dhke::hash_to_curve;
    let known_proofs = get_all_proofs_for_mint(mint_url);
    let known_ys: std::collections::HashSet<String> = known_proofs
        .iter()
        .filter_map(|p| {
            hash_to_curve(p.secret.as_bytes())
                .ok()
                .map(|y| y.to_string())
        })
        .collect();
    let missing: Vec<_> = cdk_proofs
        .iter()
        .filter(|p| {
            match p.y() {
                Ok(y) => !known_ys.contains(&y.to_string()),
                Err(e) => {
                    log::warn!(
                        "Y_VALUE_COMPUTATION_FAILED: proof_amount={}, error='{}' - treating as duplicate",
                        u64::from(p.amount), e
                    );
                    false
                }
            }
        })
        .collect();
    if missing.is_empty() {
        return Ok(0);
    }
    let recovered_amount: u64 = missing
        .iter()
        .map(|p| u64::from(p.amount))
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    let proof_data: Vec<ProofData> = missing.iter().map(|p| cdk_proof_to_proof_data(p)).collect();
    let unit = wallet.unit.to_string();
    match super::super::events::publish_orphaned_proofs_event(mint_url, &proof_data, &unit).await {
        Ok(event_id) => {
            log::info!(
                "Published {} recovered proofs ({} sats) to Nostr: {}",
                missing.len(),
                recovered_amount,
                event_id
            );
            super::super::proofs::register_proofs_in_event_map(&event_id, &proof_data);
            Ok(recovered_amount)
        }
        Err(e) => {
            log::warn!(
                "Failed to publish recovered proofs: {}. Proofs safe in CDK, will retry on next sync.",
                e
            );
            Err(format!("Nostr publish failed: {}", e))
        }
    }
}

/// Consolidate proofs to optimize wallet performance
///
/// This swaps multiple small proofs for fewer larger ones, reducing storage
/// overhead and improving send operation efficiency.
///
/// Returns the total amount consolidated across all mints.
///
/// TODO: This is a global consolidation function intended for wallet-wide optimization.
/// A per-mint version exists in mint_mgmt.rs::consolidate_proofs(mint_url) which is
/// currently used. Wire this up to UI or remove if per-mint consolidation is sufficient.
pub async fn consolidate_proofs() -> Result<ConsolidationSummary, String> {
    use crate::stores::cashu_cdk_bridge;
    if !is_wallet_initialized() {
        return Err("Wallet not initialized".to_string());
    }
    log::info!("Starting proof consolidation...");
    let multi_wallet = cashu_cdk_bridge::MULTI_WALLET
        .read()
        .as_ref()
        .ok_or("WalletRepository not initialized")?
        .clone();
    let proofs_before = match count_total_proofs(&multi_wallet).await {
        Ok(count) => count,
        Err(e) => {
            log::warn!("Failed to count proofs before consolidation: {}", e);
            0
        }
    };
    let mut consolidated_sats = 0u64;
    let wallets = multi_wallet.get_wallets().await;
    for wallet in wallets {
        match wallet.get_unspent_proofs().await {
            Ok(proofs) if proofs.len() > 1 => {
                let total: u64 = proofs.iter().map(|p| u64::from(p.amount)).sum();
                match wallet
                    .swap(None, cdk::amount::SplitTarget::default(), proofs, None, false, false)
                    .await
                {
                    Ok(_) => consolidated_sats += total,
                    Err(e) => log::warn!("Consolidation swap failed: {}", e),
                }
            }
            _ => continue,
        }
    }
    let proofs_after = match count_total_proofs(&multi_wallet).await {
        Ok(count) => count,
        Err(e) => {
            log::warn!("Failed to count proofs after consolidation: {}", e);
            0
        }
    };
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state().await {
        log::warn!("Failed to sync wallet state after consolidation: {}", e);
    }
    if consolidated_sats > 0 {
        if let Err(e) = fetch_tokens().await {
            log::warn!("Failed to refresh tokens after consolidation: {}", e);
        }
        if let Err(e) = inject_nip60_proofs_to_cdk().await {
            log::warn!("Failed to inject proofs to CDK after consolidation: {}", e);
        }
    }
    let proofs_reduced = proofs_before.saturating_sub(proofs_after);
    let message = if consolidated_sats > 0 {
        format!(
            "Consolidated {} sats, reduced proofs by {} ({} -> {})",
            consolidated_sats, proofs_reduced, proofs_before, proofs_after,
        )
    } else {
        "No proofs needed consolidation".to_string()
    };
    log::info!("Consolidation complete: {}", message);
    Ok(ConsolidationSummary {
        consolidated_amount: consolidated_sats,
        proofs_before,
        proofs_after,
        message,
    })
}
/// Count total proofs across all wallets
async fn count_total_proofs(
    multi_wallet: &std::sync::Arc<cdk::wallet::WalletRepository>,
) -> Result<usize, String> {
    let wallets = multi_wallet.get_wallets().await;
    let mut total = 0;
    for wallet in wallets {
        let proofs = wallet
            .get_unspent_proofs()
            .await
            .map_err(|e| format!("Failed to get proofs: {}", e))?;
        total += proofs.len();
    }
    Ok(total)
}
/// Summary of proof consolidation operation
#[derive(Debug, Clone)]
pub struct ConsolidationSummary {
    /// Total amount consolidated in sats
    pub consolidated_amount: u64,
    /// Number of proofs before consolidation
    pub proofs_before: usize,
    /// Number of proofs after consolidation
    pub proofs_after: usize,
    /// Human-readable summary message
    pub message: String,
}
/// Revert a failed outgoing transaction
///
/// This attempts to recover proofs from a failed send/melt operation by:
/// 1. Checking the state of proofs at the mint
/// 2. Reclaiming any proofs that weren't actually spent
///
/// Returns the amount recovered in sats.
pub async fn revert_failed_transaction(
    mint_url: &str,
    proof_secrets: &[String],
) -> Result<u64, String> {
    use crate::stores::cashu_cdk_bridge;
    if proof_secrets.is_empty() {
        return Ok(0);
    }
    log::info!(
        "Attempting to revert transaction with {} proofs for mint {}",
        proof_secrets.len(),
        mint_url
    );
    let _lock_guard = try_acquire_mint_lock(mint_url)
        .ok_or_else(|| format!("Operation in progress for mint: {}", mint_url))?;
    let proofs_to_check = get_all_proofs_for_mint(mint_url);
    let matching_proofs: Vec<_> = proofs_to_check
        .into_iter()
        .filter(|p| proof_secrets.contains(&p.secret))
        .collect();
    if matching_proofs.is_empty() {
        log::warn!("No matching proofs found for revert");
        return Ok(0);
    }
    let cdk_proofs: Vec<cdk::nuts::Proof> = matching_proofs
        .iter()
        .filter_map(|p| proof_data_to_cdk_proof(p).ok())
        .collect();
    if cdk_proofs.is_empty() {
        return Ok(0);
    }
    let wallet = cashu_cdk_bridge::get_wallet(mint_url)
        .await
        .map_err(|e| format!("Failed to get wallet: {}", e))?;
    let states = wallet
        .check_proofs_spent(cdk_proofs.clone())
        .await
        .map_err(|e| format!("Failed to check proof states: {}", e))?;
    let mut recovered_amount: u64 = 0;
    let mut recovered_secrets = Vec::new();
    for (proof, state_opt) in super::super::utils::align_cdk_proof_states(&cdk_proofs, &states) {
        if matches!(state_opt, Some(State::Unspent)) {
            recovered_amount += u64::from(proof.amount);
            recovered_secrets.push(proof.secret.to_string());
        }
    }
    if recovered_secrets.is_empty() {
        log::info!("No proofs to recover - all were spent");
        return Ok(0);
    }
    revert_proofs_to_spendable(&recovered_secrets);
    log::info!(
        "Reverted {} proofs worth {} sats",
        recovered_secrets.len(),
        recovered_amount
    );
    let _ = cashu_cdk_bridge::sync_wallet_state().await;
    Ok(recovered_amount)
}
/// Revert a pending transaction by its proofs
///
/// Use this when a send operation failed after marking proofs as pending.
pub async fn revert_pending_proofs(mint_url: &str) -> Result<u64, String> {
    let pending = get_pending_transactions();
    let mint_pending: Vec<_> = pending
        .into_iter()
        .filter(|tx| tx.mint_url == mint_url)
        .collect();
    if mint_pending.is_empty() {
        return Ok(0);
    }
    let secrets: Vec<String> = mint_pending
        .iter()
        .flat_map(|tx| tx.proof_secrets.clone())
        .collect();
    if secrets.is_empty() {
        return Ok(0);
    }
    revert_failed_transaction(mint_url, &secrets).await
}
use super::super::types::{MeltQuoteInfo, MintQuoteInfo};

/// Check all pending proofs across all mints
///
/// Follows CDK's check_all_pending_proofs pattern for batch state verification.
/// Returns tuple of (proofs_checked, spent_count, pending_count).
pub async fn check_all_pending_proofs() -> Result<(usize, usize, usize), String> {
    log::info!("Checking all pending proofs...");
    let mints = get_mints();
    let mut total_checked = 0;
    let mut total_spent = 0;
    let mut total_pending = 0;
    for mint_url in mints {
        match sync_state_with_mint(&mint_url).await {
            Ok(result) => {
                total_checked += result.proofs_cleaned;
                total_spent += result.spent_found;
                total_pending += result.pending_found;
            }
            Err(e) => {
                log::warn!("Failed to check proofs for {}: {}", mint_url, e);
            }
        }
    }
    log::info!(
        "Checked {} proofs: {} spent, {} pending",
        total_checked,
        total_spent,
        total_pending
    );
    Ok((total_checked, total_spent, total_pending))
}

pub async fn check_cdk_orphan_proofs() -> (usize, u64) {
    use crate::stores::cashu_cdk_bridge::MULTI_WALLET;
    let repo = match MULTI_WALLET.read().as_ref() {
        Some(r) => r.clone(),
        None => {
            log::debug!("check_cdk_orphan_proofs: WalletRepository not initialized");
            return (0, 0);
        }
    };
    let wallets = repo.get_wallets().await;
    if wallets.is_empty() {
        return (0, 0);
    }
    let mut wallets_checked = 0;
    let mut total_pending_sats: u64 = 0;
    for wallet in &wallets {
        match wallet.check_all_pending_proofs().await {
            Ok(pending_amount) => {
                let sats = u64::from(pending_amount);
                if sats > 0 {
                    log::info!(
                        "Orphan proof cleanup for {}: {} sats still pending",
                        wallet.mint_url,
                        sats
                    );
                }
                total_pending_sats += sats;
                wallets_checked += 1;
            }
            Err(e) => {
                log::warn!(
                    "Orphan proof check failed for {}: {}",
                    wallet.mint_url,
                    e
                );
                wallets_checked += 1;
            }
        }
    }
    if total_pending_sats > 0 {
        log::info!(
            "Orphan proof cleanup: {} wallet(s) checked, {} sats still pending",
            wallets_checked,
            total_pending_sats
        );
    }
    (wallets_checked, total_pending_sats)
}

#[cfg(test)]
mod stage_s2_tests {
    use super::super::super::recovery_union::{
        merge_pending_operations, native_only_quote_ops, NativeTxRef,
    };

    #[test]
    fn stage_s2_surfaces_native_only_ops_when_active_transactions_empty() {
        let merged = merge_pending_operations(
            &[],
            &[],
            &[],
            &[NativeTxRef {
                mint_url: "https://mint.example.com".to_string(),
                quote_id: Some("quote-native-1".to_string()),
                direction_incoming: true,
            }],
        );
        let uncovered = native_only_quote_ops(&merged);
        assert_eq!(uncovered.len(), 1);
        assert_eq!(uncovered[0].quote_id.as_deref(), Some("quote-native-1"));
    }
}

#[cfg(test)]
mod nut07_pairing_tests {
    use super::*;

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
        let response = [
            state_of(&gamma, State::Spent),
            state_of(&alpha, State::Unspent),
        ];
        let states = align_states_by_y(&converted, &response);
        assert_eq!(states.len(), 3);
        assert_eq!(states[0], Some(State::Unspent), "alpha gets alpha's state");
        assert_eq!(states[1], None, "unconverted proof has no state");
        assert_eq!(states[2], Some(State::Spent), "gamma gets gamma's state");

        let partial = align_states_by_y(&converted, &[state_of(&gamma, State::Pending)]);
        assert_eq!(partial[0], None);
        assert_eq!(partial[2], Some(State::Pending));
    }

    #[test]
    fn pair_proofs_with_states_never_lends_a_neighbours_state() {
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
        let short = pair_proofs_with_states(&batch, &converted, &states[..1]);
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].0.secret, "alpha");
    }

    #[test]
    fn select_unrecorded_proofs_returns_only_unknown_secrets_and_their_sum() {
        use std::collections::HashSet;
        let held = [cdk_proof("s1", 1), cdk_proof("s2", 2), cdk_proof("s3", 4)];
        let known: HashSet<String> = ["s2"].iter().map(|s| s.to_string()).collect();
        let (unrecorded, amount) = select_unrecorded_proofs(&held, &known);
        let secrets: Vec<String> = unrecorded.iter().map(|p| p.secret.to_string()).collect();
        assert_eq!(secrets, vec!["s1".to_string(), "s3".to_string()]);
        assert_eq!(amount, 5);

        let all_known: HashSet<String> = ["s1", "s2", "s3"].iter().map(|s| s.to_string()).collect();
        let (none, zero) = select_unrecorded_proofs(&held, &all_known);
        assert!(none.is_empty());
        assert_eq!(zero, 0);
    }
}

