use super::super::engine_client;
use super::super::errors::CashuResult;
use super::super::events::fetch_tokens;
use super::super::history::fetch_history;
use super::super::init::is_wallet_initialized;
use super::super::internal::{ensure_mint_in_engine, inject_nip60_proofs_to_cdk};
use super::super::mint_mgmt::get_mints;
use super::super::proofs::{
    can_locally_revert_to_unspent, cleanup_old_pending_at_mint, dto_to_proof_data,
    get_all_proofs_for_mint, get_pending_transactions, is_proof_pending_at_mint,
    move_proofs_to_spent, proof_data_to_dto, register_proofs_pending_at_mint,
    remove_from_pending_at_mint, revert_proofs_to_spendable, update_transaction_status,
};
use super::super::signals::{try_acquire_mint_lock, MAX_SYNC_INPUT_SIZE};
use super::super::types::*;
use super::*;
use crate::platform::timestamp::now_secs;
use crate::stores::cashu_cdk_bridge;
use crate::utils::format::safe_slice;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    cashu_secret_to_y_hex, cashu_unit_sort_key, format_cashu_amount, is_auth_unit,
    is_valid_compressed_secp256k1_pubkey_hex, normalize_cashu_unit, CashuProofDto, CashuProofState,
    CashuProofStateEntry, CashuWorkerRequest, CashuWorkerResponse,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::{BTreeMap, HashMap, HashSet};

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

pub async fn cleanup_spent_proofs(mint_url: String) -> Result<(usize, u64), String> {
    let result = sync_state_with_mint(&mint_url)
        .await
        .map_err(|e| e.to_string())?;
    Ok((result.proofs_cleaned, result.sats_cleaned))
}

fn is_valid_proof_for_sync(p: &ProofData) -> bool {
    let valid_ks = (p.id.len() == 16 || p.id.len() == 66)
        && p.id.bytes().all(|b| b.is_ascii_hexdigit());
    valid_ks && !p.secret.is_empty() && is_valid_compressed_secp256k1_pubkey_hex(&p.c)
}

/// Convert a batch of proofs, keeping positions aligned with `batch`.
pub(super) fn convert_batch(batch: &[ProofData]) -> Vec<Option<CashuProofDto>> {
    batch
        .iter()
        .map(|p| {
            if is_valid_proof_for_sync(p) {
                Some(proof_data_to_dto(p))
            } else {
                log::warn!(
                    "Skipping proof with malformed data in mint sync ({} sats, id='{}')",
                    p.amount,
                    safe_slice(&p.id, 16),
                );
                None
            }
        })
        .collect()
}

/// Align the mint's NUT-07 reply with the request batch, keyed by `y`.
pub(super) fn align_states_by_y(
    proofs: &[Option<CashuProofDto>],
    response: &[CashuProofStateEntry],
) -> Vec<Option<CashuProofState>> {
    let by_y: HashMap<String, CashuProofState> = response
        .iter()
        .map(|s| (s.y_hex.to_ascii_lowercase(), s.state))
        .collect();
    proofs
        .iter()
        .map(|converted| match converted {
            None => None,
            Some(proof) => match cashu_secret_to_y_hex(&proof.secret) {
                Ok(y) => by_y.get(&y).copied(),
                Err(e) => {
                    log::warn!(
                        "Could not derive y for proof {}: {}",
                        safe_slice(&proof.secret, 8),
                        e
                    );
                    None
                }
            },
        })
        .collect()
}

/// Decide whether `sync_state_with_mint` may locally revert a proof to `Unspent`.
///
/// Safety invariant: `PendingSpent` (external bearer sends) and `Spent` MUST NEVER
/// be flipped locally to `Unspent` even when the mint reports `Unspent` and even
/// if the secret was previously recorded in `PENDING_BY_MINT_SECRETS`.
pub(super) fn should_revert_sync_proof_to_unspent(
    local_state: ProofState,
    mint_state: CashuProofState,
    pending_at_mint: bool,
    has_transaction_id: bool,
) -> bool {
    if !can_locally_revert_to_unspent(local_state) {
        return false;
    }
    match mint_state {
        CashuProofState::Unspent => pending_at_mint,
        CashuProofState::Reserved => !has_transaction_id,
        CashuProofState::Spent | CashuProofState::Pending | CashuProofState::PendingSpent => false,
    }
}

