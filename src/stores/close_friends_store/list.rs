//! Private NIP-51 `kind 30000` (`d="close-friends"`) list sync, debounced
//! persistence, and recipient reachability checks.

use std::sync::atomic::Ordering;
use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::{Event, EventBuilder, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_protocol::close_friends::{
    decode_close_friends_list, encode_close_friends_list, normalize_hex_pubkey,
    CLOSE_FRIENDS_D_TAG, KIND_FOLLOW_SET, MAX_CLOSE_FRIENDS,
};

use super::{
    CloseFriendsSyncState, CLOSE_FRIENDS_MEMBERS, CLOSE_FRIENDS_SYNC_STATE, LIST_PUBLISH_GEN,
};
use crate::stores::{auth_store, nostr_client, relay, signer};

/// Reachability status of a Close Friend for NIP-59 gift-wrap delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FriendReachability {
    /// Friend publishes NIP-17 `kind 10050` DM inbox relays (preferred).
    InboxRelays(usize),
    /// Friend lacks `kind 10050` but publishes NIP-65 `kind 10002` read relays.
    ReadRelaysFallback(usize),
    /// Friend publishes neither — gift wraps cannot be delivered privately.
    Unreachable,
}

pub(crate) fn storage_key_for(pubkey_hex: &str) -> String {
    format!(
        "nostrblue_close_friends_list_{}",
        pubkey_hex.to_ascii_lowercase()
    )
}

/// Synchronously hydrate `CLOSE_FRIENDS_MEMBERS` from local storage if present.
pub(crate) fn hydrate_from_local_storage_sync(pubkey_hex: &str) {
    let key = storage_key_for(pubkey_hex);
    if let Some(raw) = crate::platform::storage::get_string(&key) {
        let mut parsed = decode_close_friends_list(&raw);
        parsed.retain(|pk| !pk.eq_ignore_ascii_case(pubkey_hex));
        if !parsed.is_empty() && CLOSE_FRIENDS_MEMBERS.peek().is_empty() {
            *CLOSE_FRIENDS_MEMBERS.write() = parsed;
        }
    }
}

fn save_to_local_storage(pubkey_hex: &str, members: &[String]) {
    let key = storage_key_for(pubkey_hex);
    let encoded = encode_close_friends_list(members);
    let _ = crate::platform::storage::set_string(&key, &encoded);
}

