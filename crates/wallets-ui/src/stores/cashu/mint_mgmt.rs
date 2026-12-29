//! Mint management
//!
//! Functions for adding, removing, and managing mints.
//! Includes counter backup/restore for mint re-addition.
use super::engine_client;
use super::errors::CashuResult;
use super::internal::{
    build_preserved_non_unspent_tokens, get_non_spent_proofs_for_mint, inject_proofs_to_engine,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
};
use super::proofs::proof_data_to_dto;
use super::signals::{
    try_acquire_mint_lock, InFlightGuard, COUNTER_BACKUPS, PENDING_NOSTR_EVENTS, WALLET_STATE,
    WALLET_TOKENS,
};
use super::types::{
    ConsolidationResult, CounterBackup, DiscoveredMint, InFlightSendRequest, MintInfoDisplay,
    MintRecommendation, OperationType, ProofData, ProofState, TokenData, WalletTokensStoreStoreExt,
};
use super::utils::{mint_matches, normalize_mint_url};
use crate::platform::timestamp::now_secs;
use crate::stores::{cashu_cdk_bridge, nostr_client};
use dioxus::prelude::*;
use nostr::prelude::{Event, Filter, Kind};
use nostrblue_protocol::cashu_types::{
    CashuCurrencyUnit, CashuProofDto, CashuProofState, CashuWorkerRequest, CashuWorkerResponse,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::HashMap;
use std::sync::OnceLock;

const BATCH_PROOF_SIZE: usize = 100;
static WALLET_SNAPSHOT_PUBLISH_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn wallet_snapshot_publish_lock() -> &'static tokio::sync::Mutex<()> {
    WALLET_SNAPSHOT_PUBLISH_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn publish_wallet_snapshot(privkey: &str, mints: &[String]) -> Result<Event, String> {
    let seed_hex: Option<zeroize::Zeroizing<String>> =
        match super::internal::derive_wallet_seed().await {
            Ok(mut seed) => {
                let encoded = zeroize::Zeroizing::new(hex::encode(seed));
                zeroize::Zeroize::zeroize(&mut seed);
                Some(encoded)
            }
            Err(e) => {
                log::warn!(
                    "Could not read active wallet seed while updating kind-17375 snapshot: {}",
                    e
                );
                None
            }
        };
    let (event, _mint_urls) = super::init::build_wallet_snapshot_event(
        privkey,
        seed_hex.as_deref().map(String::as_str),
        mints,
    )
    .await?;
    Ok(event)
}

async fn publish_or_queue_wallet_snapshot(event: Event) -> Result<(), String> {
    let metadata = HashMap::new();
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Cashu,
        None,
        metadata,
    )
    .await;
    Ok(())
}

async fn queue_mint_deletion_event_durably(
    builder: nostr::event::EventBuilder,
) -> Result<(), String> {
    super::events::enqueue_cashu_event(builder, None, None).await
}

#[derive(Debug, Clone)]
pub struct KeysetCollision {
    pub keyset_id: String,
    pub existing_mint: String,
}

/// Check if a new mint has any keysets that collide with existing mints.
pub async fn check_keyset_collision(new_mint_url: &str) -> Result<Vec<KeysetCollision>, String> {
    log::debug!("Checking for keyset collisions with {}", new_mint_url);
    let mut extra_known_keysets: HashMap<String, String> = HashMap::new();
    {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        for token in tokens.iter() {
            for proof in &token.proofs {
                if let Some(keyset_id) = extract_keyset_id_from_proof(proof) {
                    extra_known_keysets
                        .entry(keyset_id)
                        .or_insert_with(|| token.mint.clone());
                }
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let proxy_url = crate::stores::ui::settings_store::get_proxy_url();
    #[cfg(target_arch = "wasm32")]
    let proxy_url = None;

    let collisions = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::CheckKeysetCollisions {
            new_mint_url: normalize_mint_url(new_mint_url),
            extra_known_keysets,
            proxy_url,
        },
    )
    .await?
    {
        CashuWorkerResponse::KeysetCollisions { collisions } => collisions,
        other => {
            return Err(format!(
                "Unexpected response checking keyset collisions: {other:?}"
            ));
        }
    };
    let result: Vec<KeysetCollision> = collisions
        .into_iter()
        .map(|(keyset_id, existing_mint)| {
            log::warn!(
                "Keyset collision detected! Keyset {} exists on both {} and {}",
                keyset_id,
                existing_mint,
                new_mint_url
            );
            KeysetCollision {
                keyset_id,
                existing_mint,
            }
        })
        .collect();
    if result.is_empty() {
        log::debug!("No keyset collisions found for {}", new_mint_url);
    }
    Ok(result)
}

const KEYSET_ID_STRLEN_V1: usize = 16;
const KEYSET_ID_STRLEN_V2: usize = 66;

fn is_valid_keyset_id(id: &str) -> bool {
    (id.len() == KEYSET_ID_STRLEN_V1 || id.len() == KEYSET_ID_STRLEN_V2)
        && !id.contains('_')
        && id.chars().all(|c| c.is_ascii_hexdigit())
}

fn extract_keyset_id_from_proof(proof: &ProofData) -> Option<String> {
    if is_valid_keyset_id(&proof.id) {
        return Some(proof.id.clone());
    }
    None
}

pub fn get_mints() -> Vec<String> {
    WALLET_STATE
        .read()
        .as_ref()
        .map(|w| w.mints.clone())
        .unwrap_or_default()
}

pub fn get_mint_spendable_balance(mint_url: &str) -> u64 {
    get_mint_unit_spendable_balance(mint_url, "sat")
}

pub fn get_mint_unit_spendable_balance(mint_url: &str, unit: &str) -> u64 {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url) && t.unit == unit)
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state == ProofState::Unspent)
        .map(|p| p.amount)
        .fold(0u64, |acc, amt| acc.saturating_add(amt))
}