/// Pair every proof with ITS OWN mint state.
pub(super) fn pair_proofs_with_states<'a>(
    batch: &'a [ProofData],
    converted_proofs: &[Option<CashuProofDto>],
    states: &[Option<CashuProofState>],
) -> Vec<(&'a ProofData, CashuProofState)> {
    batch
        .iter()
        .zip(converted_proofs.iter())
        .zip(states.iter())
        .filter_map(|((proof, converted), state)| match (converted, state) {
            (Some(_), Some(state)) => Some((proof, *state)),
            _ => None,
        })
        .collect()
}

pub async fn sync_state_with_mint(mint_url: &str) -> CashuResult<SyncResult> {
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
    let proofs_with_units: Vec<(String, ProofData)> = {
        let store = super::super::signals::WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.peek();
        let mut out = Vec::new();
        for token in tokens
            .iter()
            .filter(|t| super::super::utils::mint_matches(&t.mint, mint_url))
        {
            let unit = normalize_cashu_unit(&token.unit);
            if is_auth_unit(&unit) {
                continue;
            }
            for proof in &token.proofs {
                out.push((unit.clone(), proof.clone()));
            }
        }
        out
    };
    if proofs_with_units.is_empty() {
        log::debug!("No proofs to sync for mint {}", mint_url);
        return Ok(result);
    }
    let unit_by_secret: HashMap<String, String> = proofs_with_units
        .iter()
        .map(|(u, p)| (p.secret.clone(), u.clone()))
        .collect();
    let proofs: Vec<ProofData> = proofs_with_units.into_iter().map(|(_, p)| p).collect();
    let mut cleaned_by_unit_map: BTreeMap<String, u64> = BTreeMap::new();
    ensure_mint_in_engine(mint_url).await.map_err(|e| {
        super::super::errors::CashuWalletError::MintConnection {
            mint_url: mint_url.to_string(),
            message: e,
        }
    })?;
    let norm_mint = super::super::utils::normalize_mint_url(mint_url);
    let batch_size = MAX_SYNC_INPUT_SIZE;
    for (batch_idx, batch) in proofs.chunks(batch_size).enumerate() {
        log::debug!(
            "Processing batch {} ({} proofs) for mint {}",
            batch_idx + 1,
            batch.len(),
            mint_url
        );
        let converted_slots = convert_batch(batch);
        let converted: Vec<CashuProofDto> = converted_slots.iter().flatten().cloned().collect();
        if converted.is_empty() {
            log::warn!("Batch {}: no convertible proofs, skipping", batch_idx);
            continue;
        }
        let response_states = match engine_client::call_cashu_engine_str(
            CashuWorkerRequest::CheckProofsSpent {
                mint_url: norm_mint.clone(),
                proofs: converted,
                fallback_individual: true,
            },
        )
        .await
        {
            Ok(CashuWorkerResponse::ProofStates { states }) => states,
            Ok(other) => {
                log::warn!("Batch {}: unexpected response {other:?}, skipping", batch_idx);
                continue;
            }
            Err(e) => {
                log::warn!("Batch {}: NUT-07 check failed ({}), skipping", batch_idx, e);
                continue;
            }
        };
        let states = align_states_by_y(&converted_slots, &response_states);
        let pairs = pair_proofs_with_states(batch, &converted_slots, &states);
        let skipped = batch.len().saturating_sub(pairs.len());
        if skipped > 0 {
            log::warn!(
                "Batch {}: skipped {} of {} proofs that had no state of their own (will retry next sync)",
                batch_idx,
                skipped,
                batch.len()
            );
        }
        let mut spent_in_batch = 0usize;
        for (proof, state) in &pairs {
            match state {
                CashuProofState::Spent => {
                    move_proofs_to_spent(std::slice::from_ref(&proof.secret));
                    result.spent_found += 1;
                    spent_in_batch += 1;
                    let unit = unit_by_secret
                        .get(&proof.secret)
                        .map(|s| s.as_str())
                        .unwrap_or("sat");
                    if unit == "sat" {
                        result.sats_cleaned = result.sats_cleaned.saturating_add(proof.amount);
                    }
                    let entry = cleaned_by_unit_map.entry(unit.to_string()).or_insert(0);
                    *entry = entry.saturating_add(proof.amount);
                    if is_proof_pending_at_mint(&proof.secret) {
                        remove_from_pending_at_mint(std::slice::from_ref(&proof.secret));
                    }
                    log::debug!(
                        "Proof {} marked as spent ({})",
                        safe_slice(&proof.secret, 8),
                        format_cashu_amount(proof.amount, unit)
                    );
                }
                CashuProofState::Pending => {
                    result.pending_found += 1;
                    if !is_proof_pending_at_mint(&proof.secret) {
                        register_proofs_pending_at_mint(std::slice::from_ref(&proof.secret));
                        log::debug!(
                            "Proof {} registered as pending at mint",
                            safe_slice(&proof.secret, 8)
                        );
                    }
                }
                CashuProofState::Unspent => {
                    if is_proof_pending_at_mint(&proof.secret) {
                        remove_from_pending_at_mint(std::slice::from_ref(&proof.secret));
                        if should_revert_sync_proof_to_unspent(
                            proof.state,
                            CashuProofState::Unspent,
                            true,
                            proof.transaction_id.is_some(),
                        ) {
                            revert_proofs_to_spendable(std::slice::from_ref(&proof.secret));
                            log::info!(
                                "Proof {} reverted to spendable (payment failed)",
                                safe_slice(&proof.secret, 8)
                            );
                        } else {
                            log::debug!(
                                "Proof {} is {:?} locally while mint reports Unspent; refusing unsafe local revert",
                                safe_slice(&proof.secret, 8),
                                proof.state
                            );
                        }
                    }
                }
                CashuProofState::Reserved => {
                    if should_revert_sync_proof_to_unspent(
                        proof.state,
                        CashuProofState::Reserved,
                        false,
                        proof.transaction_id.is_some(),
                    ) {
                        revert_proofs_to_spendable(std::slice::from_ref(&proof.secret));
                        log::info!(
                            "Proof {} reverted from Reserved to Unspent (orphaned reserve)",
                            safe_slice(&proof.secret, 8)
                        );
                    } else {
                        log::debug!(
                            "Proof {} is {:?} (tx={:?}) - skipping revert",
                            safe_slice(&proof.secret, 8),
                            proof.state,
                            proof.transaction_id
                        );
                    }
                }
                CashuProofState::PendingSpent => {
                    // Never insert PendingSpent into PENDING_BY_MINT_SECRETS: that map
                    // is strictly for mint-in-flight melt/swap proofs that may revert
                    // locally on failure, whereas PendingSpent requires explicit revoke_send.
                    result.pending_found += 1;
                    log::debug!(
                        "Proof {} is PendingSpent (external send); leaving untouched until claimed or revoked",
                        safe_slice(&proof.secret, 8)
                    );
                }
            }
        }
        result.proofs_cleaned += spent_in_batch;
    }
    let mut cleaned_by_unit: Vec<(String, u64)> =
        cleaned_by_unit_map.into_iter().filter(|(_, v)| *v > 0).collect();
    cleaned_by_unit.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    result.cleaned_by_unit = cleaned_by_unit;
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(mint_url).await {
        log::warn!("Failed to sync wallet state after NUT-07 check: {}", e);
    }
    log::info!(
        "Sync complete for {}: {} spent, {} sats cleaned ({} unit(s))",
        mint_url,
        result.spent_found,
        result.sats_cleaned,
        result.cleaned_by_unit.len()
    );
    Ok(result)
}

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
    let mut by_unit_map: BTreeMap<String, u64> = BTreeMap::new();
    for (mint_url, result) in mints.iter().zip(results) {
        match result {
            Ok(r) => {
                total_result.spent_found += r.spent_found;
                total_result.proofs_cleaned += r.proofs_cleaned;
                total_result.sats_cleaned = total_result.sats_cleaned.saturating_add(r.sats_cleaned);
                total_result.pending_found += r.pending_found;
                for (u, v) in r.cleaned_by_unit {
                    let entry = by_unit_map.entry(u).or_insert(0);
                    *entry = entry.saturating_add(v);
                }
            }
            Err(e) => {
                log::warn!("Failed to sync with mint {}: {}", mint_url, e);
            }
        }
    }
    let mut cleaned_by_unit: Vec<(String, u64)> =
        by_unit_map.into_iter().filter(|(_, v)| *v > 0).collect();
    cleaned_by_unit.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    total_result.cleaned_by_unit = cleaned_by_unit;
    Ok(total_result)
}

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
                            if result.recovered_amount > 0 || !result.recovered_by_unit.is_empty() {
                                log::info!(
                                    "Recovered from mint quote {}: {:?}",
                                    quote_id,
                                    result.recovered_by_unit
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
                            if result.recovered_amount > 0 || !result.recovered_by_unit.is_empty() {
                                log::info!(
                                    "Recovered change from melt quote {}: {:?}",
                                    quote_id,
                                    result.recovered_by_unit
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

const ORPHAN_SYNC_BATCH_SIZE: usize = 100;
const MAX_ERRORS_PER_MINT: usize = 5;
pub(super) const IN_FLIGHT_MAX_AGE_SECS: u64 = 24 * 60 * 60;

pub async fn sync_orphaned_cdk_proofs_to_nostr() -> CashuResult<OrphanSyncResult> {
    use super::super::signals::WALLET_TOKENS;
    log::info!("Checking for orphaned CDK proofs not in NIP-60...");
    let mut result = OrphanSyncResult::default();
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        log::debug!("Cashu engine not initialized, skipping orphan sync");
        return Ok(result);
    }
    let mut known_ys: HashSet<String> = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.peek();
        tokens
            .iter()
            .filter(|t| super::super::events::is_published_nip60_event_id(&t.event_id))
            .flat_map(|t| {
                t.proofs
                    .iter()
                    .filter_map(|p| cashu_secret_to_y_hex(&p.secret).ok())
            })
            .collect()
    };
    let wallets = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::GetAllWalletsUnspentProofs,
    )
    .await
    {
        Ok(CashuWorkerResponse::AllWalletsProofs { wallets }) => wallets,
        Ok(other) => {
            result.errors.push(format!(
                "Unexpected response querying unspent proofs across wallets: {other:?}"
            ));
            return Ok(result);
        }
        Err(e) => {
            log::warn!("Failed to query unspent proofs across wallets: {}", e);
            result
                .errors
                .push(format!("Failed to query unspent proofs across wallets: {e}"));
            return Ok(result);
        }
    };
    let mut recovered_by_unit_map: BTreeMap<String, u64> = BTreeMap::new();
    for (raw_mint_url, raw_unit, engine_proofs) in wallets {
        let unit = normalize_cashu_unit(&raw_unit);
        if is_auth_unit(&unit) {
            continue;
        }
        let mint_url = super::super::utils::normalize_mint_url(&raw_mint_url);
        let Some(_lock_guard) = try_acquire_mint_lock(&mint_url) else {
            log::debug!(
                "Skipping orphan sync for {} - operation in progress",
                mint_url
            );
            result
                .errors
                .push(format!("Mint {mint_url} busy during orphan proof sync"));
            continue;
        };
        let potentially_orphaned: Vec<CashuProofDto> = engine_proofs
            .into_iter()
            .filter(|p| match cashu_secret_to_y_hex(&p.secret) {
                Ok(y) => !known_ys.contains(&y),
                Err(e) => {
                    log::warn!(
                        "Y_VALUE_COMPUTATION_FAILED in orphan check: proof_amount={}, error='{}' - skipping",
                        p.amount,
                        e
                    );
                    false
                }
            })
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
            match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckProofsSpent {
                mint_url: mint_url.clone(),
                proofs: chunk.to_vec(),
                fallback_individual: true,
            })
            .await
            {
                Ok(CashuWorkerResponse::ProofStates { states }) => {
                    for (proof, state_opt) in super::super::utils::align_proof_states_by_y(
                        chunk,
                        |p| p.secret.as_str(),
                        &states,
                    ) {
                        if state_opt == Some(CashuProofState::Unspent) {
                            confirmed_orphaned.push(proof.clone());
                        } else {
                            log::debug!(
                                "Proof is {:?} at mint, skipping (not truly orphaned)",
                                state_opt
                            );
                        }
                    }
                }
                Ok(_) => {}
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
            .map(|p| p.amount)
            .fold(0, |acc, a| acc.saturating_add(a));
        log::info!(
            "Confirmed {} orphaned proofs ({}) in CDK for {}, publishing to Nostr...",
            confirmed_orphaned.len(),
            format_cashu_amount(orphaned_amount, &unit),
            mint_url
        );
        let proof_data: Vec<ProofData> = confirmed_orphaned.iter().map(dto_to_proof_data).collect();
        match super::super::events::publish_orphaned_proofs_event(&mint_url, &proof_data, &unit)
            .await
        {
            Ok(event_id) => {
                log::info!("Published orphaned proofs to Nostr: {}", event_id);
                super::super::proofs::register_proofs_in_event_map(&event_id, &proof_data);
                for proof in &confirmed_orphaned {
                    if let Ok(y) = cashu_secret_to_y_hex(&proof.secret) {
                        known_ys.insert(y);
                    }
                }
                result.proofs_recovered += confirmed_orphaned.len();
                if unit == "sat" {
                    result.sats_recovered = result.sats_recovered.saturating_add(orphaned_amount);
                }
                let entry = recovered_by_unit_map.entry(unit.clone()).or_insert(0);
                *entry = entry.saturating_add(orphaned_amount);
            }
            Err(e) => {
                log::warn!("Failed to publish orphaned proofs: {}", e);
                result.errors.push(e);
            }
        }
    }
    let mut recovered_by_unit: Vec<(String, u64)> =
        recovered_by_unit_map.into_iter().filter(|(_, v)| *v > 0).collect();
    recovered_by_unit.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    result.recovered_by_unit = recovered_by_unit;
    if result.proofs_recovered > 0 {
        log::info!(
            "Recovered {} orphaned proofs ({} sats, {} unit(s)) from CDK to NIP-60",
            result.proofs_recovered,
            result.sats_recovered,
            result.recovered_by_unit.len()
        );
    }
    Ok(result)
}

pub(super) fn select_unrecorded_proofs(
    engine_proofs: &[CashuProofDto],
    known_secrets: &HashSet<String>,
) -> (Vec<CashuProofDto>, u64) {
    let unrecorded: Vec<CashuProofDto> = engine_proofs
        .iter()
        .filter(|p| !known_secrets.contains(&p.secret))
        .cloned()
        .collect();
    let amount = unrecorded
        .iter()
        .map(|p| p.amount)
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    (unrecorded, amount)
}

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

fn apply_recovered_token_to_list(
    tokens: &mut Vec<TokenData>,
    event_id: &str,
    mint_url: &str,
    unit: &str,
    proofs: &[ProofData],
    created_at: u64,
) {
    use super::super::utils::{mint_matches, normalize_mint_url};
    let recovered_secrets: HashSet<&str> = proofs.iter().map(|p| p.secret.as_str()).collect();
    for token in tokens.iter_mut() {
        if mint_matches(&token.mint, mint_url) {
            token
                .proofs
                .retain(|p| !recovered_secrets.contains(p.secret.as_str()));
        }
    }
    tokens.retain(|t| !t.proofs.is_empty());
    tokens.push(TokenData {
        event_id: event_id.to_string(),
        mint: normalize_mint_url(mint_url),
        unit: unit.to_string(),
        proofs: proofs.to_vec(),
        created_at,
    });
}

pub(super) fn record_recovered_token(
    event_id: &str,
    mint_url: &str,
    unit: &str,
    proofs: &[ProofData],
) {
    use super::super::signals::{update_wallet_balances, WALLET_TOKENS};
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        apply_recovered_token_to_list(
            &mut tokens,
            event_id,
            mint_url,
            unit,
            proofs,
            now_secs(),
        );
    }
    super::super::proofs::register_proofs_in_event_map(event_id, proofs);
    update_wallet_balances();
}

