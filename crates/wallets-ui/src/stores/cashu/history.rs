//! Transaction history
//!
//! Functions for fetching and creating transaction history events (NIP-60 kind 7376).
//! Supports incremental sync to avoid re-fetching all events.
use nostrblue_protocol::CompactSortExt;
use super::signals::{SYNC_STATE, WALLET_HISTORY};
use super::types::{HistoryItem, SyncState, WalletHistoryStoreStoreExt};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use nostr::nips::nip60::TransactionDirection;
use nostr_sdk::prelude::{Filter, Kind, PublicKey, Timestamp};
use nostrblue_protocol::cashu_types::normalize_cashu_unit;

use std::collections::HashSet;
/// Fetch transaction history from relays (NIP-60 kind 7376) with incremental sync
///
/// Uses the sync state to fetch only new events since the last sync.
/// On first run or after reset, fetches all events.
pub async fn fetch_history() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let client = nostr_client::NOSTR_CLIENT
        .peek()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let sync_state = if *crate::stores::cashu_cdk_bridge::WALLET_ENGINE_READY.peek() {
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
    let last_sync_ts = sync_state
        .as_ref()
        .map(|s| s.last_history_sync)
        .unwrap_or(0);
    let history_is_empty = WALLET_HISTORY.resolve().data().peek().is_empty();
    let is_incremental = last_sync_ts > 0 && !history_is_empty;
    if is_incremental {
        log::info!(
            "Fetching transaction history (incremental since {})",
            last_sync_ts
        );
    } else {
        log::info!("Fetching transaction history (full sync)");
    }
    nostr_client::ensure_relays_ready(&client).await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let filter = if is_incremental {
        Filter::new()
            .author(pubkey)
            .kind(Kind::CashuWalletSpendingHistory)
            .since(Timestamp::from(last_sync_ts))
    } else {
        Filter::new()
            .author(pubkey)
            .kind(Kind::CashuWalletSpendingHistory)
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
            let mut history = Vec::new();
            for event in events {
                if !auth_store::session_current(session_gen) {
                    return Ok(());
                }
                let decrypted = match super::internal::nip44_decrypt_cached(
                    signer.clone(),
                    event.id,
                    event.pubkey,
                    event.content.clone(),
                )
                .await
                {
                    Ok(d) => {
                        if !auth_store::session_current(session_gen) {
                            return Ok(());
                        }
                        d
                    }
                    Err(e) => {
                        log::error!(
                            "Failed to decrypt history event {}: {}",
                            event.id.to_hex(),
                            e
                        );
                        continue;
                    }
                };
                match serde_json::from_str::<Vec<Vec<String>>>(&decrypted) {
                    Ok(pairs) => {
                        let mut direction = TransactionDirection::In;
                        let mut amount: Option<u64> = None;
                        let mut unit = "sat".to_string();
                        let mut created_tokens = Vec::new();
                        let mut destroyed_tokens = Vec::new();
                        for pair in pairs {
                            let key = match pair.first() {
                                Some(k) => k.as_str(),
                                None => continue,
                            };
                            match key {
                                "direction" => {
                                    if let Some(val) = pair.get(1) {
                                        direction = if val == "in" {
                                            TransactionDirection::In
                                        } else {
                                            TransactionDirection::Out
                                        };
                                    }
                                }
                                "unit" => {
                                    if let Some(val) = pair.get(1)
                                        && !val.trim().is_empty()
                                    {
                                        unit = normalize_cashu_unit(val);
                                    }
                                }
                                "amount" => {
                                    if let Some(val) = pair.get(1) {
                                        match val.parse::<u64>() {
                                            Ok(parsed_amount) => {
                                                amount = Some(parsed_amount);
                                            }
                                            Err(e) => {
                                                log::error!(
                                                    "Failed to parse amount in history event {}: '{}' - {}",
                                                    event.id.to_hex(), val, e
                                                );
                                            }
                                        }
                                    }
                                }
                                "e" => {
                                    if let (Some(event_id), Some(marker)) =
                                        (pair.get(1), pair.get(3))
                                    {
                                        match marker.as_str() {
                                            "created" => created_tokens.push(event_id.clone()),
                                            "destroyed" => {
                                                destroyed_tokens.push(event_id.clone())
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        let redeemed_events: Vec<String> = event
                            .tags
                            .iter()
                            .filter_map(|tag| {
                                let vec = tag.clone().to_vec();
                                if vec.len() > 3 && vec[0] == "e" && vec[3] == "redeemed" {
                                    Some(vec[1].clone())
                                } else {
                                    None
                                }
                            })
                            .collect();
                        if let Some(parsed_amount) = amount {
                            history.push(HistoryItem {
                                event_id: event.id.to_hex(),
                                direction,
                                amount: parsed_amount,
                                unit,
                                created_at: event.created_at.as_secs(),
                                created_tokens,
                                destroyed_tokens,
                                redeemed_events,
                            });
                        } else {
                            log::warn!(
                                "Skipping history event {} due to missing or invalid amount",
                                event.id.to_hex()
                            );
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to parse history event {}: {}", event.id, e);
                    }
                }
            }
            if !auth_store::session_current(session_gen) {
                return Ok(());
            }
            if is_incremental {
                let new_history_count = history.len();
                let existing_history = WALLET_HISTORY.resolve().data().peek().clone();
                let existing_event_ids: HashSet<String> = existing_history
                    .iter()
                    .map(|h| h.event_id.clone())
                    .collect();
                let mut merged_history = existing_history;
                for item in history {
                    if !existing_event_ids.contains(&item.event_id) {
                        merged_history.push(item);
                    }
                }
                merged_history.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
                log::info!(
                    "Incremental history sync: {} total items (fetched {} new events)",
                    merged_history.len(),
                    new_history_count
                );
                *WALLET_HISTORY.resolve().data().write() = merged_history;
            } else {
                history.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
                log::info!("Full history sync: {} items", history.len());
                *WALLET_HISTORY.resolve().data().write() = history;
            }
            // Subtract a 60s clock-skew overlap window (same pattern as `fetch_tokens`)
            // and merge into the latest `SYNC_STATE` so concurrent token syncs are not clobbered.
            let new_sync_ts = crate::platform::timestamp::now_secs().saturating_sub(60);
            let latest_sync = SYNC_STATE.peek().clone().or(sync_state);
            let new_sync_state = SyncState {
                last_token_sync: latest_sync.as_ref().map(|s| s.last_token_sync).unwrap_or(0),
                last_history_sync: new_sync_ts,
                last_deletion_sync: latest_sync
                    .as_ref()
                    .map(|s| s.last_deletion_sync)
                    .unwrap_or(0),
                known_token_event_ids: latest_sync
                    .as_ref()
                    .map(|s| s.known_token_event_ids.clone())
                    .unwrap_or_default(),
            };
            if !auth_store::session_current(session_gen) {
                return Ok(());
            }
            *SYNC_STATE.write() = Some(new_sync_state.clone());
            if *crate::stores::cashu_cdk_bridge::WALLET_ENGINE_READY.peek()
                && auth_store::session_current(session_gen)
                && let Err(e) =
                    super::engine_client::save_extra_json("sync_state", &new_sync_state).await
            {
                log::warn!("Failed to persist sync state to Cashu localstore: {}", e);
            }
            Ok(())
        }
        Err(e) => {
            log::error!("Failed to fetch history: {}", e);
            Err(format!("Failed to fetch history: {}", e))
        }
    }
}
