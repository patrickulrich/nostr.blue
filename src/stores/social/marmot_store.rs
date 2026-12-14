//! Marmot / MLS (RFC 9420) encrypted group chat store.
//!
//! Manages the signed-in account's [`MarmotEngine`] inside account-scoped
//! encrypted storage, publishes kind `30443` KeyPackages, sends and unwraps
//! NIP-59 gift-wrapped kind `444` Welcomes, and encrypts/decrypts ephemeral-
//! signed kind `445` group events.

use crate::platform::{secure_storage, timestamp};
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::{auth_store, nostr_client, publish_queue, relay, signer};
use dioxus::prelude::*;
use nostr::prelude::{Event, Filter, Kind, PublicKey, SingleLetterTag, UnsignedEvent};
use nostrblue_protocol::marmot::{
    DecryptedMarmotMessage, MarmotEngine, MarmotGroupSummary, MarmotProcessedEvent,
    KIND_GROUP_MESSAGE, KIND_KEY_PACKAGE, KIND_LEGACY_KEY_PACKAGE, KIND_WELCOME_RUMOR,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

const MAX_MESSAGES_PER_GROUP: usize = 500;
const DEFAULT_KP_SLOT: &str = "nostr-blue-default";

/// An incoming NIP-59 unwrapped Marmot kind-444 Welcome invite awaiting user acceptance.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingMarmotWelcome {
    pub wrap_event_id: String,
    pub sender_pubkey_hex: String,
    pub created_at: u64,
    pub relays: Vec<String>,
    pub rumor: UnsignedEvent,
}

/// Active MLS groups for the signed-in account.
pub static MARMOT_GROUPS: GlobalSignal<Vec<MarmotGroupSummary>> = Signal::global(Vec::new);

/// Decrypted MLS group messages keyed by `mls_group_id_hex`.
pub static MARMOT_MESSAGES: GlobalSignal<HashMap<String, Vec<DecryptedMarmotMessage>>> =
    Signal::global(HashMap::new);

/// Incoming kind-444 Welcomes waiting to be accepted.
pub static MARMOT_PENDING_WELCOMES: GlobalSignal<Vec<PendingMarmotWelcome>> =
    Signal::global(Vec::new);

/// Active published KeyPackageRef hex for the current session (if published).
pub static MARMOT_KEY_PACKAGE_REF: GlobalSignal<Option<String>> = Signal::global(|| None);

static ENGINE: OnceLock<Mutex<Option<MarmotEngine>>> = OnceLock::new();
static SEEN_EVENTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn engine_lock() -> &'static Mutex<Option<MarmotEngine>> {
    ENGINE.get_or_init(|| Mutex::new(None))
}

fn seen_events_lock() -> &'static Mutex<HashSet<String>> {
    SEEN_EVENTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn state_storage_key(pubkey_hex: &str) -> String {
    format!("marmot_mls_state_{}", pubkey_hex.to_ascii_lowercase())
}

fn kp_ref_storage_key(pubkey_hex: &str) -> String {
    format!("marmot_kp_ref_{}", pubkey_hex.to_ascii_lowercase())
}

fn active_pubkey_hex() -> Result<String, String> {
    auth_store::AUTH_STATE
        .peek()
        .pubkey
        .clone()
        .ok_or_else(|| "Sign in first to use MLS encrypted groups".to_string())
        .map(|pk| pk.to_ascii_lowercase())
}

fn persist_engine_locked(engine: &MarmotEngine) -> Result<(), String> {
    let snapshot = engine.export_snapshot()?;
    let key = state_storage_key(engine.identity_pubkey_hex());
    secure_storage::set_secret(&key, &snapshot)
        .map_err(|e| format!("Failed to persist MLS state: {e}"))
}

fn refresh_group_signal_locked(engine: &MarmotEngine) {
    *MARMOT_GROUPS.write() = engine.list_groups();
}