pub fn get_mint_proof_count(mint_url: &str) -> usize {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url))
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state == ProofState::Unspent)
        .count()
}

pub fn get_total_proof_count() -> usize {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state == ProofState::Unspent)
        .count()
}

/// Strictly read-only mint info fetch via the Cashu engine.
pub async fn get_mint_info(mint_url: &str) -> Result<MintInfoDisplay, String> {
    log::info!("Fetching mint info for: {}", mint_url);
    let normalized = normalize_mint_url(mint_url);
    #[cfg(not(target_arch = "wasm32"))]
    let proxy_url = crate::stores::ui::settings_store::get_proxy_url();
    #[cfg(target_arch = "wasm32")]
    let proxy_url = None;

    let mint_info = match engine_client::call_cashu_engine_str(CashuWorkerRequest::FetchMintInfo {
        mint_url: normalized,
        read_only: true,
        proxy_url,
    })
    .await
    .map_err(|e| format!("Failed to fetch mint info: {}", e))?
    {
        CashuWorkerResponse::MintInfo { info: Some(info) } => info,
        CashuWorkerResponse::MintInfo { info: None } => {
            return Err("Mint returned empty info".to_string());
        }
        other => return Err(format!("Unexpected response fetching mint info: {other:?}")),
    };
    Ok(MintInfoDisplay {
        name: mint_info.name,
        description: mint_info.description,
        description_long: mint_info.description_long,
        supported_nuts: mint_info.supported_nuts,
        contact: mint_info.contact,
        motd: mint_info.motd,
        version: mint_info.version,
    })
}

/// Save keyset counters before removing a mint.
pub async fn backup_mint_counters(mint_url: &str) -> CashuResult<()> {
    log::info!("Backing up counters for mint: {}", mint_url);
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err(super::errors::CashuWalletError::Database(
            "Localstore not initialized".to_string(),
        ));
    }
    let counters = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::BackupMintCounters {
            mint_url: normalize_mint_url(mint_url),
        },
    )
    .await
    {
        Ok(CashuWorkerResponse::Counters { counters }) => counters,
        Ok(_) => Vec::new(),
        Err(e) => {
            log::warn!("Cannot backup counters for {}: {}", mint_url, e);
            return Ok(());
        }
    };
    if counters.is_empty() {
        log::debug!("No non-zero counters to backup for mint {}", mint_url);
        return Ok(());
    }
    let backup = CounterBackup {
        mint_url: mint_url.to_string(),
        counters,
        created_at: now_secs(),
    };
    let mut backups = COUNTER_BACKUPS.write();
    if let Some(existing) = backups.iter_mut().find(|b| b.mint_url == mint_url) {
        *existing = backup;
        log::info!("Updated counter backup for mint {}", mint_url);
    } else {
        backups.push(backup);
        log::info!("Created counter backup for mint {}", mint_url);
    }
    Ok(())
}

/// Restore keyset counters after re-adding a mint.
pub async fn restore_mint_counters(mint_url: &str) -> CashuResult<()> {
    let backup = {
        let backups = COUNTER_BACKUPS.read();
        backups.iter().find(|b| b.mint_url == mint_url).cloned()
    };
    let Some(backup) = backup else {
        log::debug!("No counter backup found for mint {}", mint_url);
        return Ok(());
    };
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err(super::errors::CashuWalletError::Database(
            "Localstore not initialized".to_string(),
        ));
    }
    log::info!(
        "Restoring {} counter(s) for mint {}",
        backup.counters.len(),
        mint_url
    );
    engine_client::call_cashu_engine_str(CashuWorkerRequest::RestoreMintCounters {
        mint_url: normalize_mint_url(mint_url),
        counters: backup.counters,
    })
    .await
    .map_err(super::errors::CashuWalletError::Database)?;
    log::info!("Counter restore complete for mint {}", mint_url);
    Ok(())
}

