#![allow(unused_imports)]
use super::*;
use crate::error::NostrBlueError;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::PublishResult;
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use instant::Instant;
use lru::LruCache;
use nostr::nips::nip17;
use nostr::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp, UnsignedEvent};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Per-conversation and per-MLS-group last-read timestamps (unix seconds),
/// persisted to `platform::storage` per signed-in account.
pub static DM_LAST_READ: GlobalSignal<HashMap<String, u64>> = Signal::global(HashMap::new);

/// Currently active DM conversation key (when `/dms` has a thread open),
/// so background live delivery marks incoming messages read immediately
/// instead of incrementing unread badges or firing OS notifications.
pub static ACTIVE_DM_CONVERSATION: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Delivery state of an outgoing NIP-17 DM rumor sent during this session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DmDeliveryStatus {
    Sending,
    Sent { relay_count: usize },
    Partial { ok: usize, total: usize },
    Failed(String),
}

/// Outgoing delivery metadata keyed by rumor `EventId` for delivery ticks,
/// relay inspection modals, and 1-tap retry without losing message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmDeliveryRecord {
    pub status: DmDeliveryStatus,
    pub relays: Vec<String>,
    pub conversation_key: String,
    pub content: String,
    pub reply_to: Option<EventId>,
    pub subject: Option<String>,
    pub expiration_secs: Option<u64>,
    /// Preserved original rumor (including kind-15 encrypted media tags & URL)
    /// so `retry_dm` re-sends the exact rumor rather than downgrading media to text.
    pub rumor: Option<UnsignedEvent>,
}

/// Session-local outgoing DM delivery tracking keyed by rumor `EventId`.
pub static DM_DELIVERY_STATUS: crate::stores::entity_store::GlobalEntityStore<EventId, DmDeliveryRecord> =
    Global::new(|| crate::stores::entity_store::EntityMap::new(1024));

pub(super) fn read_state_storage_key(pubkey_hex: &str) -> String {
    format!("nb_dm_last_read_v1:{}", pubkey_hex.to_ascii_lowercase())
}

pub(super) fn mls_read_key(mls_group_id_hex: &str) -> String {
    format!("mls:{}", mls_group_id_hex.to_ascii_lowercase())
}

pub(super) fn persist_read_state(map: &HashMap<String, u64>) {
    if let Some(pk) = auth_store::get_pubkey() {
        let _ = crate::platform::storage::set(&read_state_storage_key(&pk), map);
    }
}

pub(super) fn compute_unread_for_messages(
    messages: &[ConversationMessage],
    our_pubkey_hex: &str,
    last_read: u64,
) -> usize {
    messages
        .iter()
        .filter(|m| {
            !m.sender().to_hex().eq_ignore_ascii_case(our_pubkey_hex)
                && m.created_at().as_secs() > last_read
        })
        .count()
}

/// Load persisted per-conversation last-read cursors for `pubkey_hex` and
/// recompute unread counts on any already-loaded conversations.
pub fn load_read_state(pubkey_hex: &str) {
    let loaded = crate::platform::storage::get::<HashMap<String, u64>>(
        &read_state_storage_key(pubkey_hex),
    )
    .unwrap_or_default();
    *DM_LAST_READ.write() = loaded.clone();
    let our_hex = pubkey_hex.to_ascii_lowercase();
    let mut conversations = CONVERSATIONS.resolve().data();
    let mut store = conversations.write();
    for convo in store.values_mut() {
        let last_read = loaded.get(&convo.pubkey).copied().unwrap_or(0);
        convo.unread_count = compute_unread_for_messages(&convo.messages, &our_hex, last_read);
    }
}

/// Mark a single DM conversation read up to `max(now, newest_message_ts)`.
pub fn mark_conversation_read(conversation_key: &str) {
    let newest_ts = CONVERSATIONS
        .resolve()
        .data()
        .peek()
        .get(conversation_key)
        .and_then(|c| c.messages.last())
        .map(|m| m.created_at().as_secs())
        .unwrap_or(0);
    let cursor = crate::platform::timestamp::now_secs().max(newest_ts);
    let snapshot = {
        let mut map = DM_LAST_READ.write();
        let entry = map.entry(conversation_key.to_string()).or_insert(0);
        if cursor > *entry {
            *entry = cursor;
        }
        map.clone()
    };
    if let Some(convo) = CONVERSATIONS.resolve().data().write().get_mut(conversation_key) {
        convo.unread_count = 0;
    }
    persist_read_state(&snapshot);
}

/// Mark all DM conversations and active MLS groups read.
pub fn mark_all_conversations_read() {
    let now = crate::platform::timestamp::now_secs();
    let snapshot = {
        let mut map = DM_LAST_READ.write();
        {
            let mut conversations = CONVERSATIONS.resolve().data();
            let mut store = conversations.write();
            for (key, convo) in store.iter_mut() {
                let newest = convo
                    .messages
                    .last()
                    .map(|m| m.created_at().as_secs())
                    .unwrap_or(0);
                let cursor = now.max(newest);
                let entry = map.entry(key.clone()).or_insert(0);
                if cursor > *entry {
                    *entry = cursor;
                }
                convo.unread_count = 0;
            }
        }
        for group in crate::stores::social::marmot_store::MARMOT_GROUPS.peek().iter() {
            let newest = crate::stores::social::marmot_store::peek_group_messages(
                &group.mls_group_id_hex,
            )
            .last()
            .map(|m| m.created_at)
            .unwrap_or(0);
            let cursor = now.max(newest);
            let entry = map.entry(mls_read_key(&group.mls_group_id_hex)).or_insert(0);
            if cursor > *entry {
                *entry = cursor;
            }
        }
        map.clone()
    };
    persist_read_state(&snapshot);
}

