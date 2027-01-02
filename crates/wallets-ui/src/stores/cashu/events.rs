//! NIP-60 Event Handling
//!
//! Functions for creating, publishing, and fetching Nostr events for the Cashu wallet.
//! Handles token events (kind 7375), history events (kind 7376), quote events (kind 7374),
//! and deletion events (kind 5).
use nostrblue_protocol::CompactSortExt;
use super::proofs::rebuild_proof_event_map;
use super::signals::{SYNC_STATE, WALLET_TOKENS};
use super::types::{
    ExtendedCashuProof, ExtendedTokenEvent, ProofData, ProofState, SyncState, TokenData,
    TokenEventData, WalletTokensStoreStoreExt,
};
use super::utils::normalize_mint_url;
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use nostr::nips::nip60::{SpendingHistory, TransactionDirection};
use nostr::prelude::{EventId, Filter, Kind, PublicKey, Timestamp};
use nostrblue_protocol::cashu_types::{is_auth_unit, normalize_cashu_unit};
/// Sign `builder` with the reader's signer and queue it for the publish
/// queue, tagged with the pending token it belongs to and its mint — what
/// the queue's retry reads back. A builder that cannot be signed is not
/// queued, and the error says why.
pub async fn enqueue_cashu_event(
    builder: nostr::event::EventBuilder,
    pending_token_id: Option<String>,
    mint_url: Option<String>,
) -> Result<(), String> {
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    enqueue_signed_cashu_event(event, pending_token_id, mint_url).await;
    Ok(())
}

/// Queue an event that is signed already, the way [`enqueue_cashu_event`]
/// does; its id comes back.
pub async fn enqueue_signed_cashu_event(
    event: nostr::event::Event,
    pending_token_id: Option<String>,
    mint_url: Option<String>,
) -> String {
    let event_id = event.id.to_hex();
    let mut metadata = std::collections::HashMap::new();
    if let Some(pending_token_id) = pending_token_id {
        metadata.insert("pending_token_id".to_string(), pending_token_id);
    }
    if let Some(mint_url) = mint_url {
        metadata.insert("mint_url".to_string(), mint_url);
    }
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Cashu,
        None,
        metadata,
    )
    .await;
    log::debug!("Queued cashu event: {}", event_id);
    event_id
}

/// The wallet's signer and the public key it signs for. The errors are the
/// ones every token-event caller reports: no signer attached, no account,
/// a key the signer will not give.
pub async fn wallet_signer() -> Result<(std::sync::Arc<dyn crate::stores::signer::BlueSigner>, PublicKey), String> {
    let signer = crate::stores::signer::get_signer().ok_or("No signer available")?;
    auth_store::get_pubkey().ok_or("Not authenticated")?;
    let signer = signer.as_nostr_signer();
    // The key comes from the ACTIVE signer, not the cached account pubkey:
    // a stale cache that diverges from the signer would NIP-44-encrypt the
    // token event to a key the event's author cannot decrypt with (the
    // readers decrypt as the event's author). Same rule as
    // `mint_mgmt::publish_wallet_snapshot`.
    let pubkey = signer
        .get_public_key()
        .await
        .map_err(|e| format!("Failed to get pubkey: {}", e))?;
    Ok((signer, pubkey))
}

/// A token event (kind 7375) — the wallet's own record of a mint's unspent
/// proofs — as it is signed: the [`ExtendedTokenEvent`] as JSON, NIP-44
/// encrypted to the wallet's own key.
pub async fn token_event_builder(
    mint_url: &str,
    unit: &str,
    proofs: &[ProofData],
    deleted: Vec<String>,
) -> Result<nostr::event::EventBuilder, String> {
    let (signer, pubkey) = wallet_signer().await?;
    let token_event = ExtendedTokenEvent {
        mint: mint_url.to_string(),
        unit: unit.to_string(),
        proofs: proofs.iter().cloned().map(ExtendedCashuProof::from).collect(),
        del: deleted,
    };
    let json_content = serde_json::to_string(&token_event)
        .map_err(|e| format!("Failed to serialize token event: {}", e))?;
    let encrypted = signer
        .nip44_encrypt(&pubkey, &json_content)
        .await
        .map_err(|e| format!("Failed to encrypt token event: {}", e))?;
    Ok(nostr::event::EventBuilder::new(
        Kind::CashuWalletUnspentProof,
        encrypted,
    ))
}

/// [`token_event_builder`], signed with the attached signer — for a caller
/// that delivers the signed event itself.
pub async fn sign_token_event(
    mint_url: &str,
    unit: &str,
    proofs: &[ProofData],
    deleted: Vec<String>,
) -> Result<nostr::event::Event, String> {
    crate::stores::publish_queue::signing::sign_event_builder(
        token_event_builder(mint_url, unit, proofs, deleted).await?,
    )
    .await
}

/// Publish a token event: [`sign_token_event`], queued — tagged with the
/// pending token it `replaces`, or with its own id when there is none, and
/// with its mint. The id that comes back is the one the queue publishes
/// under; a token record holds it.
pub async fn publish_token_event(
    mint_url: &str,
    unit: &str,
    proofs: &[ProofData],
    deleted: Vec<String>,
    replaces: Option<String>,
) -> Result<String, String> {
    let event = sign_token_event(mint_url, unit, proofs, deleted).await?;
    let pending = replaces.or_else(|| Some(event.id.to_hex()));
    Ok(enqueue_signed_cashu_event(event, pending, Some(mint_url.to_string())).await)
}