/// Validate a mint URL before it enters the wallet: HTTPS (or exact loopback) + NUT-04 & NUT-05.
pub async fn validate_mint_for_wallet(mint_url: &str) -> Result<(), String> {
    use url::Url;
    let mint_url = normalize_mint_url(mint_url);
    let url = Url::parse(&mint_url).map_err(|e| format!("Invalid URL format: {}", e))?;
    let is_loopback = matches!(
        url.host_str(),
        Some("localhost") | Some("127.0.0.1") | Some("::1")
    );
    if url.scheme() != "https" && !is_loopback {
        return Err("Mint URL must use HTTPS".to_string());
    }
    let mint_info = get_mint_info(&mint_url).await?;
    let has_nut4 = mint_info.supported_nuts.contains(&4);
    let has_nut5 = mint_info.supported_nuts.contains(&5);
    if !has_nut4 || !has_nut5 {
        return Err(format!(
            "Mint doesn't support required features. NUT-4: {}, NUT-5: {}",
            has_nut4, has_nut5,
        ));
    }
    Ok(())
}

pub async fn add_mint(mint_url: &str) -> Result<(), String> {
    let mint_url = normalize_mint_url(mint_url);
    log::info!("Adding mint: {}", mint_url);
    let existing_mints = get_mints();
    let normalized_existing: Vec<String> = existing_mints
        .iter()
        .map(|m| normalize_mint_url(m))
        .collect();
    if normalized_existing.contains(&mint_url) {
        return Err("Mint already exists in wallet".to_string());
    }
    validate_mint_for_wallet(&mint_url).await?;
    match check_keyset_collision(&mint_url).await {
        Ok(collisions) if !collisions.is_empty() => {
            log::warn!(
                "Keyset collision warning for {}: {} collision(s) detected.",
                mint_url,
                collisions.len()
            );
            for collision in &collisions {
                log::warn!(
                    "  - Keyset {} already exists on {}",
                    collision.keyset_id,
                    collision.existing_mint
                );
            }
        }
        Ok(_) => {
            log::debug!("No keyset collisions detected for {}", mint_url);
        }
        Err(e) => {
            log::warn!("Could not check for keyset collisions: {}", e);
        }
    }
    let _wallet_snapshot_guard = wallet_snapshot_publish_lock().lock().await;
    let (privkey, staged_mints) = {
        let state = WALLET_STATE.read();
        let wallet_state = state.as_ref().ok_or("Wallet not initialized")?;
        let normalized_existing: Vec<String> = wallet_state
            .mints
            .iter()
            .map(|m| normalize_mint_url(m))
            .collect();
        if normalized_existing.contains(&mint_url) {
            return Err("Mint already exists in wallet".to_string());
        }
        let privkey = wallet_state
            .privkey
            .clone()
            .ok_or("Wallet private key not available")?;
        let mut staged_mints = wallet_state.mints.clone();
        staged_mints.push(mint_url.clone());
        (privkey, staged_mints)
    };
    let wallet_snapshot_event = publish_wallet_snapshot(privkey.as_str(), &staged_mints).await?;
    match publish_or_queue_wallet_snapshot(wallet_snapshot_event).await {
        Ok(()) => {
            let mut state = WALLET_STATE.write();
            let wallet_state = state.as_mut().ok_or("Wallet not initialized")?;
            let normalized_existing: Vec<String> = wallet_state
                .mints
                .iter()
                .map(|m| normalize_mint_url(m))
                .collect();
            if !normalized_existing.contains(&mint_url) {
                wallet_state.mints.push(mint_url.clone());
            }
            log::info!("Published updated wallet event with new mint");
        }
        Err(e) => {
            log::error!("{e}");
            return Err(e);
        }
    }
    log::info!("Successfully added mint: {}", mint_url);
    if let Err(e) = restore_mint_counters(&mint_url).await {
        log::warn!("Failed to restore counters for {}: {}", mint_url, e);
    }
    let mint_url_owned = mint_url.clone();
    let session_gen = crate::stores::auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("cashu_restore_mint_proofs", async move {
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        if let Err(e) = restore_proofs_from_mint(&mint_url_owned).await {
            log::warn!(
                "Background restoration failed for {}: {}",
                mint_url_owned,
                e
            );
        }
    });
    Ok(())
}