/// Reset all in-memory Marmot MLS state on logout or account switch.
pub fn reset() {
    if let Ok(mut guard) = engine_lock().lock() {
        *guard = None;
    }
    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.clear();
    }
    *MARMOT_GROUPS.write() = Vec::new();
    *MARMOT_MESSAGES.write() = HashMap::new();
    *MARMOT_PENDING_WELCOMES.write() = Vec::new();
    *MARMOT_KEY_PACKAGE_REF.write() = None;
}

/// Ensure the signed-in account's [`MarmotEngine`] is loaded from encrypted
/// storage (or freshly initialized) and sync reactive group signals.
pub fn ensure_initialized() -> Result<(), String> {
    let pubkey_hex = active_pubkey_hex()?;
    let mut guard = engine_lock()
        .lock()
        .map_err(|_| "MLS engine lock poisoned".to_string())?;

    let needs_load = match guard.as_ref() {
        Some(existing) => !existing.identity_pubkey_hex().eq_ignore_ascii_case(&pubkey_hex),
        None => true,
    };

    if needs_load {
        let storage_key = state_storage_key(&pubkey_hex);
        let engine = match secure_storage::get_secret(&storage_key) {
            Some(saved) if !saved.is_empty() => match MarmotEngine::import_snapshot(&saved) {
                Ok(restored) => restored,
                Err(e) => {
                    log::warn!("Failed to restore MLS state, initializing fresh engine: {e}");
                    let fresh = MarmotEngine::new(&pubkey_hex)?;
                    let _ = persist_engine_locked(&fresh);
                    fresh
                }
            },
            _ => {
                let fresh = MarmotEngine::new(&pubkey_hex)?;
                let _ = persist_engine_locked(&fresh);
                fresh
            }
        };
        refresh_group_signal_locked(&engine);
        *MARMOT_KEY_PACKAGE_REF.write() =
            secure_storage::get_secret(&kp_ref_storage_key(&pubkey_hex));
        *guard = Some(engine);
    }

    Ok(())
}

/// Create and publish a kind-`30443` Marmot KeyPackage so other users can invite
/// this account into MLS encrypted groups.
pub async fn publish_key_package() -> Result<String, String> {
    ensure_initialized()?;
    let relays = relay::nip65::get_write_relays();
    let now = timestamp::now_secs();

    let (builder, kp_ref_hex, pubkey_hex) = {
        let guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_ref()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let (builder, kp_ref_hex) = engine.create_key_package_event(DEFAULT_KP_SLOT, &relays, now)?;
        persist_engine_locked(engine)?;
        (builder, kp_ref_hex, engine.identity_pubkey_hex().to_string())
    };

    publish_queue::enqueue_builder(builder, QueueEventType::Group).await?;
    let _ = secure_storage::set_secret(&kp_ref_storage_key(&pubkey_hex), &kp_ref_hex);
    *MARMOT_KEY_PACKAGE_REF.write() = Some(kp_ref_hex.clone());
    Ok(kp_ref_hex)
}

/// Create a new Marmot MLS encrypted group locally with the signed-in account
/// as founding admin.
pub fn create_group(name: String, description: String) -> Result<MarmotGroupSummary, String> {
    let trimmed = name.trim().to_string();
    if trimmed.is_empty() {
        return Err("Group name cannot be empty".to_string());
    }
    ensure_initialized()?;
    let relays = relay::nip65::get_write_relays();

    let mut guard = engine_lock()
        .lock()
        .map_err(|_| "MLS engine lock poisoned".to_string())?;
    let engine = guard
        .as_mut()
        .ok_or_else(|| "MLS engine not initialized".to_string())?;
    let summary = engine.create_group(trimmed, description.trim().to_string(), relays, Vec::new())?;
    persist_engine_locked(engine)?;
    refresh_group_signal_locked(engine);
    Ok(summary)
}