/// Build a NIP-09 / NIP-60 `kind:5` deletion event targeting `kind:7375` token
/// events, including the mandatory `["k", "7375"]` tag alongside each `["e", id]`.
pub(crate) fn build_token_deletion_event_builder(
    ids: &[EventId],
    reason: &str,
) -> nostr::event::EventBuilder {
    let mut tags: Vec<nostr::event::Tag> = ids.iter().map(|id| nostr::event::Tag::event(*id)).collect();
    tags.push(nostr::event::Tag::custom("k", ["7375"]));
    nostr::event::EventBuilder::new(Kind::EventDeletion, reason).tags(tags)
}

/// Queue a NIP-09 / NIP-60 deletion request for `kind:7375` token events `ids`,
/// including the mandatory `["k", "7375"]` tag and `reason` as its content.
/// Nothing is queued for an empty list.
pub async fn publish_deletion_request(ids: &[EventId], reason: &str) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let builder = build_token_deletion_event_builder(ids, reason);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    enqueue_signed_cashu_event(event, None, None).await;
    Ok(())
}

/// Queue the deletion of the token events `event_ids`: a NIP-09 request
/// with each id as an `e` tag under a `k` tag naming kind 7375, and
/// `reason` as its content. Ids that are not event ids are skipped; with
/// none left, nothing is queued.
pub async fn publish_token_deletion(event_ids: &[String], reason: &str) -> Result<(), String> {
    let valid: Vec<EventId> = event_ids
        .iter()
        .filter_map(|id| EventId::from_hex(id).ok())
        .collect();
    if valid.is_empty() {
        return Ok(());
    }
    let builder = build_token_deletion_event_builder(&valid, reason);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    enqueue_signed_cashu_event(event, None, None).await;
    log::info!("Queued deletion events for {} token events", valid.len());
    Ok(())
}

pub async fn sign_event_builder_with_signer(
    builder: nostr::event::EventBuilder,
    signer: crate::stores::signer::SignerType,
) -> Result<nostr::event::Event, String> {
    crate::stores::publish_queue::signing::sign_event_builder_with_signer(builder, signer).await
}
pub(crate) fn build_quote_event_tags(
    mint_url: &str,
    unit: &str,
    expiration_ts: Timestamp,
) -> Vec<nostr::event::Tag> {
    let norm_unit = normalize_cashu_unit(unit);
    vec![
        nostr::event::Tag::custom("mint", [mint_url]),
        nostr::event::Tag::custom("unit", [norm_unit.as_str()]),
        nostr::event::Tag::expiration(expiration_ts),
    ]
}

pub async fn publish_quote_event(
    quote_id: &str,
    mint_url: &str,
    expiration_days: u64,
) -> Result<String, String> {
    publish_quote_event_with_unit(quote_id, mint_url, "sat", expiration_days).await
}

pub async fn publish_quote_event_with_unit(
    quote_id: &str,
    mint_url: &str,
    unit: &str,
    expiration_days: u64,
) -> Result<String, String> {
    let (signer, pubkey) = wallet_signer().await?;
    let encrypted = signer
        .nip44_encrypt(&pubkey, quote_id)
        .await
        .map_err(|e| format!("Failed to encrypt quote ID: {}", e))?;
    let expiration_ts = Timestamp::from(
        crate::platform::timestamp::now_secs()
            .saturating_add(expiration_days.saturating_mul(24 * 60 * 60)),
    );
    let builder = nostr::event::EventBuilder::new(Kind::CashuWalletQuote, encrypted)
        .tags(build_quote_event_tags(mint_url, unit, expiration_ts));
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Cashu,
        None,
        std::collections::HashMap::new(),
    )
    .await;
    log::info!(
        "Queued quote event for quote {} ({}): {}",
        quote_id,
        normalize_cashu_unit(unit),
        event_id
    );
    Ok(event_id)
}
fn is_verified_deletion_event(event: &nostr::event::Event, expected_pubkey: &PublicKey) -> bool {
    event.kind == Kind::EventDeletion
        && event.pubkey == *expected_pubkey
        && event.verify().is_ok()
}

fn is_verified_token_event(event: &nostr::event::Event, expected_pubkey: &PublicKey) -> bool {
    event.kind == Kind::CashuWalletUnspentProof
        && event.pubkey == *expected_pubkey
        && event.verify().is_ok()
}