pub(crate) async fn register_received_mint_in_wallet_state(mint_url: &str) -> Result<(), String> {
    let mint_url = normalize_mint_url(mint_url);
    let _wallet_snapshot_guard = wallet_snapshot_publish_lock().lock().await;
    let (privkey, staged_mints) = {
        let state = WALLET_STATE.read();
        let wallet_state = state.as_ref().ok_or("Wallet not initialized")?;
        if wallet_state.mints.iter().any(|m| mint_matches(m, &mint_url)) {
            return Ok(());
        }
        let privkey = wallet_state
            .privkey
            .clone()
            .ok_or("Wallet private key not available")?;
        let mut staged_mints = wallet_state.mints.clone();
        staged_mints.push(mint_url.clone());
        (privkey, staged_mints)
    };
    {
        let mut state = WALLET_STATE.write();
        if let Some(wallet_state) = state.as_mut()
            && !wallet_state.mints.iter().any(|m| mint_matches(m, &mint_url))
        {
            wallet_state.mints.push(mint_url.clone());
        }
    }
    let wallet_snapshot_event = publish_wallet_snapshot(privkey.as_str(), &staged_mints).await?;
    publish_or_queue_wallet_snapshot(wallet_snapshot_event).await?;
    log::info!(
        "Added newly received mint {} to WALLET_STATE and queued kind:17375 snapshot",
        mint_url
    );
    Ok(())
}

pub async fn restore_proofs_from_mint(mint_url: &str) -> CashuResult<u64> {
    let normalized_mint = normalize_mint_url(mint_url);
    let _lock_guard = try_acquire_mint_lock(&normalized_mint).ok_or_else(|| {
        super::errors::CashuWalletError::MintConnection {
            mint_url: normalized_mint.clone(),
            message: format!("Another operation is in progress for mint: {}", normalized_mint),
        }
    })?;
    log::info!("Starting proof restoration for mint: {}", normalized_mint);
    match super::recovery::restore_wallet_proofs_locked(&normalized_mint).await {
        Ok(restored_sats) => {
            if restored_sats > 0 {
                log::info!("Restored {} sats from mint {}", restored_sats, normalized_mint);
                if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&normalized_mint).await
                {
                    log::warn!("Failed to sync after restoration: {}", e);
                }
            } else {
                log::debug!("No proofs to restore from mint {}", normalized_mint);
            }
            Ok(restored_sats)
        }
        Err(e) => {
            log::warn!("Restore failed for mint {}: {}", normalized_mint, e);
            Err(super::errors::CashuWalletError::Engine(e))
        }
    }
}