#[allow(dead_code)]
pub(super) async fn recover_unrecorded_proofs(mint_url: &str) -> CashuResult<RecoveryResult> {
    let norm_mint = super::super::utils::normalize_mint_url(mint_url);
    let Some(_lock_guard) = try_acquire_mint_lock(&norm_mint) else {
        log::debug!(
            "Skipping recover_unrecorded_proofs for {} - operation in progress",
            norm_mint
        );
        return Ok(RecoveryResult::none());
    };
    recover_unrecorded_proofs_locked(&norm_mint).await
}

pub(super) async fn recover_unrecorded_proofs_locked(
    mint_url: &str,
) -> CashuResult<RecoveryResult> {
    ensure_mint_in_engine(mint_url).await.map_err(|e| {
        super::super::errors::CashuWalletError::MintConnection {
            mint_url: mint_url.to_string(),
            message: e,
        }
    })?;
    let norm_mint = super::super::utils::normalize_mint_url(mint_url);
    let wallets = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::GetAllWalletsUnspentProofs,
    )
    .await
    .map_err(super::super::errors::CashuWalletError::Engine)?
    {
        CashuWorkerResponse::AllWalletsProofs { wallets } => wallets,
        other => {
            return Err(super::super::errors::CashuWalletError::Engine(format!(
                "Unexpected response loading unspent proofs: {other:?}"
            )));
        }
    };
    let known_proofs = get_all_proofs_for_mint(&norm_mint);
    let known_secrets: HashSet<String> = known_proofs.iter().map(|p| p.secret.clone()).collect();
    let mut recovered_sats = 0u64;
    let mut recovered_by_unit_map: BTreeMap<String, u64> = BTreeMap::new();
    let mut total_proofs = 0usize;
    let mut any_publish_failed = false;

    for (raw_mint, raw_unit, engine_proofs) in wallets {
        if !super::super::utils::mint_matches(&raw_mint, &norm_mint) {
            continue;
        }
        let unit = normalize_cashu_unit(&raw_unit);
        if is_auth_unit(&unit) {
            continue;
        }
        let (recovered, recovered_amount) = select_unrecorded_proofs(&engine_proofs, &known_secrets);
        if recovered.is_empty() {
            continue;
        }
        log::info!(
            "Found {} unrecorded proofs ({}) for mint {}",
            recovered.len(),
            format_cashu_amount(recovered_amount, &unit),
            norm_mint
        );
        let proof_data: Vec<ProofData> = recovered.iter().map(dto_to_proof_data).collect();
        match publish_recovered_proofs_token(&norm_mint, &unit, &proof_data).await {
            Ok(event_id) => {
                record_recovered_token(&event_id, &norm_mint, &unit, &proof_data);
                log::info!(
                    "Published {} recovered proofs ({}) as token event {}",
                    proof_data.len(),
                    format_cashu_amount(recovered_amount, &unit),
                    event_id
                );
            }
            Err(e) => {
                any_publish_failed = true;
                log::warn!(
                    "Recovered {} proofs ({}) locally but failed to publish their token event: {}",
                    proof_data.len(),
                    format_cashu_amount(recovered_amount, &unit),
                    e
                );
            }
        }
        total_proofs += recovered.len();
        if unit == "sat" {
            recovered_sats = recovered_sats.saturating_add(recovered_amount);
        }
        let entry = recovered_by_unit_map.entry(unit).or_insert(0);
        *entry = entry.saturating_add(recovered_amount);
    }
    if total_proofs == 0 {
        return Ok(RecoveryResult::none());
    }
    let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
    let mut recovered_by_unit: Vec<(String, u64)> =
        recovered_by_unit_map.into_iter().filter(|(_, v)| *v > 0).collect();
    recovered_by_unit.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    let summary_amounts: Vec<String> = recovered_by_unit
        .iter()
        .map(|(u, amt)| format_cashu_amount(*amt, u))
        .collect();
    let publish_note = if any_publish_failed {
        " (token event not published)"
    } else {
        ""
    };
    Ok(RecoveryResult {
        recovered_amount: recovered_sats,
        recovered_by_unit,
        message: Some(format!(
            "Recovered {} unrecorded proofs ({}){}",
            total_proofs,
            summary_amounts.join(", "),
            publish_note
        )),
    })
}