/// Fetch a peer's newest kind-`30443` (or legacy `443`) KeyPackage, add them
/// to the MLS group, publish the kind-`445` Commit, and send them a NIP-59
/// gift-wrapped kind-`444` Welcome invite.
pub async fn invite_member(mls_group_id_hex: &str, peer_input: &str) -> Result<String, String> {
    ensure_initialized()?;
    let peer_pk = PublicKey::parse(peer_input.trim())
        .map_err(|e| format!("Invalid peer npub or hex pubkey: {e}"))?;

    let filter = Filter::new()
        .author(peer_pk)
        .kinds([
            Kind::Custom(KIND_KEY_PACKAGE),
            Kind::Custom(KIND_LEGACY_KEY_PACKAGE),
        ])
        .limit(10);

    let events = nostr_client::fetch(filter, nostr_client::FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch peer KeyPackage: {e}"))?;

    let mut kp_events: Vec<Event> = events.into_iter().collect();
    kp_events.sort_by(|a, b| {
        // Prefer modern kind 30443 over legacy 443, then newest created_at
        let a_modern = a.kind.as_u16() == KIND_KEY_PACKAGE;
        let b_modern = b.kind.as_u16() == KIND_KEY_PACKAGE;
        b_modern
            .cmp(&a_modern)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    let peer_kp_event = kp_events.into_iter().next().ok_or_else(|| {
        "Peer has not published a Marmot MLS KeyPackage (kind 30443/443) yet".to_string()
    })?;

    let now = timestamp::now_secs();
    let (bundle, group_relays) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        let bundle = engine.add_member(mls_group_id_hex, &peer_kp_event, now)?;
        persist_engine_locked(engine)?;
        refresh_group_signal_locked(engine);
        (bundle, group_relays)
    };

    // 1. Publish kind-445 Commit to group relays
    let commit_relays = if group_relays.is_empty() {
        None
    } else {
        Some(group_relays)
    };
    publish_queue::enqueue(
        bundle.commit_event_445,
        QueueEventType::Group,
        commit_relays,
        HashMap::new(),
    )
    .await;

    // 2. NIP-59 gift-wrap the kind-444 Welcome rumor and deliver to the invited peer
    let active_signer = signer::get_signer()
        .ok_or_else(|| "No active signer available to seal Welcome invite".to_string())?
        .as_nostr_signer();
    let wrapped_welcome = signer::gift_wrap(&*active_signer, peer_pk, bundle.welcome_rumor_444)
        .await
        .map_err(|e| format!("Failed to NIP-59 gift-wrap Welcome: {e}"))?;

    let target_relays = relay::coverage::get_relays_for_pubkey(&peer_pk.to_hex());
    let wrap_relays = if target_relays.is_empty() {
        None
    } else {
        Some(target_relays)
    };
    publish_queue::enqueue(
        wrapped_welcome,
        QueueEventType::Group,
        wrap_relays,
        HashMap::new(),
    )
    .await;

    Ok(bundle.invited_pubkey_hex)
}

/// Encrypt and publish a chat message to a Marmot MLS group as an ephemeral-
/// key-signed kind-`445` event.
pub async fn send_message(
    mls_group_id_hex: &str,
    plaintext: &str,
) -> Result<DecryptedMarmotMessage, String> {
    let trimmed = plaintext.trim();
    if trimmed.is_empty() {
        return Err("Message cannot be empty".to_string());
    }
    ensure_initialized()?;
    let now = timestamp::now_secs();

    let (outer_event, local_msg, group_relays) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        let (outer_event, local_msg) =
            engine.encrypt_group_message(mls_group_id_hex, trimmed, now)?;
        persist_engine_locked(engine)?;
        (outer_event, local_msg, group_relays)
    };

    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.insert(outer_event.id.to_hex());
    }
    append_decrypted_message(local_msg.clone());

    let relays = if group_relays.is_empty() {
        None
    } else {
        Some(group_relays)
    };
    publish_queue::enqueue(outer_event, QueueEventType::Group, relays, HashMap::new()).await;

    Ok(local_msg)
}