pub async fn remove_mint(mint_url: &str) -> Result<(usize, u64), String> {
    let normalized_mint_url = normalize_mint_url(mint_url);
    let _mint_lock_guard = try_acquire_mint_lock(&normalized_mint_url).ok_or_else(|| {
        format!(
            "Operation already in progress for mint: {}",
            normalized_mint_url
        )
    })?;
    if let Err(e) = backup_mint_counters(&normalized_mint_url).await {
        log::warn!(
            "Failed to backup counters for {}: {}",
            normalized_mint_url,
            e
        );
    }
    log::info!("Removing mint: {}", normalized_mint_url);
    let _wallet_snapshot_guard = wallet_snapshot_publish_lock().lock().await;
    let (event_ids_to_delete, total_amount, token_count) = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        let mint_tokens: Vec<_> = tokens
            .iter()
            .filter(|t| mint_matches(&t.mint, &normalized_mint_url))
            .collect();
        let event_ids: Vec<String> = mint_tokens.iter().map(|t| t.event_id.clone()).collect();
        let amount: u64 = mint_tokens
            .iter()
            .flat_map(|t| &t.proofs)
            .map(|p| p.amount)
            .fold(0u64, |acc, amt| acc.saturating_add(amt));
        (event_ids, amount, mint_tokens.len())
    };
    log::info!(
        "Found {} token events worth {} sats to remove",
        token_count,
        total_amount
    );
    let (wallet_privkey, remaining_mints) = {
        let state_read = WALLET_STATE.read();
        let wallet_state = state_read.as_ref().ok_or("Wallet not initialized")?;
        let privkey = wallet_state
            .privkey
            .clone()
            .ok_or("Wallet private key not available")?;
        let mut remaining_mints = wallet_state.mints.clone();
        remaining_mints.retain(|m| !mint_matches(m, &normalized_mint_url));
        (privkey, remaining_mints)
    };
    let client = nostr_client::NOSTR_CLIENT.read().as_ref().cloned();
    let wallet_snapshot_event =
        publish_wallet_snapshot(wallet_privkey.as_str(), &remaining_mints).await?;
    publish_or_queue_wallet_snapshot(wallet_snapshot_event).await?;
    log::info!("Published or queued updated wallet event after mint removal");
    if !event_ids_to_delete.is_empty() {
        let mut tags = Vec::new();
        for event_id in &event_ids_to_delete {
            match nostr::event::EventId::parse(event_id) {
                Ok(parsed) => tags.push(nostr::event::Tag::event(parsed)),
                Err(error) => {
                    log::debug!(
                        "Skipping non-Nostr token event ID {} during mint removal deletion tagging: {}",
                        event_id,
                        error
                    );
                }
            }
        }
        if !tags.is_empty() {
            tags.push(nostr::event::Tag::custom("k", ["7375"]));
            let deletion_builder = nostr::event::EventBuilder::new(
                Kind::from(5),
                format!("Removed mint: {}", normalized_mint_url),
            )
            .tags(tags);
            if let Some(_client) = client.as_ref() {
                match crate::stores::publish_queue::signing::sign_event_builder(
                    deletion_builder.clone(),
                )
                .await
                {
                    Ok(signed_event) => {
                        crate::stores::publish_queue::enqueue(
                            signed_event,
                            crate::stores::publish_queue::types::QueueEventType::Cashu,
                            None,
                            HashMap::new(),
                        )
                        .await;
                        log::info!(
                            "Queued deletion event for {} token events",
                            event_ids_to_delete.len()
                        );
                    }
                    Err(e) => {
                        log::warn!("Failed to sign deletion event, queuing unsigned: {}", e);
                        queue_mint_deletion_event_durably(deletion_builder)
                            .await
                            .map_err(|queue_err| {
                                format!(
                                    "Failed to queue mint deletion event for retry: {}",
                                    queue_err
                                )
                            })?;
                    }
                }
            } else {
                log::warn!("Client not initialized, queuing deletion event for retry");
                queue_mint_deletion_event_durably(deletion_builder)
                    .await
                    .map_err(|queue_err| {
                        format!(
                            "Failed to queue mint deletion event for retry: {}",
                            queue_err
                        )
                    })?;
            }
        }
    }
    let pending_event_ids_to_remove: Vec<String> = PENDING_NOSTR_EVENTS
        .read()
        .iter()
        .filter(|event| {
            event
                .mint_url
                .as_ref()
                .is_some_and(|mint| mint_matches(mint, &normalized_mint_url))
        })
        .map(|event| event.id.clone())
        .collect();
    if cashu_cdk_bridge::is_wallet_engine_ready() {
        for event_id in &pending_event_ids_to_remove {
            engine_client::remove_pending_event(event_id)
                .await
                .map_err(|e| format!("Failed to remove pending mint event {}: {}", event_id, e))?;
        }
        if let Err(e) = engine_client::call_cashu_engine_str(CashuWorkerRequest::RemoveMint {
            mint_url: normalized_mint_url.clone(),
        })
        .await
        {
            log::warn!(
                "Failed to remove mint {} from Cashu engine: {}",
                normalized_mint_url,
                e
            );
        }
    }
    {
        PENDING_NOSTR_EVENTS.write().retain(|event| {
            !event
                .mint_url
                .as_ref()
                .is_some_and(|mint| mint_matches(mint, &normalized_mint_url))
        });
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens_write = data.write();
        tokens_write.retain(|t| !mint_matches(&t.mint, &normalized_mint_url));
    }
    {
        let mut state_write = WALLET_STATE.write();
        let wallet_state = state_write.as_mut().ok_or("Wallet not initialized")?;
        wallet_state
            .mints
            .retain(|m| !mint_matches(m, &normalized_mint_url));
    }
    super::proofs::rebuild_proof_event_map();
    super::signals::update_wallet_balances();
    log::info!(
        "Removed mint {} ({} sats)",
        normalized_mint_url,
        total_amount
    );
    Ok((token_count, total_amount))
}

async fn reconcile_after_consolidation(
    mint_url: &str,
    unit_str: &str,
    currency_unit: &CashuCurrencyUnit,
    event_secrets_before: &[(String, Vec<String>)],
) -> Result<(usize, u64), String> {
    let non_spent = get_non_spent_proofs_for_mint(mint_url, currency_unit.clone()).await?;
    let proofs_after = non_spent.unspent.len();
    let after_amount: u64 = non_spent
        .unspent
        .iter()
        .map(|p| p.amount)
        .fold(0u64, u64::saturating_add);
    let retained_secrets: std::collections::HashSet<String> = non_spent
        .unspent
        .iter()
        .map(|p| p.secret.clone())
        .collect();
    let mut replacement_tokens = build_preserved_non_unspent_tokens(
        mint_url,
        unit_str,
        event_secrets_before,
        &non_spent.non_unspent,
        &non_spent.protected_secrets,
    );
    let mut replacement_published = false;
    if !non_spent.unspent.is_empty() {
        let del_candidates = safe_nip09_deletion_event_ids(
            event_secrets_before,
            &retained_secrets,
            &non_spent.protected_secrets,
            true,
        );
        let event_id = match super::events::publish_token_event(
            mint_url,
            unit_str,
            &non_spent.unspent,
            del_candidates,
            None,
        )
        .await
        {
            Ok(id) => {
                log::info!("Queued consolidation token event: {}", id);
                replacement_published = true;
                id
            }
            Err(e) => {
                log::warn!(
                    "Consolidation succeeded at {} but NIP-60 publish failed ({}); recording local placeholder for orphan sync",
                    mint_url,
                    e
                );
                format!("pending_{}", uuid::Uuid::new_v4())
            }
        };
        replacement_tokens.push(TokenData {
            event_id,
            mint: mint_url.to_string(),
            unit: unit_str.to_string(),
            proofs: non_spent.unspent,
            created_at: now_secs(),
        });
    } else {
        replacement_published = true;
    }
    let safe_deletions = safe_nip09_deletion_event_ids(
        event_secrets_before,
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
        log::error!("Failed to update WALLET_TOKENS after consolidation: {}", e);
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
        log::error!("Failed to queue deletion event after consolidation: {}", e);
    }
    super::signals::update_wallet_balances();
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(mint_url).await {
        log::warn!(
            "Failed to sync WalletRepository state after consolidation: {}",
            e
        );
    }
    Ok((proofs_after, after_amount))
}