/// Fetch token events (kind 7375) with incremental sync support
///
/// Uses the `since` filter when sync state exists to avoid fetching all events.
/// On first run or after reset, fetches all events to build initial state.
pub async fn fetch_tokens() -> Result<(), String> {
    use std::collections::HashSet;
    let session_gen = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let client = nostr_client::NOSTR_CLIENT
        .peek()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let engine_ready = crate::stores::cashu_cdk_bridge::is_wallet_engine_ready();
    let sync_state = if engine_ready {
        match super::engine_client::load_extra_json::<SyncState>("sync_state").await {
            Ok(Some(state)) => {
                if !auth_store::session_current(session_gen) {
                    return Ok(());
                }
                *SYNC_STATE.write() = Some(state.clone());
                Some(state)
            }
            Ok(None) => SYNC_STATE.peek().clone(),
            Err(e) => {
                log::warn!("Failed to load sync state from localstore: {}", e);
                SYNC_STATE.peek().clone()
            }
        }
    } else {
        SYNC_STATE.peek().clone()
    };
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let last_sync_ts = sync_state.as_ref().map(|s| s.last_token_sync).unwrap_or(0);
    // Cold-start safety: if in-memory WALLET_TOKENS is empty (or has no real
    // NIP-60 event IDs yet), force a full kind-7375 sync so prior token event
    // IDs are never lost across reloads.
    let has_synced_nip60_tokens = WALLET_TOKENS
        .resolve()
        .data()
        .peek()
        .iter()
        .any(|t| !t.event_id.is_empty());
    let is_incremental = last_sync_ts > 0 && has_synced_nip60_tokens;
    if is_incremental {
        log::info!("Fetching token events (incremental since {})", last_sync_ts);
    } else {
        log::info!("Fetching token events (full sync)");
    }
    nostr_client::ensure_relays_ready(&client).await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let deletion_filter = if is_incremental {
        Filter::new()
            .author(pubkey)
            .kind(Kind::EventDeletion)
            .since(Timestamp::from(last_sync_ts))
    } else {
        Filter::new().author(pubkey).kind(Kind::EventDeletion)
    };
    let mut deleted_event_ids = HashSet::new();
    if let Ok(deletion_events) = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![deletion_filter]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    {
        if !auth_store::session_current(session_gen) {
            return Ok(());
        }
        for del_event in deletion_events {
            if !is_verified_deletion_event(&del_event, &pubkey) {
                log::warn!(
                    "Ignoring unverified or mismatched kind-5 deletion event {}",
                    del_event.id
                );
                continue;
            }
            for tag in del_event.tags.iter() {
                if let Ok(nostr::nips::nip10::Nip10Tag::Event { id, .. }) =
                    nostr::nips::nip10::Nip10Tag::try_from(tag)
                {
                    deleted_event_ids.insert(id.to_hex());
                }
            }
        }
        if !deleted_event_ids.is_empty() {
            log::info!(
                "Found {} deleted token events via kind-5",
                deleted_event_ids.len()
            );
        }
    }
    let filter = if is_incremental {
        Filter::new()
            .author(pubkey)
            .kind(Kind::CashuWalletUnspentProof)
            .since(Timestamp::from(last_sync_ts))
    } else {
        Filter::new()
            .author(pubkey)
            .kind(Kind::CashuWalletUnspentProof)
    };
    match crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    {
        Ok(events) => {
            if !auth_store::session_current(session_gen) {
                return Ok(());
            }
            let signer = crate::stores::signer::get_signer()
                .ok_or("No signer available")?
                .as_nostr_signer();
            let events: Vec<_> = events
                .into_iter()
                .filter(|event| {
                    let valid = is_verified_token_event(event, &pubkey);
                    if !valid {
                        log::warn!(
                            "Ignoring unverified or mismatched kind-7375 token event {}",
                            event.id
                        );
                    }
                    valid
                })
                .collect();
            let mut decrypted_map: std::collections::HashMap<nostr::event::EventId, String> =
                std::collections::HashMap::new();
            let mut deleted_via_del_field = HashSet::new();
            for event in &events {
                if !auth_store::session_current(session_gen) {
                    return Ok(());
                }
                if deleted_event_ids.contains(&event.id.to_hex()) {
                    continue;
                }
                match super::internal::nip44_decrypt_cached(
                    signer.clone(),
                    event.id,
                    event.pubkey,
                    event.content.clone(),
                )
                .await
                {
                    Ok(decrypted) => {
                        if !auth_store::session_current(session_gen) {
                            return Ok(());
                        }
                        if let Ok(token_event) = serde_json::from_str::<TokenEventData>(&decrypted) {
                            for del_event_id in &token_event.del {
                                deleted_via_del_field.insert(del_event_id.clone());
                            }
                        }
                        decrypted_map.insert(event.id, decrypted);
                    }
                    Err(e) => {
                        log::error!("Failed to decrypt token event {}: {}", event.id, e);
                    }
                }
            }
            if !deleted_via_del_field.is_empty() {
                log::info!(
                    "Found {} deleted token events via del field",
                    deleted_via_del_field.len()
                );
            }
            let all_deleted_events: HashSet<String> = deleted_event_ids
                .union(&deleted_via_del_field)
                .cloned()
                .collect();
            let mut events_sorted: Vec<_> = events.iter().collect();
            // Process newest events first so proof-secret deduplication keeps
            // the latest NIP-60 token event owning any duplicate proof secret.
            events_sorted.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
            let mut seen_proof_secrets: HashSet<String> = HashSet::new();
            let mut tokens = Vec::new();
            for event in events_sorted {
                let event_id_hex = event.id.to_hex();
                if all_deleted_events.contains(&event_id_hex) {
                    log::debug!("Skipping deleted token event: {}", event_id_hex);
                    continue;
                }
                let decrypted = match decrypted_map.get(&event.id) {
                    Some(d) => d,
                    None => continue,
                };
                match serde_json::from_str::<TokenEventData>(decrypted) {
                    Ok(token_event) => {
                        let norm_unit = normalize_cashu_unit(&token_event.unit);
                        if is_auth_unit(&norm_unit) {
                            log::debug!(
                                "Skipping NUT-22 auth token event {} from spendable wallet",
                                event_id_hex
                            );
                            continue;
                        }
                        let proofs: Vec<ProofData> = token_event
                            .proofs
                            .iter()
                            .filter(|p| seen_proof_secrets.insert(p.secret.clone()))
                            .map(|p| ProofData {
                                id: if p.id.is_empty() {
                                    format!("{}_{}", p.secret, p.amount)
                                } else {
                                    p.id.clone()
                                },
                                amount: p.amount,
                                secret: p.secret.clone(),
                                c: p.c.clone(),
                                witness: p.witness.clone(),
                                dleq: p.dleq.clone(),
                                p2pk_e: p.p2pk_e.clone(),
                                state: ProofState::Unspent,
                                transaction_id: None,
                                state_set_at: None,
                            })
                            .collect();
                        if !proofs.is_empty() {
                            proofs
                                .iter()
                                .map(|p| p.amount)
                                .try_fold(0u64, |acc, amount| acc.checked_add(amount))
                                .ok_or_else(|| {
                                    format!(
                                        "Proof amount overflow in token event {}",
                                        event_id_hex,
                                    )
                                })?;
                            tokens.push(TokenData {
                                event_id: event_id_hex,
                                mint: normalize_mint_url(&token_event.mint),
                                unit: norm_unit,
                                proofs,
                                created_at: event.created_at.as_secs(),
                            });
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to parse token event {}: {}", event.id, e);
                    }
                }
            }
            // Snapshot local non-unspent proof states (Reserved/Pending/PendingSpent)
            // AND already-Spent secrets from the engine localstore so relay sync never
            // resets active saga proofs back to `ProofState::Unspent` and lagging
            // relays cannot resurrect proofs already confirmed `State::Spent` locally.
            let mut local_proof_states: std::collections::HashMap<String, ProofState> =
                std::collections::HashMap::new();
            let mut local_spent_secrets: HashSet<String> = HashSet::new();
            if engine_ready {
                use nostrblue_protocol::cashu_types::{
                    CashuProofState, CashuWorkerRequest, CashuWorkerResponse,
                };
                if let Ok(CashuWorkerResponse::LocalProofStates {
                    non_unspent,
                    spent_secrets,
                }) = super::engine_client::call_cashu_engine_str(
                    CashuWorkerRequest::GetLocalProofStates,
                )
                .await
                {
                    for (sec, st) in non_unspent {
                        let mapped = match st {
                            CashuProofState::Reserved => Some(ProofState::Reserved),
                            CashuProofState::Pending => Some(ProofState::Pending),
                            CashuProofState::PendingSpent => Some(ProofState::PendingSpent),
                            CashuProofState::Unspent | CashuProofState::Spent => None,
                        };
                        if let Some(ps) = mapped {
                            local_proof_states.insert(sec, ps);
                        }
                    }
                    for sec in spent_secrets {
                        local_spent_secrets.insert(sec);
                    }
                }
            }
            if !auth_store::session_current(session_gen) {
                return Ok(());
            }
            let existing_tokens = WALLET_TOKENS.resolve().data().peek().clone();
            // Mints currently holding an operation lock must not be overwritten by a
            // concurrent relay sync.
            let locked_mints: HashSet<String> = existing_tokens
                .iter()
                .map(|t| normalize_mint_url(&t.mint))
                .filter(|m| super::signals::is_mint_locked(m))
                .collect();
            for t in &mut tokens {
                if !local_spent_secrets.is_empty() {
                    t.proofs.retain(|p| !local_spent_secrets.contains(&p.secret));
                }
                for p in &mut t.proofs {
                    if let Some(&st) = local_proof_states.get(&p.secret) {
                        p.state = st;
                    }
                }
            }
            tokens.retain(|t| !t.proofs.is_empty());
            if is_incremental {
                let new_token_count = tokens.len();
                let existing_event_ids: HashSet<String> =
                    existing_tokens.iter().map(|t| t.event_id.clone()).collect();
                let mut merged_tokens: Vec<TokenData> = existing_tokens
                    .into_iter()
                    .filter(|t| {
                        let mint_norm = normalize_mint_url(&t.mint);
                        locked_mints.contains(&mint_norm)
                            || t.event_id.starts_with("pending_")
                            || !all_deleted_events.contains(&t.event_id)
                    })
                    .collect();
                let mut existing_secrets: HashSet<String> = merged_tokens
                    .iter()
                    .flat_map(|t| t.proofs.iter().map(|p| p.secret.clone()))
                    .collect();
                for mut token in tokens {
                    let mint_norm = normalize_mint_url(&token.mint);
                    if locked_mints.contains(&mint_norm) || super::signals::is_mint_locked(&mint_norm) {
                        continue;
                    }
                    if !existing_event_ids.contains(&token.event_id) {
                        token.proofs.retain(|p| existing_secrets.insert(p.secret.clone()));
                        if !token.proofs.is_empty() {
                            merged_tokens.push(token);
                        }
                    }
                }
                let sat_balance = merged_tokens
                    .iter()
                    .filter(|t| normalize_cashu_unit(&t.unit) == "sat")
                    .flat_map(|t| &t.proofs)
                    .map(|p| p.amount)
                    .try_fold(0u64, |acc, amount| acc.checked_add(amount))
                    .ok_or("Balance calculation overflow in merge")?;
                log::info!(
                    "Incremental sync: {} total tokens, {} sats (fetched {} new events)",
                    merged_tokens.len(),
                    sat_balance,
                    new_token_count
                );
                *WALLET_TOKENS.resolve().data().write() = merged_tokens;
            } else {
                // Full sync: preserve entries for locked mints and any local `pending_*`
                // entries whose proofs are not yet superseded by a confirmed relay event.
                let mut final_tokens: Vec<TokenData> = Vec::new();
                let mut final_secrets: HashSet<String> = HashSet::new();
                for existing in &existing_tokens {
                    let mint_norm = normalize_mint_url(&existing.mint);
                    if locked_mints.contains(&mint_norm) {
                        for p in &existing.proofs {
                            final_secrets.insert(p.secret.clone());
                        }
                        final_tokens.push(existing.clone());
                    }
                }
                for mut token in tokens {
                    let mint_norm = normalize_mint_url(&token.mint);
                    if locked_mints.contains(&mint_norm) || super::signals::is_mint_locked(&mint_norm) {
                        continue;
                    }
                    token.proofs.retain(|p| final_secrets.insert(p.secret.clone()));
                    if !token.proofs.is_empty() {
                        final_tokens.push(token);
                    }
                }
                for existing in &existing_tokens {
                    let mint_norm = normalize_mint_url(&existing.mint);
                    if locked_mints.contains(&mint_norm) || !existing.event_id.starts_with("pending_") {
                        continue;
                    }
                    let unconfirmed: Vec<ProofData> = existing
                        .proofs
                        .iter()
                        .filter(|p| final_secrets.insert(p.secret.clone()))
                        .cloned()
                        .collect();
                    if !unconfirmed.is_empty() {
                        final_tokens.push(TokenData {
                            event_id: existing.event_id.clone(),
                            mint: existing.mint.clone(),
                            unit: existing.unit.clone(),
                            proofs: unconfirmed,
                            created_at: existing.created_at,
                        });
                    }
                }
                let sat_balance = final_tokens
                    .iter()
                    .filter(|t| normalize_cashu_unit(&t.unit) == "sat")
                    .flat_map(|t| &t.proofs)
                    .map(|p| p.amount)
                    .try_fold(0u64, |acc, amount| acc.checked_add(amount))
                    .ok_or("Balance calculation overflow in full sync")?;
                log::info!(
                    "Full sync: {} token events with {} sats",
                    final_tokens.len(),
                    sat_balance
                );
                *WALLET_TOKENS.resolve().data().write() = final_tokens;
            }
            super::proofs::rebuild_proof_event_map();
            super::signals::update_wallet_balances();
            let new_sync_ts = crate::platform::timestamp::now_secs().saturating_sub(300);
            let known_ids: HashSet<String> = WALLET_TOKENS
                .resolve()
                .data()
                .peek()
                .iter()
                .map(|t| t.event_id.clone())
                .collect();
            let new_sync_state = SyncState {
                last_token_sync: new_sync_ts,
                last_history_sync: sync_state
                    .as_ref()
                    .map(|s| s.last_history_sync)
                    .unwrap_or(0),
                last_deletion_sync: sync_state
                    .as_ref()
                    .map(|s| s.last_deletion_sync)
                    .unwrap_or(0),
                known_token_event_ids: known_ids,
            };
            if !auth_store::session_current(session_gen) {
                return Ok(());
            }
            *SYNC_STATE.write() = Some(new_sync_state.clone());
            if crate::stores::cashu_cdk_bridge::is_wallet_engine_ready()
                && auth_store::session_current(session_gen)
                && let Err(e) =
                    super::engine_client::save_extra_json("sync_state", &new_sync_state).await
            {
                log::warn!("Failed to persist sync state to localstore: {}", e);
            }
            if !auth_store::session_current(session_gen) {
                return Ok(());
            }
            rebuild_proof_event_map();
            Ok(())
        }
        Err(e) => {
            log::error!("Failed to fetch token events: {}", e);
            Err(format!("Failed to fetch token events: {}", e))
        }
    }
}
/// Create a history event (kind 7376) with default `"sat"` unit.
pub async fn create_history_event(
    direction: &str,
    amount: u64,
    created_tokens: Vec<String>,
    destroyed_tokens: Vec<String>,
) -> Result<(), String> {
    create_history_event_full_with_unit(
        direction,
        amount,
        "sat",
        created_tokens,
        destroyed_tokens,
        vec![],
    )
    .await
}

/// Create a history event (kind 7376) with explicit currency unit.
pub async fn create_history_event_with_unit(
    direction: &str,
    amount: u64,
    unit: &str,
    created_tokens: Vec<String>,
    destroyed_tokens: Vec<String>,
) -> Result<(), String> {
    create_history_event_full_with_unit(
        direction,
        amount,
        unit,
        created_tokens,
        destroyed_tokens,
        vec![],
    )
    .await
}

/// Create a history event with full control over all fields (defaults to `"sat"` unit).
pub async fn create_history_event_full(
    direction: &str,
    amount: u64,
    created_tokens: Vec<String>,
    destroyed_tokens: Vec<String>,
    redeemed_tokens: Vec<String>,
) -> Result<(), String> {
    create_history_event_full_with_unit(
        direction,
        amount,
        "sat",
        created_tokens,
        destroyed_tokens,
        redeemed_tokens,
    )
    .await
}

fn build_history_event_tags(
    redeemed: &[EventId],
    redeemed_sender_pubkey: Option<PublicKey>,
) -> Vec<nostr::event::Tag> {
    let mut tags = Vec::with_capacity(redeemed.len() + usize::from(redeemed_sender_pubkey.is_some()));
    for event_id in redeemed {
        tags.push(nostr::event::Tag::custom(
            "e",
            [event_id.to_hex(), String::new(), "redeemed".to_string()],
        ));
    }
    if let Some(sender_pk) = redeemed_sender_pubkey {
        tags.push(nostr::event::Tag::public_key(sender_pk));
    }
    tags
}

/// Create a history event with full control over all fields and explicit currency unit.
pub async fn create_history_event_full_with_unit(
    direction: &str,
    amount: u64,
    unit: &str,
    created_tokens: Vec<String>,
    destroyed_tokens: Vec<String>,
    redeemed_tokens: Vec<String>,
) -> Result<(), String> {
    create_history_event_for_redemption(
        direction,
        amount,
        unit,
        created_tokens,
        destroyed_tokens,
        redeemed_tokens,
        None,
    )
    .await
}

/// Create a NIP-60/NIP-61 `kind:7376` history event, attaching an unencrypted
/// `["p", sender_pubkey]` tag for redeemed nutzaps per NIP-61 and publishing
/// both to the user's own relays and (best-effort) to the sender's NIP-65 read
/// relays so the sender learns the nutzap was claimed.
pub async fn create_history_event_for_redemption(
    direction: &str,
    amount: u64,
    unit: &str,
    created_tokens: Vec<String>,
    destroyed_tokens: Vec<String>,
    redeemed_tokens: Vec<String>,
    redeemed_sender_pubkey: Option<&str>,
) -> Result<(), String> {
    let signer_type = crate::stores::signer::get_signer().ok_or("No signer available")?;
    let signer = signer_type.as_nostr_signer();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let sender_pk = redeemed_sender_pubkey
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| match PublicKey::parse(s) {
            Ok(pk) => Some(pk),
            Err(e) => {
                log::warn!("Ignoring invalid redeemed nutzap sender pubkey '{}': {}", s, e);
                None
            }
        });
    let direction_enum = match direction {
        "in" => TransactionDirection::In,
        "out" => TransactionDirection::Out,
        _ => return Err("Invalid direction".to_string()),
    };
    let mut spending_history = SpendingHistory::new(direction_enum, amount);
    for token_id in created_tokens {
        if let Ok(event_id) = EventId::from_hex(&token_id) {
            spending_history = spending_history.add_created(event_id);
        } else {
            log::warn!("Skipping invalid created token ID: {}", token_id);
        }
    }
    for token_id in destroyed_tokens {
        if let Ok(event_id) = EventId::from_hex(&token_id) {
            spending_history = spending_history.add_destroyed(event_id);
        } else {
            log::warn!("Skipping invalid destroyed token ID: {}", token_id);
        }
    }
    for token_id in redeemed_tokens {
        if let Ok(event_id) = EventId::from_hex(&token_id) {
            spending_history = spending_history.add_redeemed(event_id);
        } else {
            log::warn!("Skipping invalid redeemed token ID: {}", token_id);
        }
    }
    let normalized_unit = normalize_cashu_unit(unit);
    let mut content_data: Vec<Vec<String>> = vec![
        vec![
            "direction".to_string(),
            spending_history.direction.to_string(),
        ],
        vec!["amount".to_string(), spending_history.amount.to_string()],
        vec!["unit".to_string(), normalized_unit],
    ];
    for event_id in &spending_history.created {
        content_data.push(vec![
            "e".to_string(),
            event_id.to_hex(),
            String::new(),
            "created".to_string(),
        ]);
    }
    for event_id in &spending_history.destroyed {
        content_data.push(vec![
            "e".to_string(),
            event_id.to_hex(),
            String::new(),
            "destroyed".to_string(),
        ]);
    }
    let json_content = serde_json::to_string(&content_data)
        .map_err(|e| format!("Failed to serialize history event: {}", e))?;
    let encrypted = signer
        .nip44_encrypt(&pubkey, &json_content)
        .await
        .map_err(|e| format!("Failed to encrypt history event: {}", e))?;
    // SDK 0.45 NIP-60 Prepared* type: emits the kind-7376 builder with the
    // standardized `e`/redeemed tags for each redeemed event id, plus the
    // NIP-61 unencrypted `p` tag identifying the redeemed nutzap's sender.
    let tags = build_history_event_tags(&spending_history.redeemed, sender_pk);
    let builder =
        nostr::event::EventBuilder::new(Kind::CashuWalletSpendingHistory, encrypted).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder_with_signer(
        builder,
        signer_type,
    )
    .await?;
    crate::stores::publish_queue::enqueue(
        event.clone(),
        crate::stores::publish_queue::types::QueueEventType::Cashu,
        None,
        std::collections::HashMap::new(),
    )
    .await;
    // NIP-61: Events that redeem a nutzap SHOULD also be published to the
    // sender's NIP-65 "read" relays.
    if let Some(sender) = sender_pk
        && let Some(client) = crate::stores::nostr_client::get_client()
        && let Ok(meta) = crate::stores::relay::nip65::fetch_relay_list(sender, client).await
    {
        let sender_read_relays: Vec<String> = meta
            .relays
            .into_iter()
            .filter(|r| r.read)
            .map(|r| r.url)
            .collect();
        if !sender_read_relays.is_empty()
            && let Err(e) = crate::stores::publish_queue::enqueue_targeted(
                event,
                crate::stores::publish_queue::types::QueueEventType::Cashu,
                sender_read_relays,
                std::collections::HashMap::new(),
            )
            .await
        {
            log::debug!(
                "Best-effort NIP-61 sender relay delivery for kind:7376 failed: {}",
                e
            );
        }
    }
    Ok(())
}
/// Update a token's event_id after successful background publish
///
/// Called when a pending TokenEvent is successfully published to Nostr.
/// Updates the token in WALLET_TOKENS from the pending_id to the real Nostr event_id.
pub(crate) fn update_token_event_id(pending_id: &str, real_event_id: &str) {
    let pending_id_owned = pending_id.to_string();
    let real_event_id_owned = real_event_id.to_string();
    if let Err(e) = super::signals::atomic_token_update(|tokens| {
        if let Some(token) = tokens.iter_mut().find(|t| t.event_id == pending_id_owned) {
            log::info!(
                "Updating token event_id: {} -> {}",
                pending_id_owned,
                real_event_id_owned
            );
            token.event_id = real_event_id_owned.clone();
            Ok(())
        } else {
            Err(format!(
                "Token with pending_id {} not found",
                pending_id_owned
            ))
        }
    }) {
        log::warn!("Failed to update token event_id: {}", e);
        return;
    }
    rebuild_proof_event_map();
}
/// Whether `event_id` is a published NIP-60 Nostr event ID (valid 64-char hex),
/// as opposed to an empty string (`""`) or local placeholder (`pending_*`, `local-*`).
pub(crate) fn is_published_nip60_event_id(id: &str) -> bool {
    EventId::from_hex(id).is_ok()
}