/// Lazily load and decrypt the user's NIP-51 `kind 30000` (`d="close-friends"`)
/// list from local cache, local DB, user relays, and DISCOVERY-only indexers.
pub async fn ensure_close_friends_loaded() -> Result<Vec<String>, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Ok(Vec::new());
    }
    let session_gen = auth_store::session_generation();
    let Some(our_hex) = auth_store::get_pubkey() else {
        return Ok(Vec::new());
    };
    let our_pk = PublicKey::parse(&our_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;

    // Hydrate from local storage immediately for zero-flicker UI.
    hydrate_from_local_storage_sync(&our_hex);

    if matches!(*CLOSE_FRIENDS_SYNC_STATE.peek(), CloseFriendsSyncState::Ready) {
        return Ok(CLOSE_FRIENDS_MEMBERS.peek().clone());
    }

    *CLOSE_FRIENDS_SYNC_STATE.write() = CloseFriendsSyncState::Loading;

    // Wait briefly for user relays to apply on cold start so we query the user's own relays.
    relay::wait_for_user_relays(Duration::from_secs(4), "close_friends_list").await;
    if !auth_store::session_current(session_gen) {
        return Ok(Vec::new());
    }

    let Some(client) = nostr_client::get_client() else {
        *CLOSE_FRIENDS_SYNC_STATE.write() =
            CloseFriendsSyncState::Error("Client not initialized".to_string());
        return Err("Client not initialized".to_string());
    };

    let filter = Filter::new()
        .author(our_pk)
        .kind(Kind::Custom(KIND_FOLLOW_SET))
        .identifier(CLOSE_FRIENDS_D_TAG)
        .limit(5);

    let mut events: Vec<Event> = client
        .database()
        .query(filter.clone())
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();

    let outbox = relay::nip65::OUTBOX_RELAYS.peek().clone();
    let mut outbox_ok = false;
    let outbox_filter = filter.clone();
    let (pool_res, indexer_res, outbox_events) = tokio::join!(
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(vec![filter.clone()]),
            nostr_client::FetchProfile::Fast,
        ),
        relay::nip65::fetch_events_from_indexers(&client, filter, Duration::from_secs(5)),
        async {
            if outbox.is_empty() {
                return None;
            }
            let connected: Vec<String> =
                relay::coverage::ensure_gossip_relays_connected(&client, &outbox)
                    .await
                    .into_iter()
                    .map(|u| u.to_string())
                    .collect();
            if connected.is_empty() {
                return Some(Err("No Private Outbox relays connected".to_string()));
            }
            Some(
                relay::connection::fetch_events_from_relays(
                    &client,
                    outbox_filter,
                    connected,
                    Duration::from_secs(5),
                )
                .await,
            )
        }
    );
    if !auth_store::session_current(session_gen) {
        return Ok(Vec::new());
    }
    if let Ok(found) = &pool_res {
        events.extend(found.iter().cloned());
    }
    if let Ok(found) = &indexer_res {
        events.extend(found.iter().cloned());
    }
    if let Some(Ok(found)) = outbox_events {
        outbox_ok = true;
        events.extend(found);
    }

    let newest = events
        .into_iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)));

    if let Some(ev) = newest
        && !ev.content.trim().is_empty()
    {
        let Some(active_signer) = signer::get_signer() else {
            *CLOSE_FRIENDS_SYNC_STATE.write() =
                CloseFriendsSyncState::Error("No signer available".to_string());
            return Err("No signer available".to_string());
        };
        match active_signer
            .as_nostr_signer()
            .nip44_decrypt(&our_pk, &ev.content)
            .await
        {
            Ok(decrypted) => {
                if !auth_store::session_current(session_gen) {
                    return Ok(Vec::new());
                }
                let mut members = decode_close_friends_list(&decrypted);
                members.retain(|pk| !pk.eq_ignore_ascii_case(&our_hex));
                save_to_local_storage(&our_hex, &members);
                *CLOSE_FRIENDS_MEMBERS.write() = members.clone();
                *CLOSE_FRIENDS_SYNC_STATE.write() = CloseFriendsSyncState::Ready;
                return Ok(members);
            }
            Err(e) => {
                log::warn!("Failed to decrypt Close Friends list: {e}");
                *CLOSE_FRIENDS_SYNC_STATE.write() =
                    CloseFriendsSyncState::Error(format!("Could not decrypt list: {e}"));
                return Err(format!("Could not decrypt Close Friends list: {e}"));
            }
        }
    }

    // Fail closed when every remote source failed and no cached event was found:
    // marking Ready with an empty list would let the next add_member wipe the remote list.
    let any_remote_ok = pool_res.is_ok() || indexer_res.is_ok() || outbox_ok;
    if !any_remote_ok {
        let msg = "Could not load Close Friends list from relays".to_string();
        *CLOSE_FRIENDS_SYNC_STATE.write() = CloseFriendsSyncState::Error(msg.clone());
        return Err(msg);
    }

    *CLOSE_FRIENDS_SYNC_STATE.write() = CloseFriendsSyncState::Ready;
    Ok(CLOSE_FRIENDS_MEMBERS.peek().clone())
}

/// Add a pubkey to Close Friends (normalizes, excludes self, caps at 60) and
/// schedules a debounced encrypted NIP-51 publish.
pub fn add_member(pubkey_raw: &str) -> Result<(), String> {
    if !matches!(*CLOSE_FRIENDS_SYNC_STATE.peek(), CloseFriendsSyncState::Ready) {
        return Err("Close Friends list has not finished syncing from relays yet".to_string());
    }
    let Some(norm) = PublicKey::parse(pubkey_raw)
        .ok()
        .map(|pk| pk.to_hex())
        .or_else(|| normalize_hex_pubkey(pubkey_raw))
    else {
        return Err("Invalid pubkey".to_string());
    };
    let Some(our_hex) = auth_store::get_pubkey() else {
        return Err("Sign in required".to_string());
    };
    if norm.eq_ignore_ascii_case(&our_hex) {
        return Err("You are automatically included in your Close Friends".to_string());
    }
    let mut members = CLOSE_FRIENDS_MEMBERS.peek().clone();
    if members.iter().any(|m| m.eq_ignore_ascii_case(&norm)) {
        return Ok(());
    }
    if members.len() >= MAX_CLOSE_FRIENDS {
        return Err(format!(
            "Close Friends is limited to {MAX_CLOSE_FRIENDS} people"
        ));
    }
    members.push(norm);
    commit_local_and_schedule_publish(&our_hex, members);
    Ok(())
}