/// Consolidate proofs for a mint via swap.
pub async fn consolidate_proofs(mint_url: String) -> Result<ConsolidationResult, String> {
    let mint_url = normalize_mint_url(&mint_url);
    log::info!("Consolidating proofs for mint: {}", mint_url);
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err("Localstore not initialized - cannot safely persist proofs".to_string());
    }
    let (ui_unspent_dtos, unit_str) = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        let mint_tokens: Vec<_> = tokens
            .iter()
            .filter(|t| mint_matches(&t.mint, &mint_url))
            .collect();
        if mint_tokens.is_empty() {
            return Err("No tokens found for this mint".to_string());
        }
        let mut unspent_dtos = Vec::new();
        let mut detected_unit: Option<String> = None;
        for token in &mint_tokens {
            let token_unspent: Vec<&ProofData> = token
                .proofs
                .iter()
                .filter(|p| p.state == ProofState::Unspent)
                .collect();
            if token_unspent.is_empty() {
                continue;
            }
            if let Some(ref existing) = detected_unit {
                if &token.unit != existing {
                    return Err(format!(
                        "Mixed units in mint proofs: '{}' and '{}' - cannot consolidate",
                        existing, token.unit,
                    ));
                }
            } else {
                detected_unit = Some(token.unit.clone());
            }
            for proof in token_unspent {
                unspent_dtos.push(proof_data_to_dto(proof));
            }
        }
        let unit = detected_unit.ok_or("No spendable proofs found to consolidate")?;
        (unspent_dtos, unit)
    };
    let event_secrets_before = snapshot_mint_event_secrets(&mint_url, &unit_str);
    let currency_unit = CashuCurrencyUnit::from_unit_str(&unit_str);
    inject_proofs_to_engine(&mint_url, &unit_str, ui_unspent_dtos, true).await?;
    let before_non_spent = get_non_spent_proofs_for_mint(&mint_url, currency_unit.clone()).await?;
    let all_proofs: Vec<ProofData> = before_non_spent.unspent;
    let proofs_before = all_proofs.len();
    if proofs_before <= 8 {
        log::info!("Wallet already optimized with {} proofs", proofs_before);
        return Ok(ConsolidationResult {
            proofs_before,
            proofs_after: proofs_before,
            fee_paid: 0,
        });
    }
    let total_amount: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    log::info!(
        "Consolidating {} unspent proofs worth {} sats",
        proofs_before,
        total_amount
    );
    let tx_id = format!("swap_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = all_proofs.iter().map(|p| p.secret.clone()).collect();
    let in_flight = InFlightSendRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        proof_secrets,
        amount: total_amount,
        operation_type: OperationType::Swap,
        created_at: now_secs(),
    };
    super::signals::add_in_flight_send_request(in_flight);
    let mut in_flight_guard = InFlightGuard::new(tx_id.clone());
    let total_batches = all_proofs.chunks(BATCH_PROOF_SIZE).count();
    for (batch_idx, proof_batch) in all_proofs.chunks(BATCH_PROOF_SIZE).enumerate() {
        let batch_amount: u64 = proof_batch
            .iter()
            .map(|p| p.amount)
            .fold(0u64, |acc, amt| acc.saturating_add(amt));
        log::debug!(
            "Swapping batch {}/{} with {} proofs ({} sats)",
            batch_idx + 1,
            total_batches,
            proof_batch.len(),
            batch_amount
        );
        let batch_dtos: Vec<CashuProofDto> = proof_batch.iter().map(proof_data_to_dto).collect();
        if let Err(e) = engine_client::call_cashu_engine_str(CashuWorkerRequest::SwapProofs {
            mint_url: mint_url.clone(),
            unit: unit_str.clone(),
            proofs: batch_dtos.clone(),
            amount: None,
            conditions: None,
            include_fee: false,
            batch_size: BATCH_PROOF_SIZE,
            split_target_none: true,
        })
        .await
        {
            log::warn!(
                "Swap failed on batch {}/{}, syncing proof states with mint: {}",
                batch_idx + 1,
                total_batches,
                e
            );
            let mut has_spent = false;
            match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckProofsSpent {
                mint_url: mint_url.clone(),
                proofs: batch_dtos,
                fallback_individual: false,
            })
            .await
            {
                Ok(CashuWorkerResponse::ProofStates { states }) => {
                    let aligned = super::utils::align_proof_states_by_y(
                        proof_batch,
                        |p| p.secret.as_str(),
                        &states,
                    );
                    has_spent = aligned
                        .iter()
                        .any(|(_, s)| *s == Some(CashuProofState::Spent));
                }
                Ok(_) => {}
                Err(sync_err) => {
                    log::warn!("NUT-07 check failed: {}", sync_err);
                }
            }
            if batch_idx > 0 || has_spent {
                log::warn!(
                    "Partial consolidation state change ({} batch(es) succeeded, has_spent={}); reconciling WALLET_TOKENS and NIP-60",
                    batch_idx,
                    has_spent
                );
                if let Err(rec_err) = reconcile_after_consolidation(
                    &mint_url,
                    &unit_str,
                    &currency_unit,
                    &event_secrets_before,
                )
                .await
                {
                    log::warn!(
                        "Failed to reconcile wallet state after partial consolidation: {}",
                        rec_err
                    );
                }
            }
            return Err(format!(
                "Swap failed on batch {}/{}: {}",
                batch_idx + 1,
                total_batches,
                e,
            ));
        }
    }
    super::signals::remove_in_flight_send_request(&tx_id);
    in_flight_guard.dismiss();
    let (proofs_after, after_amount) = reconcile_after_consolidation(
        &mint_url,
        &unit_str,
        &currency_unit,
        &event_secrets_before,
    )
    .await?;
    let fee_paid = total_amount.saturating_sub(after_amount);
    log::info!(
        "Consolidation complete: {} -> {} proofs (fee paid: {} sats)",
        proofs_before,
        proofs_after,
        fee_paid
    );
    Ok(ConsolidationResult {
        proofs_before,
        proofs_after,
        fee_paid,
    })
}