/// Mark a Marmot MLS group read up to `max(now, newest_message_ts)`.
pub fn mark_mls_group_read(mls_group_id_hex: &str) {
    let newest = crate::stores::social::marmot_store::peek_group_messages(mls_group_id_hex)
        .last()
        .map(|m| m.created_at)
        .unwrap_or(0);
    let cursor = crate::platform::timestamp::now_secs().max(newest);
    let snapshot = {
        let mut map = DM_LAST_READ.write();
        let entry = map.entry(mls_read_key(mls_group_id_hex)).or_insert(0);
        if cursor > *entry {
            *entry = cursor;
        }
        map.clone()
    };
    persist_read_state(&snapshot);
}

/// Unread message count for a single Marmot MLS group (O(1) per-group tracking).
pub fn mls_group_unread_count(mls_group_id_hex: &str) -> usize {
    let our_hex = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let last_read = DM_LAST_READ
        .read()
        .get(&mls_read_key(mls_group_id_hex))
        .copied()
        .unwrap_or(0);
    crate::stores::social::marmot_store::get_group_messages_tracked(mls_group_id_hex)
        .iter()
        .filter(|m| {
            !m.sender_pubkey_hex.eq_ignore_ascii_case(&our_hex) && m.created_at > last_read
        })
        .count()
}

/// Total unread count across all DM conversations, pending MLS Welcomes, and
/// unread MLS group messages. Drives navigation badges across desktop, tablet,
/// and mobile shells.
pub fn total_unread_count() -> usize {
    let dm_unread: usize = CONVERSATIONS
        .resolve()
        .data()
        .read()
        .values()
        .map(|c| c.unread_count)
        .sum();
    let pending_welcomes = crate::stores::social::marmot_store::MARMOT_PENDING_WELCOMES
        .read()
        .len();
    let our_hex = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let last_read_map = DM_LAST_READ.read();
    let groups = crate::stores::social::marmot_store::MARMOT_GROUPS.read();
    let mls_unread: usize = groups
        .iter()
        .map(|group| {
            let last_read = last_read_map
                .get(&mls_read_key(&group.mls_group_id_hex))
                .copied()
                .unwrap_or(0);
            crate::stores::social::marmot_store::get_group_messages_tracked(
                &group.mls_group_id_hex,
            )
            .iter()
            .filter(|m| {
                !m.sender_pubkey_hex.eq_ignore_ascii_case(&our_hex) && m.created_at > last_read
            })
            .count()
        })
        .sum();
    dm_unread
        .saturating_add(pending_welcomes)
        .saturating_add(mls_unread)
}

/// Normalize one or more comma/whitespace-separated recipient pubkeys (`npub1…`
/// or 64-char hex) into the canonical sorted lowercase hex conversation key
/// `(conversation_key, sorted_peer_hexes)` matching [`classify_nip17_conversation`].
pub fn canonical_conversation_key(
    raw: &str,
    our_pubkey: Option<&str>,
) -> Result<(String, Vec<String>), String> {
    let our_hex = our_pubkey.and_then(|pk| PublicKey::parse(pk).ok().map(|p| p.to_hex()));
    let mut parsed: Vec<String> = Vec::new();
    for token in raw
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pk = PublicKey::parse(token)
            .map_err(|e| format!("Invalid recipient pubkey '{}': {}", token, e))?;
        let hex = pk.to_hex();
        if !parsed.contains(&hex) {
            parsed.push(hex);
        }
    }
    if parsed.is_empty() {
        return Err("At least one valid recipient pubkey is required".to_string());
    }
    let mut peers: Vec<String> = match our_hex {
        Some(ref me) => {
            let without_me: Vec<String> = parsed.iter().filter(|p| *p != me).cloned().collect();
            if without_me.is_empty() {
                vec![me.clone()]
            } else {
                without_me
            }
        }
        None => parsed,
    };
    peers.sort();
    peers.dedup();
    let key = peers.join(",");
    Ok((key, peers))
}

/// True once at least one DM sync has completed in this session.
pub fn has_synced() -> bool {
    LAST_DM_SYNC.resolve().data().peek().as_secs() > 0
}

/// Clear DM caches (called on logout/account switch)
pub fn clear_caches() {
    CONVERSATIONS.resolve().data().write().clear();
    if dioxus_core::Runtime::try_current().is_some() {
        DECRYPTED_BY_PARTNER.resolve().clear_entries();
        DM_DELIVERY_STATUS.resolve().clear_entries();
    }
    *LAST_DM_SYNC.resolve().data().write() = Timestamp::from(0);
    DM_LAST_READ.write().clear();
    *ACTIVE_DM_CONVERSATION.write() = None;
    get_decrypt_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    get_gift_wrap_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