/// Remove a pubkey from Close Friends and schedule a debounced encrypted publish.
pub fn remove_member(pubkey_raw: &str) {
    if !matches!(*CLOSE_FRIENDS_SYNC_STATE.peek(), CloseFriendsSyncState::Ready) {
        log::warn!("Refusing to modify Close Friends list before relay sync completes");
        return;
    }
    let Some(our_hex) = auth_store::get_pubkey() else {
        return;
    };
    let norm = PublicKey::parse(pubkey_raw)
        .ok()
        .map(|pk| pk.to_hex())
        .unwrap_or_else(|| pubkey_raw.trim().to_ascii_lowercase());
    let mut members = CLOSE_FRIENDS_MEMBERS.peek().clone();
    let before = members.len();
    members.retain(|m| !m.eq_ignore_ascii_case(&norm));
    if members.len() != before {
        commit_local_and_schedule_publish(&our_hex, members);
    }
}

fn commit_local_and_schedule_publish(our_hex: &str, members: Vec<String>) {
    save_to_local_storage(our_hex, &members);
    *CLOSE_FRIENDS_MEMBERS.write() = members.clone();
    *CLOSE_FRIENDS_SYNC_STATE.write() = CloseFriendsSyncState::Ready;

    let publish_gen = LIST_PUBLISH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let session_gen = auth_store::session_generation();
    let our_hex_owned = our_hex.to_string();

    crate::platform::spawn::spawn_forever_catch_unwind("close_friends_list_publish", async move {
        crate::platform::timer::sleep_ms(2_000).await;
        if LIST_PUBLISH_GEN.load(Ordering::SeqCst) != publish_gen
            || !auth_store::session_current(session_gen)
        {
            return;
        }
        if let Err(e) = publish_close_friends_list_now(&our_hex_owned, &members).await {
            log::warn!("Debounced Close Friends list publish failed: {e}");
        }
    });
}

/// Immediately encrypt and publish the NIP-51 `kind 30000` (`d="close-friends"`) list.
pub async fn publish_close_friends_list_now(
    our_hex: &str,
    members: &[String],
) -> Result<String, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer available".to_string());
    }
    let our_pk = PublicKey::parse(our_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let active_signer = signer::get_signer().ok_or("No signer available")?;
    let plaintext = encode_close_friends_list(members);
    let ciphertext = active_signer
        .as_nostr_signer()
        .nip44_encrypt(&our_pk, &plaintext)
        .await?;

    let builder = EventBuilder::new(Kind::Custom(KIND_FOLLOW_SET), ciphertext)
        .tags([Tag::identifier(CLOSE_FRIENDS_D_TAG)]);

    // Route strictly to `kind 10013` Private Outbox relays when configured; otherwise
    // publish to personal non-broadcast WRITE relays (stripping `10088` BROADCAST_RELAYS).
    // Fail closed if no private/write relays resolve.
    let outbox = relay::nip65::OUTBOX_RELAYS.peek().clone();
    let targets = if !outbox.is_empty() {
        outbox
    } else {
        let broadcast: std::collections::HashSet<String> = relay::nip65::BROADCAST_RELAYS
            .peek()
            .iter()
            .map(|u| u.trim().trim_end_matches('/').to_ascii_lowercase())
            .collect();
        if let Some(client) = nostr_client::get_client() {
            client
                .relays()
                .with_capabilities(nostr_sdk::relay::RelayCapabilities::WRITE)
                .await
                .keys()
                .map(|u| u.as_str().trim().trim_end_matches('/').to_string())
                .filter(|u| !broadcast.contains(&u.to_ascii_lowercase()))
                .collect()
        } else {
            Vec::new()
        }
    };
    if targets.is_empty() {
        return Err(
            "No private outbox or write relays available; refusing to broadcast Close Friends list publicly."
                .to_string(),
        );
    }

    let event = crate::stores::publish_queue::enqueue_builder_targeted(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("close_friends_list".to_string()),
        targets,
    )
    .await
    .map_err(|e| format!("Failed to sign Close Friends list: {e}"))?;

    Ok(event.id.to_hex())
}

/// Check whether a Close Friend has reachable relays (`kind 10050` inbox preferred,
/// NIP-65 `kind 10002` read fallback).
pub async fn check_friend_reachability(pubkey_hex: &str) -> FriendReachability {
    let Ok(pk) = PublicKey::parse(pubkey_hex) else {
        return FriendReachability::Unreachable;
    };
    let Some(client) = nostr_client::get_client() else {
        return FriendReachability::Unreachable;
    };
    let inbox = crate::stores::dms::inbox_relay_urls_for(&client, pk).await;
    if !inbox.is_empty() {
        return FriendReachability::InboxRelays(inbox.len());
    }
    let fallback = crate::stores::dms::recipient_inbox_or_read_relays(&client, pk).await;
    if !fallback.is_empty() {
        return FriendReachability::ReadRelaysFallback(fallback.len());
    }
    FriendReachability::Unreachable
}