/// Rotate group encryption keys via MLS SelfUpdate (post-compromise security).
pub async fn rotate_group_keys(mls_group_id_hex: &str) -> Result<u64, String> {
    ensure_initialized()?;
    let now = timestamp::now_secs();

    let (commit_event, new_epoch, group_relays) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        let (commit_event, new_epoch) = engine.self_update(mls_group_id_hex, now)?;
        persist_engine_locked(engine)?;
        refresh_group_signal_locked(engine);
        (commit_event, new_epoch, group_relays)
    };

    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.insert(commit_event.id.to_hex());
    }
    let relays = if group_relays.is_empty() {
        None
    } else {
        Some(group_relays)
    };
    publish_queue::enqueue(commit_event, QueueEventType::Group, relays, HashMap::new()).await;

    Ok(new_epoch)
}

/// Accept a pending kind-`444` Welcome invite, join the MLS group, and sync its
/// encrypted messages.
pub async fn accept_welcome(wrap_event_id: &str) -> Result<MarmotGroupSummary, String> {
    ensure_initialized()?;
    let pending = MARMOT_PENDING_WELCOMES
        .peek()
        .iter()
        .find(|w| w.wrap_event_id == wrap_event_id)
        .cloned()
        .ok_or_else(|| "Pending MLS invite not found".to_string())?;

    let summary = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let summary = engine.join_from_welcome(&pending.rumor)?;
        persist_engine_locked(engine)?;
        refresh_group_signal_locked(engine);
        summary
    };

    MARMOT_PENDING_WELCOMES
        .write()
        .retain(|w| w.wrap_event_id != wrap_event_id);

    let _ = sync_group_messages().await;
    Ok(summary)
}

/// Sync incoming NIP-59 gift-wrapped kind-`444` Welcomes AND kind-`445` group
/// events for all joined MLS groups.
pub async fn sync_welcomes_and_messages() -> Result<usize, String> {
    ensure_initialized()?;
    let mut processed_count = 0usize;
    processed_count += sync_pending_welcomes().await.unwrap_or(0);
    processed_count += sync_group_messages().await.unwrap_or(0);
    Ok(processed_count)
}

/// Ingest an already-unwrapped NIP-59 gift wrap if its inner rumor is a
/// Marmot kind-`444` Welcome. Returns `true` if a new pending invite was added.
///
/// Called by the shared NIP-59 dispatcher in `dms.rs` and by
/// `sync_pending_welcomes` so gift wraps are never unwrapped twice across
/// stores.
pub fn ingest_unwrapped_welcome(
    wrap_event_id: String,
    unwrapped: &nostr::nips::nip59::UnwrappedGift,
) -> bool {
    if let Ok(mut seen) = seen_events_lock().lock() {
        if !seen.insert(wrap_event_id.clone()) {
            return false;
        }
    }
    if unwrapped.rumor.kind.as_u16() != KIND_WELCOME_RUMOR {
        return false;
    }
    let relays: Vec<String> = unwrapped
        .rumor
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(String::as_str) == Some("relays"))
        .flat_map(|t| t.as_slice().iter().skip(1).cloned())
        .collect();

    let pending = PendingMarmotWelcome {
        wrap_event_id: wrap_event_id.clone(),
        sender_pubkey_hex: unwrapped.sender.to_hex(),
        created_at: unwrapped.rumor.created_at.as_secs(),
        relays,
        rumor: unwrapped.rumor.clone(),
    };
    let mut list = MARMOT_PENDING_WELCOMES.write();
    if !list.iter().any(|existing| existing.wrap_event_id == wrap_event_id) {
        list.push(pending);
        true
    } else {
        false
    }
}