/// Remove `new_token`'s proof secrets from any existing unpublished token
/// entries (`!is_published_nip60_event_id`) for `normalized_mint`, drop emptied
/// placeholder entries, and append `new_token` without double-counting balances.
fn dedup_and_insert_published_orphan_token(
    tokens: &mut Vec<TokenData>,
    normalized_mint: &str,
    new_token: TokenData,
) {
    let new_secrets: std::collections::HashSet<&str> = new_token
        .proofs
        .iter()
        .map(|p| p.secret.as_str())
        .collect();
    for existing in tokens.iter_mut() {
        if super::utils::mint_matches(&existing.mint, normalized_mint)
            && !is_published_nip60_event_id(&existing.event_id)
        {
            existing
                .proofs
                .retain(|p| !new_secrets.contains(p.secret.as_str()));
        }
    }
    tokens.retain(|t| !t.proofs.is_empty());
    tokens.push(new_token);
}

/// Publish a token event for orphaned proofs discovered in CDK
///
/// Signs the NIP-60 kind-`7375` event up front so its real 64-hex Nostr
/// `event.id` is stored immediately, strips matching secrets from any existing
/// unpublished (`""` / `pending_*`) placeholder entries for that mint to prevent
/// double-counted balances, and queues delivery via the persistent publish queue.
pub async fn publish_orphaned_proofs_event(
    mint_url: &str,
    proofs: &[ProofData],
    unit: &str,
) -> Result<String, String> {
    if proofs.is_empty() {
        return Err("No proofs to publish".to_string());
    }
    let norm_unit = normalize_cashu_unit(unit);
    let event = sign_token_event(mint_url, &norm_unit, proofs, vec![]).await?;
    let event_id = event.id.to_hex();
    let normalized_mint = normalize_mint_url(mint_url);
    let token_data = TokenData {
        event_id: event_id.clone(),
        mint: normalized_mint.clone(),
        unit: norm_unit,
        proofs: proofs.to_vec(),
        created_at: crate::platform::timestamp::now_secs(),
    };
    if let Err(e) = super::signals::atomic_token_update(|tokens| {
        dedup_and_insert_published_orphan_token(tokens, &normalized_mint, token_data);
        Ok(())
    }) {
        log::warn!("Failed to pre-persist orphaned proofs token: {}", e);
    } else {
        super::proofs::register_proofs_in_event_map(&event_id, proofs);
        super::signals::update_wallet_balances();
    }
    enqueue_signed_cashu_event(event, Some(event_id.clone()), Some(mint_url.to_string())).await;
    log::info!("Queued orphaned proofs token event: {}", event_id);
    Ok(event_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_proof(secret: &str, amount: u64) -> ProofData {
        ProofData {
            id: "00ad268c4d1f5826".to_string(),
            amount,
            secret: secret.to_string(),
            c: "02".to_string(),
            witness: None,
            dleq: None,
            state: super::super::types::ProofState::Unspent,
            transaction_id: None,
            state_set_at: None,
            p2pk_e: None,
        }
    }

    #[test]
    fn published_nip60_event_id_distinguishes_real_hex_from_placeholders() {
        let real_id = "aa".repeat(32);
        assert!(is_published_nip60_event_id(&real_id));
        assert!(!is_published_nip60_event_id(""));
        assert!(!is_published_nip60_event_id("pending_1234"));
        assert!(!is_published_nip60_event_id("local-1700000000"));
        assert!(!is_published_nip60_event_id("not-hex"));
    }

    #[test]
    fn dedup_orphan_token_strips_unpublished_placeholders_without_double_counting() {
        let mint = "https://mint.example";
        let real_id = "bb".repeat(32);
        let mut tokens = vec![
            TokenData {
                event_id: String::new(),
                mint: mint.to_string(),
                unit: "sat".to_string(),
                proofs: vec![sample_proof("s1", 10), sample_proof("s2", 20)],
                created_at: 1,
            },
            TokenData {
                event_id: "pending_old".to_string(),
                mint: mint.to_string(),
                unit: "sat".to_string(),
                proofs: vec![sample_proof("s1", 10)],
                created_at: 2,
            },
        ];
        dedup_and_insert_published_orphan_token(
            &mut tokens,
            mint,
            TokenData {
                event_id: real_id.clone(),
                mint: mint.to_string(),
                unit: "sat".to_string(),
                proofs: vec![sample_proof("s1", 10)],
                created_at: 3,
            },
        );
        // `pending_old` was emptied and dropped; `""` keeps only `s2`; real_id holds `s1`.
        assert_eq!(tokens.len(), 2);
        let total: u64 = tokens
            .iter()
            .flat_map(|t| t.proofs.iter())
            .map(|p| p.amount)
            .sum();
        assert_eq!(total, 30, "balance must not double-count s1");
        assert!(tokens.iter().any(|t| t.event_id == real_id && t.proofs.len() == 1));
    }

    #[test]
    fn token_deletion_builder_includes_mandatory_nip60_k_7375_tag() {
        use nostr::event::FinalizeEvent;
        use nostr::key::Keys;

        let keys = Keys::generate();
        let id1 = EventId::from_hex(&"11".repeat(32)).unwrap();
        let id2 = EventId::from_hex(&"22".repeat(32)).unwrap();
        let event = build_token_deletion_event_builder(&[id1, id2], "Consolidated token")
            .finalize(&keys)
            .unwrap();

        assert_eq!(event.kind, Kind::EventDeletion);
        assert_eq!(event.content, "Consolidated token");
        let tag_vecs: Vec<Vec<String>> = event
            .tags
            .iter()
            .map(|t| t.as_slice().to_vec())
            .collect();
        let id1_hex = id1.to_hex();
        let id2_hex = id2.to_hex();
        assert!(
            tag_vecs
                .iter()
                .any(|t| t.len() == 2 && t[0] == "k" && t[1] == "7375"),
            "NIP-60 kind:5 deletion MUST carry [\"k\", \"7375\"], got {tag_vecs:?}"
        );
        assert!(tag_vecs
            .iter()
            .any(|t| t.len() >= 2 && t[0] == "e" && t[1] == id1_hex));
        assert!(tag_vecs
            .iter()
            .any(|t| t.len() >= 2 && t[0] == "e" && t[1] == id2_hex));
    }

    #[test]
    fn history_redemption_tags_include_nip61_redeemed_e_and_sender_p_tag() {
        use nostr::key::Keys;

        let sender = Keys::generate();
        let nutzap_id = EventId::from_hex(&"33".repeat(32)).unwrap();
        let tags = build_history_event_tags(&[nutzap_id], Some(sender.public_key()));
        let tag_vecs: Vec<Vec<String>> = tags.iter().map(|t| t.as_slice().to_vec()).collect();
        assert!(tag_vecs.iter().any(|t| {
            t.len() == 4
                && t[0] == "e"
                && t[1] == nutzap_id.to_hex()
                && t[2].is_empty()
                && t[3] == "redeemed"
        }));
        assert!(tag_vecs
            .iter()
            .any(|t| t.len() >= 2 && t[0] == "p" && t[1] == sender.public_key().to_hex()));

        // Without a sender pubkey (regular history event), no `p` tag is emitted.
        let plain_tags = build_history_event_tags(&[], None);
        assert!(plain_tags.is_empty());
    }

    #[test]
    fn fetch_token_event_filters_enforce_kind_author_and_signature() {
        use nostr::event::{EventBuilder, FinalizeEvent};
        use nostr::key::Keys;

        let owner = Keys::generate();
        let other = Keys::generate();
        let owner_pk = owner.public_key();
        let target_id = EventId::from_hex(&"44".repeat(32)).unwrap();

        let valid_del = build_token_deletion_event_builder(&[target_id], "cleanup")
            .finalize(&owner)
            .unwrap();
        assert!(is_verified_deletion_event(&valid_del, &owner_pk));
        assert!(!is_verified_deletion_event(&valid_del, &other.public_key()));
        assert!(!is_verified_token_event(&valid_del, &owner_pk));

        let mut tampered_del = valid_del;
        tampered_del.content = "tampered".to_string();
        assert!(!is_verified_deletion_event(&tampered_del, &owner_pk));

        let valid_token = EventBuilder::new(Kind::CashuWalletUnspentProof, "ciphertext")
            .finalize(&owner)
            .unwrap();
        assert!(is_verified_token_event(&valid_token, &owner_pk));
        assert!(!is_verified_token_event(&valid_token, &other.public_key()));
        assert!(!is_verified_deletion_event(&valid_token, &owner_pk));

        let mut tampered_token = valid_token;
        tampered_token.content = "tampered".to_string();
        assert!(!is_verified_token_event(&tampered_token, &owner_pk));
    }

    #[test]
    fn quote_event_tags_include_normalized_unit() {
        let tags = build_quote_event_tags("https://mint.example", " USD ", Timestamp::from(1_800_000_000));
        let tag_vecs: Vec<Vec<String>> = tags.iter().map(|t| t.as_slice().to_vec()).collect();
        assert!(tag_vecs
            .iter()
            .any(|t| t.len() == 2 && t[0] == "mint" && t[1] == "https://mint.example"));
        assert!(tag_vecs
            .iter()
            .any(|t| t.len() == 2 && t[0] == "unit" && t[1] == "usd"));
        assert!(tag_vecs
            .iter()
            .any(|t| t.len() == 2 && t[0] == "expiration" && t[1] == "1800000000"));

        let default_tags = build_quote_event_tags("https://mint.example", "", Timestamp::from(1_800_000_000));
        let default_vecs: Vec<Vec<String>> = default_tags.iter().map(|t| t.as_slice().to_vec()).collect();
        assert!(default_vecs
            .iter()
            .any(|t| t.len() == 2 && t[0] == "unit" && t[1] == "sat"));
    }
}