pub async fn check_cdk_orphan_proofs() -> (usize, u64) {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        log::debug!("check_cdk_orphan_proofs: Cashu engine not initialized");
        return (0, 0);
    }
    let mints = cashu_cdk_bridge::list_mints().await;
    if mints.is_empty() {
        return (0, 0);
    }
    let mut wallets_checked = 0;
    let mut total_pending_sats: u64 = 0;
    for mint_url in &mints {
        let mint_norm = super::super::utils::normalize_mint_url(mint_url);
        let Some(_lock_guard) = try_acquire_mint_lock(&mint_norm) else {
            log::debug!(
                "Skipping orphan proof check for {} - operation in progress",
                mint_norm
            );
            continue;
        };
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckAllPendingProofs {
            mint_url: mint_norm.clone(),
        })
        .await
        {
            Ok(CashuWorkerResponse::PendingProofsChecked { total_sats, by_unit }) => {
                if !by_unit.is_empty() {
                    let formatted: Vec<String> = by_unit
                        .iter()
                        .map(|(u, amt)| format_cashu_amount(*amt, u))
                        .collect();
                    log::info!(
                        "Orphan proof cleanup for {}: {} still pending",
                        mint_url,
                        formatted.join(", ")
                    );
                }
                total_pending_sats = total_pending_sats.saturating_add(total_sats);
                wallets_checked += 1;
            }
            Ok(_) => {
                wallets_checked += 1;
            }
            Err(e) => {
                log::warn!("Orphan proof check failed for {}: {}", mint_url, e);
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

    const TEST_KEYSET_ID: &str = "009a1f293253e41e";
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

    fn dto_proof(secret: &str, amount: u64) -> CashuProofDto {
        CashuProofDto {
            id: TEST_KEYSET_ID.to_string(),
            amount,
            secret: secret.to_string(),
            c: TEST_C_POINT.to_string(),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: CashuProofState::Unspent,
        }
    }

    fn state_of(secret: &str, state: CashuProofState) -> CashuProofStateEntry {
        CashuProofStateEntry {
            y_hex: cashu_secret_to_y_hex(secret).unwrap(),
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
        assert_eq!(converted.len(), 3);
        assert!(converted[0].is_some());
        assert!(converted[1].is_none());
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
        let response = [
            state_of("gamma", CashuProofState::Spent),
            state_of("alpha", CashuProofState::Unspent),
        ];
        let states = align_states_by_y(&converted, &response);
        assert_eq!(states.len(), 3);
        assert_eq!(states[0], Some(CashuProofState::Unspent));
        assert_eq!(states[1], None);
        assert_eq!(states[2], Some(CashuProofState::Spent));

        let partial = align_states_by_y(&converted, &[state_of("gamma", CashuProofState::Pending)]);
        assert_eq!(partial[0], None);
        assert_eq!(partial[2], Some(CashuProofState::Pending));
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
            state_of("alpha", CashuProofState::Spent),
            state_of("gamma", CashuProofState::Unspent),
        ];
        let states = align_states_by_y(&converted, &response);
        let pairs = pair_proofs_with_states(&batch, &converted, &states);
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].0.secret, "alpha");
        assert_eq!(pairs[0].1, CashuProofState::Spent);
        assert_eq!(pairs[1].0.secret, "gamma");
        assert_eq!(pairs[1].1, CashuProofState::Unspent);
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
            state_of("alpha", CashuProofState::PendingSpent),
            state_of("gamma", CashuProofState::Reserved),
        ];
        let states = align_states_by_y(&converted, &response);
        let pairs = pair_proofs_with_states(&batch, &converted, &states);
        assert_eq!(pairs.len(), 2);
        assert_eq!(
            (pairs[0].0.secret.as_str(), pairs[0].1),
            ("alpha", CashuProofState::PendingSpent)
        );
        assert_eq!(
            (pairs[1].0.secret.as_str(), pairs[1].1),
            ("gamma", CashuProofState::Reserved)
        );
        let short = pair_proofs_with_states(&batch, &converted, &states[..1]);
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].0.secret, "alpha");
    }

    #[test]
    fn select_unrecorded_proofs_returns_only_unknown_secrets_and_their_sum() {
        let held = [dto_proof("s1", 1), dto_proof("s2", 2), dto_proof("s3", 4)];
        let known: HashSet<String> = ["s2"].iter().map(|s| s.to_string()).collect();
        let (unrecorded, amount) = select_unrecorded_proofs(&held, &known);
        let secrets: Vec<String> = unrecorded.iter().map(|p| p.secret.clone()).collect();
        assert_eq!(secrets, vec!["s1".to_string(), "s3".to_string()]);
        assert_eq!(amount, 5);

        let all_known: HashSet<String> = ["s1", "s2", "s3"].iter().map(|s| s.to_string()).collect();
        let (none, zero) = select_unrecorded_proofs(&held, &all_known);
        assert!(none.is_empty());
        assert_eq!(zero, 0);
    }

    #[test]
    fn sync_state_never_reverts_pending_spent_or_spent() {
        // PendingSpent must NEVER revert even when mint reports Unspent and pending_at_mint is true.
        assert!(!should_revert_sync_proof_to_unspent(
            ProofState::PendingSpent,
            CashuProofState::Unspent,
            true,
            false
        ));
        assert!(!should_revert_sync_proof_to_unspent(
            ProofState::PendingSpent,
            CashuProofState::Reserved,
            false,
            false
        ));
        assert!(!should_revert_sync_proof_to_unspent(
            ProofState::Spent,
            CashuProofState::Unspent,
            true,
            false
        ));
        // Pending / Reserved mint-in-flight proofs MAY revert on Unspent when pending_at_mint,
        // or on orphaned Reserved without a transaction_id.
        assert!(should_revert_sync_proof_to_unspent(
            ProofState::Pending,
            CashuProofState::Unspent,
            true,
            false
        ));
        assert!(should_revert_sync_proof_to_unspent(
            ProofState::Reserved,
            CashuProofState::Reserved,
            false,
            false
        ));
        assert!(!should_revert_sync_proof_to_unspent(
            ProofState::Reserved,
            CashuProofState::Reserved,
            false,
            true
        ));
    }

    #[test]
    fn record_recovered_token_prunes_empty_token_shells() {
        let p_all_recovered = proof_data(TEST_KEYSET_ID, "sec-1", 64);
        let p_partial_recovered = proof_data(TEST_KEYSET_ID, "sec-2", 32);
        let p_remaining = proof_data(TEST_KEYSET_ID, "sec-3", 16);
        let p_other_mint = proof_data(TEST_KEYSET_ID, "sec-1", 8);

        let mut tokens = vec![
            TokenData {
                event_id: "ev-emptied".to_string(),
                mint: "https://mint.example/".to_string(),
                unit: "sat".to_string(),
                proofs: vec![p_all_recovered.clone()],
                created_at: 10,
            },
            TokenData {
                event_id: "ev-partial".to_string(),
                mint: "https://MINT.EXAMPLE".to_string(),
                unit: "sat".to_string(),
                proofs: vec![p_partial_recovered.clone(), p_remaining.clone()],
                created_at: 11,
            },
            TokenData {
                event_id: "ev-other-mint".to_string(),
                mint: "https://other.example".to_string(),
                unit: "sat".to_string(),
                proofs: vec![p_other_mint],
                created_at: 12,
            },
        ];

        apply_recovered_token_to_list(
            &mut tokens,
            "ev-recovered",
            "https://mint.example",
            "sat",
            &[p_all_recovered, p_partial_recovered],
            20,
        );

        assert!(
            !tokens.iter().any(|t| t.event_id == "ev-emptied"),
            "fully-drained TokenData shell must be removed"
        );
        assert!(tokens.iter().all(|t| !t.proofs.is_empty()));
        let partial = tokens
            .iter()
            .find(|t| t.event_id == "ev-partial")
            .expect("partially drained token stays");
        assert_eq!(partial.proofs.len(), 1);
        assert_eq!(partial.proofs[0].secret, "sec-3");

        let other = tokens
            .iter()
            .find(|t| t.event_id == "ev-other-mint")
            .expect("other mint token untouched");
        assert_eq!(other.proofs.len(), 1);

        let added = tokens
            .iter()
            .find(|t| t.event_id == "ev-recovered")
            .expect("recovered token appended");
        assert_eq!(added.mint, "https://mint.example");
        assert_eq!(added.proofs.len(), 2);
    }
}