async fn sync_pending_welcomes() -> Result<usize, String> {
    let pubkey_hex = active_pubkey_hex()?;
    let our_pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let active_signer = signer::get_signer()
        .ok_or_else(|| "No active signer to unwrap Welcomes".to_string())?
        .as_nostr_signer();

    let filter = Filter::new()
        .kind(Kind::GiftWrap)
        .pubkey(our_pk)
        .limit(50);

    let wraps = nostr_client::fetch(filter, nostr_client::FetchProfile::Std)
        .await
        .map_err(|e| format!("Fetch Welcome gift wraps failed: {e}"))?;

    let mut added = 0usize;
    for wrap in wraps {
        let wrap_id = wrap.id.to_hex();
        let already_seen = seen_events_lock()
            .lock()
            .map(|s| s.contains(&wrap_id))
            .unwrap_or(false);
        if already_seen {
            continue;
        }
        let Ok(unwrapped) = crate::stores::dms::unwrap_gift_wrap_cached(&*active_signer, &wrap).await
        else {
            continue;
        };
        if ingest_unwrapped_welcome(wrap_id, &unwrapped) {
            added += 1;
        }
    }

    Ok(added)
}

async fn sync_group_messages() -> Result<usize, String> {
    let h_tags: Vec<String> = MARMOT_GROUPS
        .peek()
        .iter()
        .map(|g| g.nostr_group_id_hex.clone())
        .collect();
    if h_tags.is_empty() {
        return Ok(0);
    }

    let filter = Filter::new()
        .kind(Kind::Custom(KIND_GROUP_MESSAGE))
        .custom_tags(SingleLetterTag::from_char('h').expect("h is ASCII"), h_tags)
        .limit(200);

    let events = nostr_client::fetch(filter, nostr_client::FetchProfile::Std)
        .await
        .map_err(|e| format!("Fetch kind-445 group messages failed: {e}"))?;

    let mut ordered: Vec<Event> = events.into_iter().collect();
    // Ascending chronological order so MLS epoch commits process before subsequent messages.
    ordered.sort_by_key(|e| (e.created_at, e.id));

    let mut new_messages = Vec::new();
    let mut state_changed = false;
    let mut processed = 0usize;

    {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let Some(engine) = guard.as_mut() else {
            return Ok(0);
        };

        for event in ordered {
            let eid = event.id.to_hex();
            let already_seen = seen_events_lock()
                .lock()
                .map(|s| s.contains(&eid))
                .unwrap_or(false);
            if already_seen {
                continue;
            }
            match engine.process_group_event(&event) {
                Ok(MarmotProcessedEvent::ApplicationMessage(msg)) => {
                    if let Ok(mut seen) = seen_events_lock().lock() {
                        seen.insert(eid);
                    }
                    new_messages.push(msg);
                    state_changed = true;
                    processed += 1;
                }
                Ok(MarmotProcessedEvent::EpochAdvanced { .. })
                | Ok(MarmotProcessedEvent::ProposalQueued { .. }) => {
                    if let Ok(mut seen) = seen_events_lock().lock() {
                        seen.insert(eid);
                    }
                    state_changed = true;
                    processed += 1;
                }
                Ok(MarmotProcessedEvent::Ignored) => {
                    if let Ok(mut seen) = seen_events_lock().lock() {
                        seen.insert(eid);
                    }
                }
                Err(e) => {
                    log::debug!("Skipping kind-445 event {eid}: {e}");
                }
            }
        }

        if state_changed {
            let _ = persist_engine_locked(engine);
            refresh_group_signal_locked(engine);
        }
    }

    for msg in new_messages {
        append_decrypted_message(msg);
    }

    Ok(processed)
}

fn append_decrypted_message(msg: DecryptedMarmotMessage) {
    let mut map = MARMOT_MESSAGES.write();
    let entry = map.entry(msg.mls_group_id_hex.clone()).or_default();
    if entry.iter().any(|m| m.event_id == msg.event_id) {
        return;
    }
    entry.push(msg);
    entry.sort_by_key(|m| (m.created_at, m.event_id.clone()));
    if entry.len() > MAX_MESSAGES_PER_GROUP {
        let excess = entry.len() - MAX_MESSAGES_PER_GROUP;
        entry.drain(0..excess);
    }
}