pub async fn consolidate_all_mints() -> Result<Vec<(String, ConsolidationResult)>, String> {
    let mints = get_mints();
    if mints.is_empty() {
        return Ok(vec![]);
    }
    let futures: Vec<_> = mints
        .iter()
        .map(|mint| {
            let mint = mint.clone();
            async move {
                let result = consolidate_proofs(mint.clone()).await;
                (mint, result)
            }
        })
        .collect();
    let results = futures::future::join_all(futures).await;
    let mut output = Vec::new();
    for (mint, result) in results {
        match result {
            Ok(r) => output.push((mint, r)),
            Err(e) => log::warn!("Failed to consolidate {}: {}", mint, e),
        }
    }
    Ok(output)
}

/// Discover mints via NIP-87 announcements and recommendations.
pub async fn discover_mints() -> Result<Vec<DiscoveredMint>, String> {
    log::info!("Discovering mints via NIP-87");
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    nostr_client::ensure_relays_ready(&client).await;
    let mint_filter = Filter::new().kind(Kind::from(38172)).limit(50);
    let recommendation_filter = Filter::new()
        .kind(Kind::from(38000))
        .custom_tag(nostr::filter::SingleLetterTag::LOWERCASE_K, "38172")
        .limit(100);
    let mint_events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![mint_filter, recommendation_filter]),
        crate::stores::nostr_client::FetchProfile::Discovery,
    )
    .await
    .map_err(|e| format!("Failed to fetch mint events: {}", e))?;
    let recommendation_events: std::collections::BTreeSet<nostr::event::Event> = mint_events
        .iter()
        .filter(|e| e.kind.as_u16() == 38000)
        .cloned()
        .collect();
    let mint_events: std::collections::BTreeSet<nostr::event::Event> = mint_events
        .into_iter()
        .filter(|e| e.kind.as_u16() == 38172)
        .collect();
    log::info!(
        "Found {} mint announcements, {} recommendations",
        mint_events.len(),
        recommendation_events.len()
    );
    let mut mints_by_url: HashMap<String, DiscoveredMint> = HashMap::new();
    for event in mint_events.iter() {
        let url = event.tags.iter().find_map(|tag| {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"u") {
                values.get(1).map(|s| s.to_string())
            } else {
                None
            }
        });
        let Some(url) = url else { continue };
        let mint_pubkey = event.tags.iter().find_map(|tag| {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"d") {
                values.get(1).map(|s| s.to_string())
            } else {
                None
            }
        });
        let nuts = event.tags.iter().find_map(|tag| {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"nuts") {
                values.get(1).map(|s| s.to_string())
            } else {
                None
            }
        });
        let network = event.tags.iter().find_map(|tag| {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"n") {
                values.get(1).map(|s| s.to_string())
            } else {
                None
            }
        });
        let (name, description) = if !event.content.is_empty() {
            if let Ok(metadata) = serde_json::from_str::<serde_json::Value>(&event.content) {
                (
                    metadata
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    metadata
                        .get("about")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                )
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        mints_by_url.insert(
            url.clone(),
            DiscoveredMint {
                url,
                name,
                description,
                nuts,
                network,
                mint_pubkey,
                author_pubkey: event.pubkey.to_hex(),
                recommendation_count: 0,
                recommenders: Vec::new(),
                recommendations: Vec::new(),
            },
        );
    }
    for event in recommendation_events.iter() {
        for tag in event.tags.iter() {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"u")
                && let Some(url) = values.get(1)
            {
                let is_cashu = values.get(2).map(|t| *t == "cashu").unwrap_or(true);
                if is_cashu && url.starts_with("http") {
                    let recommender = event.pubkey.to_hex();
                    let recommendation = MintRecommendation {
                        recommender: recommender.clone(),
                        content: event.content.clone(),
                    };
                    if let Some(mint) = mints_by_url.get_mut(*url) {
                        if !mint.recommenders.contains(&recommender) {
                            mint.recommenders.push(recommender);
                            mint.recommendation_count += 1;
                            mint.recommendations.push(recommendation);
                        }
                    } else {
                        mints_by_url.insert(
                            url.to_string(),
                            DiscoveredMint {
                                url: url.to_string(),
                                name: None,
                                description: None,
                                nuts: None,
                                network: Some("mainnet".to_string()),
                                mint_pubkey: None,
                                author_pubkey: String::new(),
                                recommendation_count: 1,
                                recommenders: vec![recommender],
                                recommendations: vec![recommendation],
                            },
                        );
                    }
                }
            }
        }
    }
    let mut mints: Vec<DiscoveredMint> = mints_by_url.into_values().collect();
    mints.sort_compact_by_key(|b| std::cmp::Reverse(b.recommendation_count));
    log::info!("Discovered {} unique mints", mints.len());
    Ok(mints)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proof_with_id(id: &str) -> ProofData {
        ProofData {
            id: id.to_string(),
            amount: 1,
            secret: "test-secret".to_string(),
            c: "02".to_string(),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: super::super::types::ProofState::Unspent,
            transaction_id: None,
            state_set_at: None,
        }
    }

    const KEYSET_ID_V1: &str = "009a1f293253e41e";
    const KEYSET_ID_V2: &str = "01adc013fa9d85171586660abab27579888611659d357bc86bc09cb26eee8bc035";

    #[test]
    fn accepts_keyset_ids_in_cdks_string_form() {
        assert!(is_valid_keyset_id(KEYSET_ID_V1));
        assert!(is_valid_keyset_id(KEYSET_ID_V2));
        assert_eq!(
            extract_keyset_id_from_proof(&proof_with_id(KEYSET_ID_V1)).as_deref(),
            Some(KEYSET_ID_V1)
        );
        assert_eq!(
            extract_keyset_id_from_proof(&proof_with_id(KEYSET_ID_V2)).as_deref(),
            Some(KEYSET_ID_V2)
        );
        assert!(is_valid_keyset_id(&KEYSET_ID_V1.to_uppercase()));
    }

    #[test]
    fn rejects_keyset_ids_without_the_version_prefix() {
        let v1_body = &KEYSET_ID_V1[2..];
        let v2_body = &KEYSET_ID_V2[2..];
        assert!(!is_valid_keyset_id(v1_body));
        assert!(!is_valid_keyset_id(v2_body));
        assert!(extract_keyset_id_from_proof(&proof_with_id(v1_body)).is_none());
        assert!(extract_keyset_id_from_proof(&proof_with_id(v2_body)).is_none());
    }

    #[test]
    fn rejects_non_hex_and_wrong_length_keyset_ids() {
        assert!(!is_valid_keyset_id("009a1f293253e41z"));
        assert!(!is_valid_keyset_id("009a1f293253e41_"));
        assert!(!is_valid_keyset_id("009a1f293253e4é"));
        assert!(!is_valid_keyset_id("009a1f293253e4"));
        assert!(!is_valid_keyset_id("009a1f293253e41ee"));
        assert!(!is_valid_keyset_id(
            "01adc013fa9d85171586660abab27579888611659d357bc86bc09cb26eee8bc03"
        ));
        assert!(!is_valid_keyset_id(
            "01adc013fa9d85171586660abab27579888611659d357bc86bc09cb26eee8bc0355"
        ));
        assert!(!is_valid_keyset_id(""));
        assert!(extract_keyset_id_from_proof(&proof_with_id("")).is_none());
        assert!(extract_keyset_id_from_proof(&proof_with_id("009a1f293253e41z")).is_none());
    }
}
