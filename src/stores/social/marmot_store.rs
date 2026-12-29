//! Marmot / MLS (RFC 9420 + MDK) encrypted group chat store.
//!
//! Powered directly by MDK (`cgka-engine`, `transport-nostr-peeler`,
//! `marmot-pairing`) over dirty-partition encrypted storage (workspace SQLite
//! with ChaCha20-Poly1305 on Native Desktop/Android, and IndexedDB `STORE_BLOBS`
//! with the lazy `/marmot-worker.js` sidecar on Web WASM).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use dioxus::prelude::*;
use nostr::prelude::{Event, Filter, Keys, Kind, PublicKey, SecretKey, SingleLetterTag, Timestamp, UnsignedEvent};
use nostrblue_core::lifecycle::{
    MARMOT_MESSAGES_REVISION, MARMOT_PAIRING_STATUS, MarmotPeerKpStatus,
};
pub use nostrblue_core::lifecycle::{
    ACTIVE_MLS_GROUP, MARMOT_GROUPS, MARMOT_KEY_PACKAGE_REF, MARMOT_MESSAGES,
    MARMOT_PENDING_WELCOMES, PendingMarmotWelcome,
};
use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, GroupLifecycle, KIND_GROUP_MESSAGE, KIND_GROUP_RECOVERY_RUMOR,
    KIND_INNER_CHAT_RUMOR, KIND_INNER_POLL, KIND_INNER_THREAD_REPLY, KIND_KEY_PACKAGE,
    KIND_LEGACY_KEY_PACKAGE, KIND_PQ_WELCOME_RUMOR, KIND_SIBLING_WELCOME, KIND_WELCOME_RUMOR,
    MarmotConvergenceRelease, MarmotDiagnosticsSnapshot, MarmotDrainedEffects, MarmotGroupSummary,
    MarmotOutboundWelcome, MarmotPairingStatus, MarmotPendingWelcomeInfo, MarmotPreparedGroupAvatar,
    MarmotWorkerRequest, MarmotWorkerResponse, StoragePartitionOp, validate_kind_445_tags,
};
use nostrblue_protocol::messaging_types::{ChatFeedType, ChatNotificationMode};

use super::marmot_engine_client::{
    call_marmot_engine, commit_partition_ops, is_engine_loaded_for,
    load_account_partitions_and_messages, persist_chat_messages_delta, reset_engine_sync,
};
use crate::platform::{os_notify, secure_storage, spawn as platform_spawn, timestamp};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::{auth_store, dms, nostr_client, publish_queue, relay, signer};

const MAX_MESSAGES_PER_GROUP: usize = 500;
const KEY_PACKAGE_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;
const LEGACY_KP_RELAY_LIST_KIND: u16 = 10051;
const SYNC_PAGE_LIMIT: usize = 200;
const MAX_SYNC_PAGES_PER_GROUP: usize = 25;
/// Maximum `#h` tags placed in a single kind-445 REQ filter per relay
/// (matching MDK's `GROUP_BATCH_ROUTES = 50`).
pub const GROUP_BATCH_ROUTES: usize = 50;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PendingOutboundWelcome {
    id: String,
    mls_group_id_hex: String,
    invited_pubkey_hex: String,
    inbox_urls: Vec<String>,
    welcome_rumor_444: UnsignedEvent,
    created_at: u64,
}

fn bump_marmot_messages_revision() {
    if dioxus::core::Runtime::try_current().is_some() {
        MARMOT_MESSAGES_REVISION.with_mut(|rev| *rev = rev.wrapping_add(1));
    }
}

/// Read one MLS group's decrypted messages with O(1) per-group reactivity.
pub fn get_group_messages_tracked(mls_group_id_hex: &str) -> Vec<DecryptedMarmotMessage> {
    MARMOT_MESSAGES
        .resolve()
        .get_tracked(mls_group_id_hex)
        .unwrap_or_default()
}

/// Untracked read of one MLS group's decrypted messages.
pub fn peek_group_messages(mls_group_id_hex: &str) -> Vec<DecryptedMarmotMessage> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    MARMOT_MESSAGES
        .resolve()
        .peek_entry(mls_group_id_hex)
        .unwrap_or_default()
}

const SEEN_EVENTS_CAPACITY: usize = 32_768;

struct BoundedSeenSet<T: std::hash::Hash + Eq>(lru::LruCache<T, ()>);

impl<T: std::hash::Hash + Eq> BoundedSeenSet<T> {
    fn new(cap: usize) -> Self {
        Self(lru::LruCache::new(
            std::num::NonZeroUsize::new(cap).expect("non-zero LRU capacity"),
        ))
    }

    fn insert(&mut self, value: T) -> bool {
        self.0.put(value, ()).is_none()
    }

    fn contains<Q>(&self, value: &Q) -> bool
    where
        T: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.0.contains(value)
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

static LOADED_PUBKEY: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static HANDLED_WELCOMES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static SEEN_EVENTS: OnceLock<Mutex<BoundedSeenSet<String>>> = OnceLock::new();
static MESSAGES_SAVE_GEN: AtomicU64 = AtomicU64::new(0);
static LAST_WRITTEN_MESSAGES_GEN: AtomicU64 = AtomicU64::new(0);
static INIT_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static MESSAGES_WRITE_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static OUTBOUND_WELCOMES_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static GROUP_COMMIT_LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();
static ARMED_CONVERGENCE_TIMERS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn init_mutex() -> &'static tokio::sync::Mutex<()> {
    INIT_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn messages_write_mutex() -> &'static tokio::sync::Mutex<()> {
    MESSAGES_WRITE_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn outbound_welcomes_mutex() -> &'static tokio::sync::Mutex<()> {
    OUTBOUND_WELCOMES_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn group_commit_lock(mls_group_id_hex: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = GROUP_COMMIT_LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.entry(mls_group_id_hex.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn loaded_pubkey_lock() -> &'static Mutex<Option<String>> {
    LOADED_PUBKEY.get_or_init(|| Mutex::new(None))
}

fn handled_welcomes_lock() -> &'static Mutex<HashSet<String>> {
    HANDLED_WELCOMES.get_or_init(|| Mutex::new(HashSet::new()))
}

fn seen_events_lock() -> &'static Mutex<BoundedSeenSet<String>> {
    SEEN_EVENTS.get_or_init(|| Mutex::new(BoundedSeenSet::new(SEEN_EVENTS_CAPACITY)))
}

fn armed_convergence_timers_lock() -> &'static Mutex<HashSet<String>> {
    ARMED_CONVERGENCE_TIMERS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn pending_outbound_welcomes_key(pubkey_hex: &str) -> String {
    format!("marmot_outbound_welcomes_{}", pubkey_hex.to_ascii_lowercase())
}

fn legacy_v2_state_key(pubkey_hex: &str) -> String {
    format!("marmot_mls_state_{}", pubkey_hex.to_ascii_lowercase())
}

fn archived_legacy_v2_state_key(pubkey_hex: &str) -> String {
    format!(
        "marmot_legacy_v2_state_{}",
        pubkey_hex.to_ascii_lowercase()
    )
}

fn messages_storage_key(pubkey_hex: &str) -> String {
    format!("marmot_mls_messages_{}", pubkey_hex.to_ascii_lowercase())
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

fn refresh_group_signal(groups: Vec<MarmotGroupSummary>) {
    *MARMOT_GROUPS.write() = groups;
}

fn refresh_pending_welcomes_signal(welcomes: Vec<MarmotPendingWelcomeInfo>) {
    let mapped: Vec<PendingMarmotWelcome> = welcomes.into_iter().map(Into::into).collect();
    *MARMOT_PENDING_WELCOMES.write() = mapped;
}

fn fallback_group_relays() -> Vec<String> {
    let mut urls = relay::nip65::get_write_relays();
    if urls.is_empty() {
        urls = nostr_client::DEFAULT_RELAYS
            .iter()
            .take(3)
            .map(|s| (*s).to_string())
            .collect();
    }
    urls
}

/// Active live subscription targets scoped strictly per relay:
/// returns sorted `(relay_url, sorted_deduped_h_tags_for_that_relay)` so relay A
/// never learns `#h` routing IDs of groups that only live on relay B.
pub fn active_subscription_targets_by_relay() -> Vec<(String, Vec<String>)> {
    let groups = MARMOT_GROUPS.read();
    if groups.is_empty() {
        return Vec::new();
    }
    let mut by_relay: std::collections::BTreeMap<String, BTreeSet<String>> =
        std::collections::BTreeMap::new();
    let mut fallback_cache: Option<Vec<String>> = None;
    for g in groups.iter() {
        if g.lifecycle == GroupLifecycle::Disbanded || g.is_removed {
            continue;
        }
        let mut h_routes: Vec<&str> = Vec::with_capacity(1 + g.past_nostr_group_ids.len());
        if !g.nostr_group_id_hex.is_empty() {
            h_routes.push(g.nostr_group_id_hex.as_str());
        }
        for past_h in &g.past_nostr_group_ids {
            if !past_h.is_empty() && !h_routes.contains(&past_h.as_str()) {
                h_routes.push(past_h.as_str());
            }
        }
        if h_routes.is_empty() {
            continue;
        }
        let non_empty_relays: Vec<&str> = g
            .relays
            .iter()
            .map(String::as_str)
            .filter(|r| !r.is_empty())
            .collect();
        if non_empty_relays.is_empty() {
            let fb = fallback_cache.get_or_insert_with(fallback_group_relays);
            for r in fb.iter() {
                if !r.is_empty() {
                    let set = by_relay.entry(r.clone()).or_default();
                    for h in &h_routes {
                        set.insert((*h).to_string());
                    }
                }
            }
        } else {
            for r in non_empty_relays {
                let set = by_relay.entry(r.to_string()).or_default();
                for h in &h_routes {
                    set.insert((*h).to_string());
                }
            }
        }
    }
    by_relay
        .into_iter()
        .map(|(relay, h_set)| (relay, h_set.into_iter().collect()))
        .collect()
}

/// Reset all in-memory Marmot MLS state on logout or account switch.
pub fn reset() {
    MESSAGES_SAVE_GEN.fetch_add(1, Ordering::SeqCst);
    reset_engine_sync();
    if let Ok(mut loaded) = loaded_pubkey_lock().lock() {
        *loaded = None;
    }
    if let Ok(mut handled) = handled_welcomes_lock().lock() {
        handled.clear();
    }
    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.clear();
    }
    if let Ok(mut timers) = armed_convergence_timers_lock().lock() {
        timers.clear();
    }
    *MARMOT_GROUPS.write() = Vec::new();
    if dioxus::core::Runtime::try_current().is_some() {
        MARMOT_MESSAGES.resolve().clear_entries();
        *MARMOT_MESSAGES_REVISION.write() = 0;
    }
    *MARMOT_PENDING_WELCOMES.write() = Vec::new();
    *MARMOT_KEY_PACKAGE_REF.write() = None;
    *ACTIVE_MLS_GROUP.write() = None;
    *MARMOT_PAIRING_STATUS.write() = None;
}

// ---------------------------------------------------------------------------
// Message persistence (native SQLite delta + Web encrypted blob)
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
fn capture_messages_snapshot() -> Option<(u64, String, String)> {
    let pubkey_hex = active_pubkey_hex().ok()?;
    let map = MARMOT_MESSAGES.resolve().snapshot_entries();
    let json = serde_json::to_string(&map).ok()?;
    let generation = MESSAGES_SAVE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    Some((generation, messages_storage_key(&pubkey_hex), json))
}

async fn persist_messages_change(
    pubkey_hex: &str,
    upserts: Vec<DecryptedMarmotMessage>,
    delete_group: Option<String>,
    prune_before_secs: Option<u64>,
) {
    let _ = persist_chat_messages_delta(pubkey_hex, upserts, delete_group, prune_before_secs).await;
    #[cfg(target_arch = "wasm32")]
    {
        if let Some((generation, key, json)) = capture_messages_snapshot() {
            let _write_guard = messages_write_mutex().lock().await;
            let last_written = LAST_WRITTEN_MESSAGES_GEN.load(Ordering::SeqCst);
            if generation > last_written
                && secure_storage::set_blob(&key, &json).await.is_ok()
            {
                LAST_WRITTEN_MESSAGES_GEN.store(generation, Ordering::SeqCst);
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (&messages_write_mutex, &LAST_WRITTEN_MESSAGES_GEN, &messages_storage_key);
    }
}

fn spawn_persist_messages_change(
    pubkey_hex: String,
    upserts: Vec<DecryptedMarmotMessage>,
    delete_group: Option<String>,
    prune_before_secs: Option<u64>,
) {
    platform_spawn::spawn_detached(async move {
        persist_messages_change(&pubkey_hex, upserts, delete_group, prune_before_secs).await;
    });
}

fn append_decrypted_message(msg: DecryptedMarmotMessage) -> bool {
    let now = timestamp::now_secs();
    if msg.expires_at.is_some_and(|exp| exp <= now) {
        return false;
    }
    let store = MARMOT_MESSAGES.resolve();
    let gid = msg.mls_group_id_hex.clone();
    let mut entry = store.peek_entry(&gid).unwrap_or_default();
    if let Some(existing) = entry.iter_mut().find(|m| m.event_id == msg.event_id) {
        if existing.invalidated != msg.invalidated {
            existing.invalidated = msg.invalidated;
            store.insert_entry(gid, entry);
            bump_marmot_messages_revision();
            return true;
        }
        return false;
    }
    entry.push(msg);
    entry.sort_compact_by_key(|m| (m.created_at, m.event_id.clone()));
    if entry.len() > MAX_MESSAGES_PER_GROUP {
        let excess = entry.len() - MAX_MESSAGES_PER_GROUP;
        entry.drain(0..excess);
    }
    store.insert_entry(gid, entry);
    bump_marmot_messages_revision();
    true
}

/// Remove a single decrypted message locally ("Delete for me") without publishing
/// a retraction event to other members.
pub async fn delete_group_message_local(
    mls_group_id_hex: &str,
    target_event_id: &str,
) -> Result<(), String> {
    let pubkey_hex = active_pubkey_hex()?;
    let store = MARMOT_MESSAGES.resolve();
    if let Some(mut msgs) = store.peek_entry(mls_group_id_hex) {
        let before = msgs.len();
        msgs.retain(|m| m.event_id != target_event_id);
        if msgs.len() != before {
            store.insert_entry(mls_group_id_hex.to_string(), msgs);
            bump_marmot_messages_revision();
            persist_messages_change(&pubkey_hex, Vec::new(), None, None).await;
        }
    }
    Ok(())
}

/// Inspect a peer's published KeyPackages (`kind 30443` / fallback `443`) and
/// summarize device/post-quantum readiness for the composer UI.
pub async fn fetch_peer_kp_status(pubkey_hex: &str) -> Result<MarmotPeerKpStatus, String> {
    let pk = PublicKey::parse(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let events = fetch_peer_key_packages(&client, pk, timestamp::now_secs()).await?;
    let mut has_pq = false;
    let mut has_classical = false;
    for ev in &events {
        for tag in ev.tags.iter() {
            let s = tag.as_slice();
            if s.first().map(String::as_str) == Some("mls_ciphersuite")
                && let Some(cs) = s.get(1).map(|v| v.to_ascii_lowercase())
            {
                if cs.contains("0020") || cs.contains("xwing") {
                    has_pq = true;
                } else if cs.contains("0001") {
                    has_classical = true;
                }
            }
        }
    }
    Ok(MarmotPeerKpStatus {
        pubkey_hex: pk.to_hex(),
        valid_count: events.len(),
        has_post_quantum: has_pq,
        has_classical,
    })
}

/// Remove any messages whose source-epoch disappearing timer (`0x8005` `expires_at`)
/// has elapsed from both reactive UI state and persisted encrypted storage.
pub async fn sweep_expired_messages() -> usize {
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return 0;
    };
    let now = timestamp::now_secs();
    let store = MARMOT_MESSAGES.resolve();
    let snapshot = store.snapshot_entries();
    let mut removed_count = 0usize;
    for (gid, mut msgs) in snapshot {
        let before = msgs.len();
        msgs.retain(|m| !m.expires_at.is_some_and(|exp| exp <= now));
        if msgs.len() != before {
            removed_count += before - msgs.len();
            store.insert_entry(gid, msgs);
        }
    }
    if removed_count > 0 {
        bump_marmot_messages_revision();
        persist_messages_change(&pubkey_hex, Vec::new(), None, Some(now)).await;
    }
    removed_count
}

// ---------------------------------------------------------------------------
// Pending outbound classical kind-444 Welcomes retry queue
// ---------------------------------------------------------------------------

async fn load_pending_outbound_welcomes(pubkey_hex: &str) -> Vec<PendingOutboundWelcome> {
    let key = pending_outbound_welcomes_key(pubkey_hex);
    match secure_storage::lookup_blob(&key).await {
        secure_storage::BlobLookup::Found(json) if !json.is_empty() => {
            serde_json::from_str(&json).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

async fn save_pending_outbound_welcomes(pubkey_hex: &str, items: &[PendingOutboundWelcome]) {
    let key = pending_outbound_welcomes_key(pubkey_hex);
    if let Ok(json) = serde_json::to_string(items) {
        let _ = secure_storage::set_blob(&key, &json).await;
    }
}

async fn persist_pending_outbound_welcome(pubkey_hex: &str, welcome: PendingOutboundWelcome) {
    let _guard = outbound_welcomes_mutex().lock().await;
    let mut list = load_pending_outbound_welcomes(pubkey_hex).await;
    if !list.iter().any(|w| w.id == welcome.id) {
        list.push(welcome);
        if list.len() > 64 {
            let excess = list.len() - 64;
            list.drain(0..excess);
        }
        save_pending_outbound_welcomes(pubkey_hex, &list).await;
    }
}

async fn remove_pending_outbound_welcome(pubkey_hex: &str, id: &str) {
    let _guard = outbound_welcomes_mutex().lock().await;
    let mut list = load_pending_outbound_welcomes(pubkey_hex).await;
    let before = list.len();
    list.retain(|w| w.id != id);
    if list.len() != before {
        save_pending_outbound_welcomes(pubkey_hex, &list).await;
    }
}

async fn flush_pending_outbound_welcomes(session_gen: u64) {
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return;
    };
    let Some(active_signer) = signer::get_signer().map(|s| s.as_nostr_signer()) else {
        return;
    };
    let pending = {
        let _guard = outbound_welcomes_mutex().lock().await;
        load_pending_outbound_welcomes(&pubkey_hex).await
    };
    if pending.is_empty() {
        return;
    }
    let mut resolved_ids: HashSet<String> = HashSet::new();
    let now = timestamp::now_secs();
    for item in pending {
        if !auth_store::session_current(session_gen) {
            break;
        }
        if now.saturating_sub(item.created_at) > 7 * 24 * 60 * 60 {
            resolved_ids.insert(item.id);
            continue;
        }
        let Ok(peer_pk) = PublicKey::parse(&item.invited_pubkey_hex) else {
            resolved_ids.insert(item.id);
            continue;
        };
        if let Ok(wrapped) =
            signer::gift_wrap(&*active_signer, peer_pk, item.welcome_rumor_444.clone()).await
        {
            if !auth_store::session_current(session_gen) {
                break;
            }
            if publish_queue::enqueue_targeted(
                wrapped,
                QueueEventType::Group,
                item.inbox_urls.clone(),
                HashMap::new(),
            )
            .await
            .is_ok()
            {
                resolved_ids.insert(item.id);
            }
        }
    }
    if !resolved_ids.is_empty() {
        let _guard = outbound_welcomes_mutex().lock().await;
        let mut current = load_pending_outbound_welcomes(&pubkey_hex).await;
        let before = current.len();
        current.retain(|w| !resolved_ids.contains(&w.id));
        if current.len() != before {
            save_pending_outbound_welcomes(&pubkey_hex, &current).await;
        }
    }
}

/// Deliver a batch of MDK [`MarmotOutboundWelcome`] entries (`PreWrapped` PQ
/// `kind 442` directly to peer inbox relays; `ClassicalRumor` `kind 444` via
/// `BlueSigner` NIP-59 gift-wrap with durable retry persistence).
async fn deliver_outbound_welcomes(
    mls_group_id_hex: &str,
    welcomes: Vec<MarmotOutboundWelcome>,
    inbox_overrides: &HashMap<String, Vec<String>>,
    session_gen: u64,
) -> Result<usize, String> {
    if welcomes.is_empty() {
        return Ok(0);
    }
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let owner_pk_hex = active_pubkey_hex().ok();
    let now = timestamp::now_secs();
    let mut delivered = 0usize;
    let mut last_err: Option<String> = None;

    for welcome in welcomes {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed during Welcome delivery".to_string());
        }
        let recipient_hex = welcome.recipient_pubkey_hex().to_string();
        let Ok(peer_pk) = PublicKey::parse(&recipient_hex) else {
            continue;
        };
        let inbox_urls = if let Some(cached) = inbox_overrides.get(&recipient_hex) {
            cached.clone()
        } else {
            dms::inbox_relay_urls_for(&client, peer_pk)
                .await
                .into_iter()
                .map(|u| u.to_string())
                .collect()
        };
        if inbox_urls.is_empty() {
            last_err = Some(format!(
                "Recipient {recipient_hex} has no kind-10050 inbox relays"
            ));
            continue;
        }

        match welcome {
            MarmotOutboundWelcome::PreWrapped {
                gift_wrap_event, ..
            } => {
                match publish_queue::enqueue_targeted(
                    gift_wrap_event,
                    QueueEventType::Group,
                    inbox_urls,
                    HashMap::new(),
                )
                .await
                {
                    Ok(_) => delivered += 1,
                    Err(e) => {
                        log::warn!("Failed enqueueing PQ kind-442 Welcome: {e}");
                        last_err = Some(e);
                    }
                }
            }
            MarmotOutboundWelcome::ClassicalRumor {
                rumor_444,
                local_id_hex,
                ..
            } => {
                let pending_id = rumor_444
                    .id
                    .map(|id| id.to_hex())
                    .unwrap_or_else(|| format!("{mls_group_id_hex}:{local_id_hex}:{now}"));
                if let Some(ref owner_pk) = owner_pk_hex {
                    persist_pending_outbound_welcome(
                        owner_pk,
                        PendingOutboundWelcome {
                            id: pending_id.clone(),
                            mls_group_id_hex: mls_group_id_hex.to_string(),
                            invited_pubkey_hex: recipient_hex.clone(),
                            inbox_urls: inbox_urls.clone(),
                            welcome_rumor_444: rumor_444.clone(),
                            created_at: now,
                        },
                    )
                    .await;
                }
                let Some(active_signer) = signer::get_signer().map(|s| s.as_nostr_signer()) else {
                    last_err = Some("No active signer available to seal Welcome".to_string());
                    continue;
                };
                match signer::gift_wrap(&*active_signer, peer_pk, rumor_444).await {
                    Ok(wrapped) => {
                        match publish_queue::enqueue_targeted(
                            wrapped,
                            QueueEventType::Group,
                            inbox_urls,
                            HashMap::new(),
                        )
                        .await
                        {
                            Ok(_) => {
                                delivered += 1;
                                if let Some(ref owner_pk) = owner_pk_hex {
                                    remove_pending_outbound_welcome(owner_pk, &pending_id).await;
                                }
                            }
                            Err(e) => {
                                log::warn!("Failed enqueueing classical Welcome {pending_id}: {e}");
                                last_err = Some(e);
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("Failed NIP-59 gift-wrapping Welcome: {e}");
                        log::warn!("{msg}");
                        last_err = Some(msg);
                    }
                }
            }
        }
    }

    if delivered == 0
        && let Some(err) = last_err
    {
        return Err(err);
    }
    Ok(delivered)
}

// ---------------------------------------------------------------------------
// Drained MDK side-effect applier + convergence timers
// ---------------------------------------------------------------------------

async fn apply_drained_effects(
    pubkey_hex: &str,
    effects: MarmotDrainedEffects,
    notify_live: bool,
    session_gen: u64,
) {
    if !auth_store::session_current(session_gen) {
        return;
    }

    let mut changed_messages: Vec<DecryptedMarmotMessage> = Vec::new();

    // 1. Apply fork-selection invalidations on application messages and system rows.
    if !effects.app_invalidations.is_empty() || !effects.system_invalidations.is_empty() {
        let store = MARMOT_MESSAGES.resolve();
        let mut dirty_gids: HashSet<String> = HashSet::new();
        for inv in &effects.app_invalidations {
            dirty_gids.insert(inv.mls_group_id_hex.clone());
        }
        for inv in &effects.system_invalidations {
            dirty_gids.insert(inv.mls_group_id_hex.clone());
        }
        for gid in dirty_gids {
            if let Some(mut msgs) = store.peek_entry(&gid) {
                let mut modified = false;
                for m in &mut msgs {
                    if effects.app_invalidations.iter().any(|inv| {
                        inv.mls_group_id_hex == gid && inv.outer_event_id_hex == m.outer_event_id
                    }) && !m.invalidated
                    {
                        m.invalidated = true;
                        modified = true;
                        changed_messages.push(m.clone());
                    }
                    if let Some(ref commit_id) = m.origin_commit_id
                        && let Some(sys_inv) = effects.system_invalidations.iter().rev().find(|s| {
                            s.mls_group_id_hex == gid && s.commit_id_hex == *commit_id
                        })
                    {
                        let should_be_invalidated = !sys_inv.restored;
                        if m.invalidated != should_be_invalidated {
                            m.invalidated = should_be_invalidated;
                            modified = true;
                            changed_messages.push(m.clone());
                        }
                    }
                }
                if modified {
                    store.insert_entry(gid, msgs);
                    bump_marmot_messages_revision();
                }
            }
        }
    }

    // 2. Append decrypted application messages & synthesized kind-1210 system rows.
    if !effects.messages.is_empty() {
        let active_gid = ACTIVE_MLS_GROUP.peek().clone();
        let mut active_groups_touched: HashSet<String> = HashSet::new();
        let mut notify_chat_gid: Option<String> = None;
        let mut should_notify_calendar = false;
        let marmot_feed_on = dms::is_feed_enabled_peek(ChatFeedType::Marmot);

        for msg in effects.messages {
            let gid = msg.mls_group_id_hex.clone();
            let is_inbound = !pubkey_hex.is_empty()
                && !msg.sender_pubkey_hex.eq_ignore_ascii_case(pubkey_hex);
            let is_notifiable_chat = matches!(
                msg.kind,
                KIND_INNER_CHAT_RUMOR | KIND_INNER_THREAD_REPLY | KIND_INNER_POLL
            );
            let is_calendar = matches!(
                msg.kind,
                nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT
                    | nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT
            );
            let mentions_us = msg.tags.iter().any(|t| {
                t.first().map(String::as_str) == Some("p")
                    && t.get(1)
                        .is_some_and(|v| v.eq_ignore_ascii_case(pubkey_hex))
            });
            if let Ok(mut seen) = seen_events_lock().lock() {
                seen.insert(msg.event_id.clone());
                if !msg.outer_event_id.is_empty() {
                    seen.insert(msg.outer_event_id.clone());
                }
            }
            if append_decrypted_message(msg.clone()) {
                changed_messages.push(msg);
                if active_gid.as_deref() == Some(gid.as_str()) {
                    active_groups_touched.insert(gid);
                } else if notify_live && is_inbound && marmot_feed_on {
                    let room_key = dms::mls_read_key(&gid);
                    let archived = dms::is_room_archived_peek(&room_key);
                    let mode = dms::room_notification_mode_peek(&room_key);
                    let allow_alert = !archived
                        && match mode {
                            ChatNotificationMode::All => true,
                            ChatNotificationMode::MentionsOnly => mentions_us,
                            ChatNotificationMode::Muted => false,
                        };
                    if allow_alert {
                        if is_calendar {
                            should_notify_calendar = true;
                        } else if is_notifiable_chat {
                            notify_chat_gid = Some(gid);
                        }
                    }
                }
            }
        }

        for gid in active_groups_touched {
            dms::mark_mls_group_read(&gid);
        }

        if should_notify_calendar {
            let now_ts = timestamp::now_secs();
            crate::stores::ui::notifications::dispatch_category_os_alert(
                nostrblue_protocol::notification_policy::AlertCategory::Calendar,
                os_notify::NotifyKind::Calendar,
                &format!("mls-cal-{now_ts}"),
                None,
                Some("mls-calendar"),
                now_ts,
                None,
                "New private group event",
                "An event was scheduled in an encrypted MLS group",
                Some("/marmot"),
                false,
                true,
                false,
            );
        }
        if let Some(target_gid) = notify_chat_gid {
            let now_ts = timestamp::now_secs();
            let route = format!("/marmot/{target_gid}");
            crate::stores::ui::notifications::dispatch_category_os_alert(
                nostrblue_protocol::notification_policy::AlertCategory::DirectMessage,
                os_notify::NotifyKind::DirectMessage,
                &format!("mls-dm-{now_ts}"),
                None,
                Some(&target_gid),
                now_ts,
                None,
                "New encrypted group message",
                "You received a message in an encrypted group",
                Some(&route),
                false,
                true,
                false,
            );
        }
    }

    if !changed_messages.is_empty() {
        spawn_persist_messages_change(pubkey_hex.to_string(), changed_messages, None, None);
    }

    // 3. Dispatch MDK auto-proposals (e.g., re-proposed SelfRemove).
    for prop in effects.auto_proposals {
        let mut relays = prop.group_relays;
        if relays.is_empty() {
            relays = fallback_group_relays();
        }
        let _ = publish_queue::enqueue_targeted(
            prop.proposal_event,
            QueueEventType::Group,
            relays,
            HashMap::new(),
        )
        .await;
    }

    // 4. Dispatch MDK auto-publishes (SelfRemove auto-commits, Disband, StepDown) in background.
    for ap in effects.auto_publishes {
        let pk = pubkey_hex.to_string();
        platform_spawn::spawn_forever_catch_unwind("marmot_auto_publish", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let gid = ap.mls_group_id_hex.clone();
            let lock = group_commit_lock(&gid);
            let _guard = lock.lock().await;
            if !auth_store::session_current(session_gen) {
                return;
            }
            let mut relays = ap.group_relays;
            if relays.is_empty() {
                relays = fallback_group_relays();
            }
            let event_id = ap.commit_event.id.to_hex();
            let accepted =
                nostr_client::send_presigned_event_confirmed(ap.commit_event, relays)
                    .await
                    .is_ok_and(|r| r.is_success());
            if !auth_store::session_current(session_gen) {
                return;
            }
            if accepted {
                if let Ok(mut seen) = seen_events_lock().lock() {
                    seen.insert(event_id);
                }
                if let Ok(MarmotWorkerResponse::GroupMutation(res)) =
                    call_marmot_engine(MarmotWorkerRequest::ConfirmPublished {
                        mls_group_id_hex: gid.clone(),
                        pending_ref: ap.pending_ref,
                    })
                    .await
                {
                    let _ = commit_partition_ops(&pk, &res.partition_ops).await;
                    refresh_group_signal(res.groups);
                    if !ap.welcomes.is_empty() {
                        let _ = deliver_outbound_welcomes(
                            &gid,
                            ap.welcomes,
                            &HashMap::new(),
                            session_gen,
                        )
                        .await;
                    }
                    Box::pin(apply_drained_effects(&pk, res.effects, false, session_gen)).await;
                }
            } else if let Ok(MarmotWorkerResponse::Mutation(res)) =
                call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                    mls_group_id_hex: gid,
                    pending_ref: ap.pending_ref,
                })
                .await
            {
                let _ = commit_partition_ops(&pk, &res.partition_ops).await;
                if let Some(groups) = res.groups {
                    refresh_group_signal(groups);
                }
            }
        });
    }

    // 5. Arm per-group convergence timers for groups with buffered/forked state.
    for gid in effects.pending_convergence_groups {
        arm_convergence_timer(pubkey_hex.to_string(), gid, session_gen);
    }

    // 6. On fresh Welcome join, rotate KeyPackages & kick off post-join sync.
    if !effects.joined_group_ids.is_empty() {
        let joined_ids = effects.joined_group_ids;
        platform_spawn::spawn_forever_catch_unwind("marmot_post_join_sync", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            if let Err(e) = publish_key_package().await {
                log::warn!("Post-Welcome KeyPackage rotation failed: {e}");
            }
            let _ = sync_group_messages().await;
            for joined_gid in joined_ids {
                let mut jitter_byte = [0u8; 1];
                let _ = getrandom::getrandom(&mut jitter_byte);
                let delay_secs = 10u64 + u64::from(jitter_byte[0] % 21);
                crate::platform::timer::sleep(Duration::from_secs(delay_secs)).await;
                if !auth_store::session_current(session_gen) {
                    return;
                }
                let still_active = MARMOT_GROUPS.peek().iter().any(|g| {
                    g.mls_group_id_hex == joined_gid
                        && g.lifecycle == GroupLifecycle::Active
                        && !g.is_removed
                });
                if still_active {
                    let _ = rotate_group_keys(&joined_gid).await;
                }
            }
        });
    }
}

fn arm_convergence_timer(pubkey_hex: String, mls_group_id_hex: String, session_gen: u64) {
    let newly_armed = armed_convergence_timers_lock()
        .lock()
        .map(|mut set| set.insert(mls_group_id_hex.clone()))
        .unwrap_or(false);
    if !newly_armed {
        return;
    }
    platform_spawn::spawn_forever_catch_unwind("marmot_convergence_timer", async move {
        loop {
            if !auth_store::session_current(session_gen) {
                break;
            }
            let delay_ms = match call_marmot_engine(MarmotWorkerRequest::PrepareConvergenceDelay {
                mls_group_id_hex: mls_group_id_hex.clone(),
            })
            .await
            {
                Ok(MarmotWorkerResponse::ConvergenceDelay {
                    delay_ms,
                    partition_ops,
                }) => {
                    let _ = commit_partition_ops(&pubkey_hex, &partition_ops).await;
                    delay_ms
                }
                _ => None,
            };
            let Some(wait_ms) = delay_ms else {
                break;
            };
            let clamped = wait_ms.clamp(25, 30_000);
            crate::platform::timer::sleep(Duration::from_millis(clamped)).await;
            if !auth_store::session_current(session_gen) {
                break;
            }
            let lock = group_commit_lock(&mls_group_id_hex);
            let _guard = lock.lock().await;
            if !auth_store::session_current(session_gen) {
                break;
            }
            let Ok(MarmotWorkerResponse::Convergence(conv)) =
                call_marmot_engine(MarmotWorkerRequest::AdvanceConvergence {
                    mls_group_id_hex: Some(mls_group_id_hex.clone()),
                })
                .await
            else {
                break;
            };
            let _ = commit_partition_ops(&pubkey_hex, &conv.partition_ops).await;
            refresh_group_signal(conv.groups);
            apply_drained_effects(&pubkey_hex, conv.effects, true, session_gen).await;

            for rel in conv.releases {
                dispatch_convergence_release(&pubkey_hex, &mls_group_id_hex, rel, session_gen)
                    .await;
            }

            if conv.next_cutoff_delay_ms.is_none() {
                break;
            }
        }
        if let Ok(mut set) = armed_convergence_timers_lock().lock() {
            set.remove(&mls_group_id_hex);
        }
    });
}

async fn dispatch_convergence_release(
    pubkey_hex: &str,
    mls_group_id_hex: &str,
    release: MarmotConvergenceRelease,
    session_gen: u64,
) {
    match release {
        MarmotConvergenceRelease::ApplicationMessage {
            outer_event,
            local_msg,
            mut group_relays,
            queued_intent_id_hex,
        } => {
            if group_relays.is_empty() {
                group_relays = fallback_group_relays();
            }
            let eid = outer_event.id.to_hex();
            if let Ok(mut seen) = seen_events_lock().lock() {
                seen.insert(eid);
                seen.insert(local_msg.event_id.clone());
            }
            let ok = publish_queue::enqueue_targeted(
                outer_event,
                QueueEventType::Group,
                group_relays,
                HashMap::new(),
            )
            .await
            .is_ok();
            if let Some(intent_id) = queued_intent_id_hex {
                let req = if ok {
                    MarmotWorkerRequest::ConfirmQueuedOutboundIntent {
                        intent_id_hex: intent_id,
                    }
                } else {
                    MarmotWorkerRequest::RetryQueuedOutboundIntent {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        intent_id_hex: intent_id,
                    }
                };
                if let Ok(MarmotWorkerResponse::Mutation(m)) = call_marmot_engine(req).await {
                    let _ = commit_partition_ops(pubkey_hex, &m.partition_ops).await;
                }
            }
        }
        MarmotConvergenceRelease::Proposal {
            proposal_event,
            mut group_relays,
            queued_intent_id_hex,
        } => {
            if group_relays.is_empty() {
                group_relays = fallback_group_relays();
            }
            let ok = publish_queue::enqueue_targeted(
                proposal_event,
                QueueEventType::Group,
                group_relays,
                HashMap::new(),
            )
            .await
            .is_ok();
            if let Some(intent_id) = queued_intent_id_hex {
                let req = if ok {
                    MarmotWorkerRequest::ConfirmQueuedOutboundIntent {
                        intent_id_hex: intent_id,
                    }
                } else {
                    MarmotWorkerRequest::RetryQueuedOutboundIntent {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        intent_id_hex: intent_id,
                    }
                };
                if let Ok(MarmotWorkerResponse::Mutation(m)) = call_marmot_engine(req).await {
                    let _ = commit_partition_ops(pubkey_hex, &m.partition_ops).await;
                }
            }
        }
        MarmotConvergenceRelease::GroupEvolution {
            commit_event,
            pending_ref,
            welcomes,
            mut group_relays,
        } => {
            if group_relays.is_empty() {
                group_relays = fallback_group_relays();
            }
            let cid = commit_event.id.to_hex();
            let accepted =
                nostr_client::send_presigned_event_confirmed(commit_event, group_relays)
                    .await
                    .is_ok_and(|r| r.is_success());
            if !auth_store::session_current(session_gen) {
                return;
            }
            if accepted {
                if let Ok(mut seen) = seen_events_lock().lock() {
                    seen.insert(cid);
                }
                if let Ok(MarmotWorkerResponse::GroupMutation(res)) =
                    call_marmot_engine(MarmotWorkerRequest::ConfirmPublished {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        pending_ref,
                    })
                    .await
                {
                    let _ = commit_partition_ops(pubkey_hex, &res.partition_ops).await;
                    refresh_group_signal(res.groups);
                    if !welcomes.is_empty() {
                        let _ = deliver_outbound_welcomes(
                            mls_group_id_hex,
                            welcomes,
                            &HashMap::new(),
                            session_gen,
                        )
                        .await;
                    }
                    Box::pin(apply_drained_effects(
                        pubkey_hex,
                        res.effects,
                        false,
                        session_gen,
                    ))
                    .await;
                }
            } else if let Ok(MarmotWorkerResponse::Mutation(res)) =
                call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    pending_ref,
                })
                .await
            {
                let _ = commit_partition_ops(pubkey_hex, &res.partition_ops).await;
                if let Some(groups) = res.groups {
                    refresh_group_signal(groups);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Two-phase initialization + legacy v2 archival
// ---------------------------------------------------------------------------

/// Async initialization: hydrates the signed-in account's MDK engine from
/// dirty-partition encrypted storage, performs the one-time `kind 450` / `490`
/// account identity proof handshake via `BlueSigner` when first setting up a
/// device, archives any legacy pre-MDK v2 snapshot, and loads decrypted history.
pub async fn ensure_initialized_async() -> Result<(), String> {
    let pubkey_hex = active_pubkey_hex()?;
    let already_loaded = {
        let engine_matches = is_engine_loaded_for(&pubkey_hex);
        let pubkey_matches = loaded_pubkey_lock()
            .lock()
            .ok()
            .and_then(|l| l.as_ref().map(|p| p.eq_ignore_ascii_case(&pubkey_hex)))
            .unwrap_or(false);
        engine_matches && pubkey_matches
    };
    if already_loaded {
        return Ok(());
    }

    let _init_guard = init_mutex().lock().await;
    // Re-check after acquiring INIT_MUTEX so concurrent callers do not double-init.
    if is_engine_loaded_for(&pubkey_hex)
        && loaded_pubkey_lock()
            .lock()
            .ok()
            .and_then(|l| l.as_ref().map(|p| p.eq_ignore_ascii_case(&pubkey_hex)))
            .unwrap_or(false)
    {
        return Ok(());
    }

    let session_gen = auth_store::session_generation();
    let (loaded, restored_messages) = load_account_partitions_and_messages(&pubkey_hex).await?;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }

    // One-time safe archival of legacy pre-MDK `marmot_mls_state_<pk>` snapshot.
    if loaded.account_b64.is_none() {
        let legacy_key = legacy_v2_state_key(&pubkey_hex);
        if let secure_storage::BlobLookup::Found(legacy_blob) =
            secure_storage::lookup_blob(&legacy_key).await
            && !legacy_blob.is_empty()
        {
            let archive_key = archived_legacy_v2_state_key(&pubkey_hex);
            if secure_storage::set_blob(&archive_key, &legacy_blob)
                .await
                .is_ok()
            {
                let _ = secure_storage::delete_blob(&legacy_key).await;
                log::info!(
                    "Archived legacy pre-MDK Marmot keystore to {archive_key}; device will initialize fresh MDK PQ+classical state"
                );
            }
        }
    }

    let now = timestamp::now_secs();
    let mut init_res = match call_marmot_engine(MarmotWorkerRequest::Init {
        pubkey_hex: pubkey_hex.clone(),
        loaded,
        now_secs: now,
    })
    .await?
    {
        MarmotWorkerResponse::Init(res) => *res,
        _ => return Err("Unexpected response from Marmot Init".to_string()),
    };

    if !auth_store::session_current(session_gen) {
        return Ok(());
    }

    commit_partition_ops(&pubkey_hex, &init_res.partition_ops).await?;

    // Phase 2: if account identity proofs (`kind 450` / `kind 490`) need signing,
    // sign every missing proof event via `BlueSigner` and complete MDK Engine build.
    if !init_res.ready && !init_res.needs_proofs.is_empty() {
        let active_signer = signer::get_signer()
            .ok_or_else(|| "No active signer available to authorize Marmot MLS leaf keys".to_string())?
            .as_nostr_signer();
        let mut signed_events = Vec::with_capacity(init_res.needs_proofs.len());
        for unsigned in init_res.needs_proofs {
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed during MLS proof signing".to_string());
            }
            let signed = active_signer
                .sign_event(unsigned)
                .await
                .map_err(|e| format!("Failed signing Marmot account identity proof: {e}"))?;
            signed_events.push(signed);
        }
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed during MLS proof signing".to_string());
        }
        init_res = match call_marmot_engine(MarmotWorkerRequest::SupplySignedProofs {
            signed_events,
            proof_created_at: init_res.proof_created_at,
        })
        .await?
        {
            MarmotWorkerResponse::Init(res) => *res,
            _ => return Err("Unexpected response from Marmot SupplySignedProofs".to_string()),
        };
        if !auth_store::session_current(session_gen) {
            return Ok(());
        }
        commit_partition_ops(&pubkey_hex, &init_res.partition_ops).await?;
        if !init_res.ready {
            return Err("MDK engine failed to finalize after supplying identity proofs".to_string());
        }
    }

    refresh_group_signal(init_res.groups);
    refresh_pending_welcomes_signal(init_res.pending_welcomes);
    if let Ok(mut handled) = handled_welcomes_lock().lock() {
        handled.clear();
        for id in init_res.handled_welcome_ids {
            handled.insert(id);
        }
    }
    *MARMOT_KEY_PACKAGE_REF.write() = init_res
        .active_kp_ref_hex
        .or_else(|| secure_storage::get_secret(&kp_ref_storage_key(&pubkey_hex)));
    if let Ok(mut loaded_pk) = loaded_pubkey_lock().lock() {
        *loaded_pk = Some(pubkey_hex.clone());
    }

    // Hydrate non-expired restored messages into MARMOT_MESSAGES.
    if !restored_messages.is_empty() {
        let store = MARMOT_MESSAGES.resolve();
        let mut seen_guard = seen_events_lock().lock().ok();
        let mut pruned_any = false;
        for (gid, msgs) in restored_messages {
            let mut entry = store.peek_entry(&gid).unwrap_or_default();
            for msg in msgs {
                if msg.expires_at.is_some_and(|exp| exp <= now) {
                    pruned_any = true;
                    continue;
                }
                if let Some(ref mut seen) = seen_guard {
                    seen.insert(msg.event_id.clone());
                    if !msg.outer_event_id.is_empty() {
                        seen.insert(msg.outer_event_id.clone());
                    }
                }
                if !entry.iter().any(|existing| existing.event_id == msg.event_id) {
                    entry.push(msg);
                }
            }
            entry.sort_compact_by_key(|m| (m.created_at, m.event_id.clone()));
            if entry.len() > MAX_MESSAGES_PER_GROUP {
                let excess = entry.len() - MAX_MESSAGES_PER_GROUP;
                entry.drain(0..excess);
            }
            store.insert_entry(gid, entry);
        }
        bump_marmot_messages_revision();
        if pruned_any {
            spawn_persist_messages_change(pubkey_hex.clone(), Vec::new(), None, Some(now));
        }
    }

    apply_drained_effects(&pubkey_hex, init_res.effects, false, session_gen).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// KeyPackage publishing (`[0x0020, 0x0001]` kind 30443)
// ---------------------------------------------------------------------------

/// Generate and publish fresh current-profile kind-`30443` Marmot KeyPackages
/// for BOTH operated ciphersuites (`0x0020` post-quantum + `0x0001` classical)
/// under distinct deterministic `d`-slots to NIP-65 write relays.
pub async fn publish_key_package() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let write_relays = fallback_group_relays();
    let now = timestamp::now_secs();

    let (packages, partition_ops) = match call_marmot_engine(
        MarmotWorkerRequest::GenerateKeyPackages {
            ciphersuite: None,
            now_secs: now,
        },
    )
    .await?
    {
        MarmotWorkerResponse::KeyPackages {
            packages,
            partition_ops,
        } => (packages, partition_ops),
        _ => return Err("Unexpected response from Marmot GenerateKeyPackages".to_string()),
    };

    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    // Persist private KeyPackage bundles BEFORE publishing public kind-30443 events
    // so an immediate Welcome from a peer can always be joined.
    commit_partition_ops(&pubkey_hex, &partition_ops).await?;

    let mut primary_ref_hex: Option<String> = None;
    for staged in packages {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let kp_ref = staged.kp_ref_hex.clone();
        let builder = staged.into_event_builder()?;
        let signed = publish_queue::signing::sign_event_builder(builder).await?;
        publish_queue::enqueue_targeted(
            signed,
            QueueEventType::Group,
            write_relays.clone(),
            HashMap::new(),
        )
        .await?;
        if primary_ref_hex.is_none() {
            primary_ref_hex = Some(kp_ref);
        }
    }

    let kp_ref_hex =
        primary_ref_hex.ok_or_else(|| "No KeyPackages were generated".to_string())?;
    let _ = secure_storage::set_secret(&kp_ref_storage_key(&pubkey_hex), &kp_ref_hex);
    *MARMOT_KEY_PACKAGE_REF.write() = Some(kp_ref_hex.clone());
    Ok(kp_ref_hex)
}

// ---------------------------------------------------------------------------
// Group creation & member invitation
// ---------------------------------------------------------------------------

/// Create a new Marmot MLS group with explicit relays, co-admins, optional
/// founding invitees (`npub`/hex list), ciphersuite (`0x0020`/`0x0001`), and
/// disappearing-message retention timer (`0x8005`).
#[allow(clippy::too_many_arguments)]
pub async fn create_group_with_options(
    name: String,
    description: String,
    relays: Vec<String>,
    extra_admins: Vec<String>,
    founding_peers: Vec<String>,
    ciphersuite: Option<u16>,
    retention_secs: Option<u64>,
) -> Result<MarmotGroupSummary, String> {
    let trimmed = name.trim().to_string();
    if trimmed.is_empty() && founding_peers.is_empty() {
        return Err("Group name cannot be empty".to_string());
    }
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let now = timestamp::now_secs();

    let mut founding_member_kps: Vec<Event> = Vec::new();
    let mut inbox_cache: HashMap<String, Vec<String>> = HashMap::new();
    if !founding_peers.is_empty() {
        let client =
            nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
        for peer_input in founding_peers {
            let peer_pk = PublicKey::parse(peer_input.trim())
                .map_err(|e| format!("Invalid peer npub/hex `{peer_input}`: {e}"))?;
            let peer_hex = peer_pk.to_hex();
            let inbox_urls: Vec<String> = dms::inbox_relay_urls_for(&client, peer_pk)
                .await
                .into_iter()
                .map(|u| u.to_string())
                .collect();
            if inbox_urls.is_empty() {
                return Err(format!(
                    "Peer {peer_hex} has no NIP-17 inbox relays (kind 10050) configured"
                ));
            }
            inbox_cache.insert(peer_hex, inbox_urls);
            let kps = fetch_peer_key_packages(&client, peer_pk, now).await?;
            founding_member_kps.extend(kps);
        }
    }

    let group_relays = if relays.is_empty() {
        fallback_group_relays()
    } else {
        relays
    };

    let blossom_endpoints = crate::stores::blossom_store::get_servers();
    let res = match call_marmot_engine(MarmotWorkerRequest::CreateGroup {
        name: trimmed,
        description: description.trim().to_string(),
        relays: group_relays,
        extra_admins,
        founding_member_kps,
        ciphersuite,
        retention_secs,
        blossom_endpoints,
        now_secs: now,
    })
    .await?
    {
        MarmotWorkerResponse::GroupMutation(r) => *r,
        _ => return Err("Unexpected response from Marmot CreateGroup".to_string()),
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    refresh_group_signal(res.groups);
    apply_drained_effects(&pubkey_hex, res.effects, false, session_gen).await;

    if !res.welcomes.is_empty() {
        deliver_outbound_welcomes(
            &res.summary.mls_group_id_hex,
            res.welcomes,
            &inbox_cache,
            session_gen,
        )
        .await?;
    }

    Ok(res.summary)
}

async fn resolve_peer_key_package_relays(
    client: &nostr_sdk::client::Client,
    peer_pk: PublicKey,
) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    let filter = Filter::new()
        .author(peer_pk)
        .kinds([Kind::RelayList, Kind::Custom(LEGACY_KP_RELAY_LIST_KIND)])
        .limit(4);

    let mut relay_list_events: Vec<Event> = client
        .database()
        .query(filter.clone())
        .await
        .map(|es| es.into_iter().collect())
        .unwrap_or_default();

    if let Ok(fetched) =
        relay::nip65::fetch_events_from_indexers(client, filter, Duration::from_secs(5)).await
    {
        relay_list_events.extend(fetched);
    }

    if let Some(newest_10002) = relay_list_events
        .iter()
        .filter(|e| e.kind == Kind::RelayList)
        .max_by_key(|e| e.created_at)
    {
        for tag in newest_10002.tags.iter() {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) == Some("r") {
                let marker = slice.get(2).map(String::as_str);
                if matches!(marker, None | Some("write"))
                    && let Some(u) = slice.get(1)
                    && !u.is_empty()
                    && !urls.contains(u)
                {
                    urls.push(u.clone());
                }
            }
        }
    }

    if let Some(newest_10051) = relay_list_events
        .iter()
        .filter(|e| e.kind.as_u16() == LEGACY_KP_RELAY_LIST_KIND)
        .max_by_key(|e| e.created_at)
    {
        for tag in newest_10051.tags.iter() {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) == Some("relay")
                && let Some(u) = slice.get(1)
                && !u.is_empty()
                && !urls.contains(u)
            {
                urls.push(u.clone());
            }
        }
    }

    urls
}

async fn fetch_peer_key_packages(
    client: &nostr_sdk::client::Client,
    peer_pk: PublicKey,
    now: u64,
) -> Result<Vec<Event>, String> {
    let kp_filter = Filter::new()
        .author(peer_pk)
        .kinds([
            Kind::Custom(KIND_KEY_PACKAGE),
            Kind::Custom(KIND_LEGACY_KEY_PACKAGE),
        ])
        .limit(20);
    let peer_kp_relays = resolve_peer_key_package_relays(client, peer_pk).await;
    let mut kp_events: Vec<Event> = Vec::new();
    if !peer_kp_relays.is_empty() {
        let filtered_kp_relays: Vec<String> = peer_kp_relays
            .into_iter()
            .filter(|u| !relay::is_relay_blocked(u))
            .collect();
        if !filtered_kp_relays.is_empty() {
            let eph_guard =
                relay::coverage::connect_ephemeral_relays_guarded(client, &filtered_kp_relays)
                    .await;
            if !eph_guard.connected.is_empty()
                && let Ok(targeted) = relay::connection::fetch_events_from_relays(
                    client,
                    kp_filter.clone(),
                    eph_guard.connected.clone(),
                    Duration::from_secs(8),
                )
                .await
            {
                kp_events.extend(targeted);
            }
        }
    }
    if kp_events.is_empty()
        && let Ok(pool_events) =
            nostr_client::fetch(kp_filter, nostr_client::FetchProfile::Std).await
    {
        kp_events.extend(pool_events);
    }

    let mut seen_ids = HashSet::new();
    kp_events.retain(|e| {
        seen_ids.insert(e.id)
            && now.saturating_sub(e.created_at.as_secs()) <= KEY_PACKAGE_MAX_AGE_SECS
    });
    kp_events.sort_compact_by(|a, b| {
        let a_modern = a.kind.as_u16() == KIND_KEY_PACKAGE;
        let b_modern = b.kind.as_u16() == KIND_KEY_PACKAGE;
        b_modern
            .cmp(&a_modern)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    if kp_events.is_empty() {
        return Err(
            "Peer has not published a fresh Marmot MLS KeyPackage (kind 30443) yet".to_string(),
        );
    }
    Ok(kp_events)
}

/// Invite a peer to an existing Marmot MLS group (publish-before-apply Commit,
/// followed by PQ `442` or classical `444` Welcome delivery to `kind 10050`).
pub async fn invite_member(mls_group_id_hex: &str, peer_input: &str) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let peer_pk = PublicKey::parse(peer_input.trim())
        .map_err(|e| format!("Invalid peer npub or hex pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;

    let inbox_urls: Vec<String> = dms::inbox_relay_urls_for(&client, peer_pk)
        .await
        .into_iter()
        .map(|u| u.to_string())
        .collect();
    if inbox_urls.is_empty() {
        return Err(
            "Peer has no NIP-17 inbox relays (kind 10050) configured, so their MLS Welcome cannot be delivered privately."
                .to_string(),
        );
    }

    let now = timestamp::now_secs();
    let kp_events = fetch_peer_key_packages(&client, peer_pk, now).await?;

    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed during MLS invite".to_string());
    }

    let (bundle, mut commit_relays, stage_ops, stage_effects) = match call_marmot_engine(
        MarmotWorkerRequest::StageAddMember {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            candidates: kp_events,
            initial_admins: Vec::new(),
            now_secs: now,
        },
    )
    .await?
    {
        MarmotWorkerResponse::StagedAddMember {
            bundle,
            group_relays,
            partition_ops,
            effects,
        } => (*bundle, group_relays, partition_ops, effects),
        _ => return Err("Unexpected response from Marmot StageAddMember".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &stage_ops).await?;
    apply_drained_effects(&pubkey_hex, stage_effects, false, session_gen).await;

    if commit_relays.is_empty() {
        commit_relays = fallback_group_relays();
    }

    let pending_ref = bundle.pending_ref;
    let commit_id_hex = bundle.commit_event_445.id.to_hex();
    let publish_res =
        nostr_client::send_presigned_event_confirmed(bundle.commit_event_445, commit_relays).await;

    if !auth_store::session_current(session_gen)
        || !publish_res.as_ref().is_ok_and(|r| r.is_success())
    {
        if let Ok(MarmotWorkerResponse::Mutation(m)) =
            call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                mls_group_id_hex: mls_group_id_hex.to_string(),
                pending_ref,
            })
            .await
        {
            let _ = commit_partition_ops(&pubkey_hex, &m.partition_ops).await;
            if let Some(groups) = m.groups {
                refresh_group_signal(groups);
            }
        }
        let detail = match publish_res {
            Err(e) => e,
            Ok(r) => format!(
                "No group relay accepted the MLS Commit ({} failed)",
                r.failed_relays.len()
            ),
        };
        return Err(format!("Invite aborted before epoch advance: {detail}"));
    }

    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.insert(commit_id_hex);
    }
    let commit_res = match call_marmot_engine(MarmotWorkerRequest::ConfirmPublished {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        pending_ref,
    })
    .await?
    {
        MarmotWorkerResponse::GroupMutation(r) => *r,
        _ => return Err("Unexpected response from Marmot ConfirmPublished".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &commit_res.partition_ops).await?;
    refresh_group_signal(commit_res.groups);
    apply_drained_effects(&pubkey_hex, commit_res.effects, false, session_gen).await;
    drop(_commit_guard);

    let mut inbox_cache = HashMap::new();
    inbox_cache.insert(bundle.invited_pubkey_hex.clone(), inbox_urls);
    deliver_outbound_welcomes(mls_group_id_hex, bundle.welcomes, &inbox_cache, session_gen).await?;

    Ok(bundle.invited_pubkey_hex)
}

// ---------------------------------------------------------------------------
// Application messages, encrypted media, and 0x8002 encrypted group avatars
// ---------------------------------------------------------------------------

/// Encrypt and publish an inner application event (`kind 9`/`7`/`5`/`1009`/
/// `1111`/`1068`/`1018`/`1984`/`1985`/`4891`) to a Marmot MLS group.
pub async fn send_app_event(
    mls_group_id_hex: &str,
    inner_kind: u16,
    content: &str,
    tags: Vec<Vec<String>>,
) -> Result<DecryptedMarmotMessage, String> {
    send_app_event_pinned(mls_group_id_hex, inner_kind, content, tags, None, None, None).await
}

async fn send_app_event_pinned(
    mls_group_id_hex: &str,
    inner_kind: u16,
    content: &str,
    tags: Vec<Vec<String>>,
    expected_epoch: Option<u64>,
    expected_epoch_identity_hex: Option<String>,
    only_to_members: Option<Vec<String>>,
) -> Result<DecryptedMarmotMessage, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    let now = timestamp::now_secs();
    let enc = match call_marmot_engine(MarmotWorkerRequest::EncryptGroupAppEvent {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        inner_kind,
        content: content.to_string(),
        tags,
        now_secs: now,
        expected_epoch,
        expected_epoch_identity_hex,
        only_to_members,
    })
    .await?
    {
        MarmotWorkerResponse::EncryptedApp(e) => *e,
        _ => return Err("Unexpected response from Marmot EncryptGroupAppEvent".to_string()),
    };

    commit_partition_ops(&pubkey_hex, &enc.partition_ops).await?;
    apply_drained_effects(&pubkey_hex, enc.effects, false, session_gen).await;
    drop(_commit_guard);

    let mut group_relays = enc.group_relays;
    if group_relays.is_empty() {
        group_relays = fallback_group_relays();
    }

    if let (Some(outer_event), Some(local_msg)) = (enc.outer_event, enc.local_msg) {
        if let Ok(mut seen) = seen_events_lock().lock() {
            seen.insert(outer_event.id.to_hex());
            seen.insert(local_msg.event_id.clone());
        }
        append_decrypted_message(local_msg.clone());
        persist_messages_change(&pubkey_hex, vec![local_msg.clone()], None, None).await;
        publish_queue::enqueue_targeted(
            outer_event,
            QueueEventType::Group,
            group_relays,
            HashMap::new(),
        )
        .await?;
        Ok(local_msg)
    } else if enc.queued_intent_id_hex.is_some() {
        arm_convergence_timer(pubkey_hex.clone(), mls_group_id_hex.to_string(), session_gen);
        Err("Message queued while group convergence settles; it will publish automatically".to_string())
    } else {
        Err("MDK EncryptGroupAppEvent returned neither event nor queued intent".to_string())
    }
}

/// Encrypt and publish a plaintext chat message (`kind 9`) to a Marmot MLS group.
pub async fn send_message(
    mls_group_id_hex: &str,
    plaintext: &str,
) -> Result<DecryptedMarmotMessage, String> {
    let trimmed = plaintext.trim();
    if trimmed.is_empty() {
        return Err("Message cannot be empty".to_string());
    }
    send_app_event(
        mls_group_id_hex,
        KIND_INNER_CHAT_RUMOR,
        trimmed,
        Vec::new(),
    )
    .await
}

/// Encrypt an attachment under Marmot `encrypted-media-v2` bound to the group's
/// exact [`EpochPin`] and member roster (`only_to_members`), upload ciphertext
/// via throw-away ephemeral Blossom auth, and send an inner `kind 9` with `imeta`.
pub async fn send_group_media(
    mls_group_id_hex: &str,
    bytes: Vec<u8>,
    filename: String,
    mime_type: String,
    caption: String,
    reply_to: Option<String>,
) -> Result<DecryptedMarmotMessage, String> {
    use nostrblue_protocol::marmot_media::{
        BLOSSOM_LOCATOR_KIND_V1, MarmotMediaAttachment, encrypt_marmot_media_v2,
    };

    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let clean_name = if filename.trim().is_empty() {
        "attachment.bin".to_string()
    } else {
        filename.trim().to_string()
    };
    let clean_mime = if mime_type.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        mime_type.trim().to_string()
    };

    let cleaned = nostrblue_protocol::media_strip::strip_media_metadata(&bytes, &clean_mime);
    let (dim, _blurhash_omitted, thumbhash) =
        crate::stores::blossom_store::extract_image_placeholder_meta(&cleaned, &clean_mime).await;

    let pin = match call_marmot_engine(MarmotWorkerRequest::GetEpochPin {
        mls_group_id_hex: mls_group_id_hex.to_string(),
    })
    .await?
    {
        MarmotWorkerResponse::EpochPin(p) => p,
        _ => return Err("Unexpected response from Marmot GetEpochPin".to_string()),
    };

    let mut media_secret = zeroize::Zeroizing::new([0u8; 32]);
    let decoded = hex::decode(&pin.media_secret_hex)
        .map_err(|e| format!("Invalid MLS media secret hex: {e}"))?;
    if decoded.len() != 32 {
        return Err("Invalid MLS media secret length".to_string());
    }
    media_secret.copy_from_slice(&decoded);

    let encrypted = encrypt_marmot_media_v2(&media_secret, &cleaned, &clean_mime, &clean_name)?;
    let preferred_server = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .and_then(|g| g.blossom_endpoints.first().cloned());

    let uploaded_url = crate::stores::blossom_store::upload_encrypted_blob_ephemeral(
        encrypted.ciphertext,
        preferred_server,
    )
    .await
    .map_err(|e| format!("Encrypted attachment upload failed (not sent unencrypted): {e}"))?;

    let attachment = MarmotMediaAttachment {
        version: encrypted.version,
        locators: vec![(BLOSSOM_LOCATOR_KIND_V1.to_string(), uploaded_url)],
        ciphertext_sha256: encrypted.ciphertext_sha256_hex,
        plaintext_sha256: encrypted.plaintext_sha256_hex,
        nonce_hex: encrypted.nonce_hex,
        media_type: encrypted.canonical_mime,
        filename: encrypted.filename,
        dim,
        thumbhash,
    };

    let mut tags = vec![attachment.build_imeta_tag()];
    if let Some(ref reply_id) = reply_to
        && !reply_id.trim().is_empty()
    {
        tags.push(vec!["e".to_string(), reply_id.trim().to_string()]);
    }

    send_app_event_pinned(
        mls_group_id_hex,
        KIND_INNER_CHAT_RUMOR,
        caption.trim(),
        tags,
        Some(pin.epoch),
        Some(pin.identity_hex),
        Some(pin.member_pubkeys),
    )
    .await
}

/// Download a Marmot encrypted attachment from its `blossom-v1` locator(s),
/// verify `ciphertext_sha256`, decrypt via current/retained/cached MLS
/// `encrypted-media` exporter secrets, and return the raw decrypted bytes.
pub async fn fetch_and_decrypt_group_media_bytes(
    mls_group_id_hex: &str,
    attachment: &nostrblue_protocol::marmot_media::MarmotMediaAttachment,
) -> Result<Vec<u8>, String> {
    ensure_initialized_async().await?;
    let mut candidates: Vec<(u64, zeroize::Zeroizing<[u8; 32]>)> = match call_marmot_engine(
        MarmotWorkerRequest::CandidateMediaSecrets {
            mls_group_id_hex: mls_group_id_hex.to_string(),
        },
    )
    .await?
    {
        MarmotWorkerResponse::CandidateMediaSecrets { secrets } => {
            let mut out = Vec::with_capacity(secrets.len());
            for (ep, secret_hex) in secrets {
                if let Ok(decoded) = hex::decode(&secret_hex)
                    && decoded.len() == 32
                {
                    let mut key = zeroize::Zeroizing::new([0u8; 32]);
                    key.copy_from_slice(&decoded);
                    out.push((ep, key));
                }
            }
            out
        }
        _ => return Err("Unexpected response from Marmot CandidateMediaSecrets".to_string()),
    };

    // Also include per-message cached `media_secret_hex` captured at decrypt time
    // in case convergence already pruned the source epoch's anchor.
    for msg in peek_group_messages(mls_group_id_hex) {
        if let Some(ref secret_hex) = msg.media_secret_hex
            && !candidates.iter().any(|(ep, _)| *ep == msg.epoch)
            && let Ok(decoded) = hex::decode(secret_hex)
            && decoded.len() == 32
        {
            let mut key = zeroize::Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&decoded);
            candidates.push((msg.epoch, key));
        }
    }

    let urls = attachment.blossom_urls();
    if urls.is_empty() {
        return Err("Attachment has no supported blossom-v1 locator URL".to_string());
    }

    let mut ciphertext = None;
    let mut last_err = String::from("Failed to download encrypted attachment");
    for url in urls {
        match crate::stores::blossom_store::download_blob_checked(
            &url,
            Some(&attachment.ciphertext_sha256),
        )
        .await
        {
            Ok(bytes) => {
                ciphertext = Some(bytes);
                break;
            }
            Err(e) => last_err = e,
        }
    }
    let ciphertext = ciphertext.ok_or(last_err)?;
    nostrblue_protocol::marmot_media::decrypt_marmot_media(
        &candidates,
        &ciphertext,
        attachment,
    )
}

/// Encrypt a group avatar under `0x8002` (`marmot-group-image-v1`), upload
/// ciphertext to Blossom signed by its ephemeral `image_upload_key`, and commit
/// the `0x8002` component to the MLS group.
pub async fn upload_and_set_group_avatar(
    mls_group_id_hex: &str,
    plaintext_bytes: Vec<u8>,
    media_type: String,
) -> Result<MarmotGroupSummary, String> {
    ensure_initialized_async().await?;
    let cleaned = nostrblue_protocol::media_strip::strip_media_metadata(&plaintext_bytes, &media_type);
    let prep = match call_marmot_engine(MarmotWorkerRequest::PrepareGroupAvatar {
        plaintext_b64: BASE64_STD.encode(&cleaned),
        media_type,
    })
    .await?
    {
        MarmotWorkerResponse::PreparedGroupAvatar(p) => p,
        _ => return Err("Unexpected response from Marmot PrepareGroupAvatar".to_string()),
    };

    let ciphertext = BASE64_STD
        .decode(prep.ciphertext_b64.as_bytes())
        .map_err(|e| format!("Invalid prepared avatar ciphertext: {e}"))?;
    let upload_secret_bytes = hex::decode(&prep.image_upload_key_hex)
        .map_err(|e| format!("Invalid prepared avatar upload key: {e}"))?;
    let sk = SecretKey::from_slice(&upload_secret_bytes)
        .map_err(|e| format!("Invalid secp256k1 upload key: {e}"))?;
    let upload_keys = Keys::new(sk);

    let preferred_server = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .and_then(|g| g.blossom_endpoints.first().cloned());
    crate::stores::blossom_store::upload_encrypted_blob_with_keys(
        ciphertext,
        &upload_keys,
        preferred_server,
    )
    .await?;

    update_group_settings(
        mls_group_id_hex,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Some(Some(prep)),
        false,
    )
    .await
}

/// Download and decrypt a group's `0x8002` encrypted Blossom avatar into raw
/// verified bytes plus sanitized MIME type.
pub async fn fetch_and_decrypt_group_avatar_bytes(
    mls_group_id_hex: &str,
) -> Result<Option<nostrblue_core::lifecycle::DecryptedGroupAvatar>, String> {
    ensure_initialized_async().await?;
    let group = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .cloned()
        .ok_or_else(|| "MLS group not found".to_string())?;
    let Some(hash_hex) = group.encrypted_avatar_hash_hex else {
        return Ok(None);
    };

    let mut servers = group.blossom_endpoints;
    for fallback in crate::stores::blossom_store::get_servers() {
        if !servers.contains(&fallback) {
            servers.push(fallback);
        }
    }
    if servers.is_empty() {
        servers.push(crate::stores::blossom_store::DEFAULT_SERVER.to_string());
    }

    let mut ciphertext = None;
    let mut last_err = "Failed to download encrypted group avatar".to_string();
    for server in servers {
        let base = server.trim_end_matches('/');
        let url = format!("{base}/{hash_hex}");
        match crate::stores::blossom_store::download_blob_checked(&url, Some(&hash_hex)).await {
            Ok(bytes) => {
                ciphertext = Some(bytes);
                break;
            }
            Err(e) => last_err = e,
        }
    }
    let ciphertext = ciphertext.ok_or(last_err)?;

    let (plaintext_b64, media_type) = match call_marmot_engine(
        MarmotWorkerRequest::DecryptGroupAvatar {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            ciphertext_b64: BASE64_STD.encode(&ciphertext),
        },
    )
    .await?
    {
        MarmotWorkerResponse::DecryptedGroupAvatar {
            plaintext_b64,
            media_type,
        } => (plaintext_b64, media_type),
        _ => return Err("Unexpected response from Marmot DecryptGroupAvatar".to_string()),
    };

    let safe_mime = sanitize_encrypted_media_mime(&media_type).to_string();
    let bytes = BASE64_STD
        .decode(plaintext_b64.as_bytes())
        .map_err(|e| format!("Invalid decrypted avatar bytes: {e}"))?;
    Ok(Some(nostrblue_core::lifecycle::DecryptedGroupAvatar {
        bytes,
        mime_type: safe_mime,
    }))
}

/// Strict allowlist for decrypted encrypted-media MIME types so active content
/// such as `image/svg+xml` or injected `;`/`,` parameters can never be
/// rendered inside a `data:` URI.
pub(crate) fn sanitize_encrypted_media_mime(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        "image/avif" => "image/avif",
        "image/bmp" => "image/bmp",
        "video/mp4" => "video/mp4",
        "video/webm" => "video/webm",
        "video/quicktime" => "video/quicktime",
        "video/ogg" => "video/ogg",
        "audio/mpeg" | "audio/mp3" => "audio/mpeg",
        "audio/ogg" => "audio/ogg",
        "audio/wav" | "audio/x-wav" => "audio/wav",
        "audio/webm" => "audio/webm",
        "audio/mp4" | "audio/aac" => "audio/mp4",
        "audio/flac" => "audio/flac",
        "application/pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

// ---------------------------------------------------------------------------
// Staged commits: SelfUpdate, RemoveMember, UpdateMetadata/Settings, Leave, Upgrade
// ---------------------------------------------------------------------------

async fn finish_staged_commit_flow(
    pubkey_hex: &str,
    mls_group_id_hex: &str,
    staged: nostrblue_protocol::marmot_types::MarmotStagedCommitResult,
    session_gen: u64,
) -> Result<MarmotGroupSummary, String> {
    commit_partition_ops(pubkey_hex, &staged.partition_ops).await?;
    apply_drained_effects(pubkey_hex, staged.effects, false, session_gen).await;

    let mut group_relays = staged.group_relays;
    if group_relays.is_empty() {
        group_relays = fallback_group_relays();
    }

    if let Some(commit_event) = staged.commit_event {
        if let Some(pending_ref) = staged.pending_ref {
            let cid = commit_event.id.to_hex();
            let publish_res =
                nostr_client::send_presigned_event_confirmed(commit_event, group_relays).await;
            if !auth_store::session_current(session_gen)
                || !publish_res.as_ref().is_ok_and(|r| r.is_success())
            {
                if let Ok(MarmotWorkerResponse::Mutation(m)) =
                    call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        pending_ref,
                    })
                    .await
                {
                    let _ = commit_partition_ops(pubkey_hex, &m.partition_ops).await;
                    if let Some(groups) = m.groups {
                        refresh_group_signal(groups);
                    }
                }
                let detail = match publish_res {
                    Err(e) => e,
                    Ok(r) => format!(
                        "No group relay accepted the MLS Commit ({} failed)",
                        r.failed_relays.len()
                    ),
                };
                return Err(detail);
            }
            if let Ok(mut seen) = seen_events_lock().lock() {
                seen.insert(cid);
            }
            let commit_res = match call_marmot_engine(MarmotWorkerRequest::ConfirmPublished {
                mls_group_id_hex: mls_group_id_hex.to_string(),
                pending_ref,
            })
            .await?
            {
                MarmotWorkerResponse::GroupMutation(r) => *r,
                _ => return Err("Unexpected response from Marmot ConfirmPublished".to_string()),
            };
            commit_partition_ops(pubkey_hex, &commit_res.partition_ops).await?;
            refresh_group_signal(commit_res.groups);
            apply_drained_effects(pubkey_hex, commit_res.effects, false, session_gen).await;
            if !staged.welcomes.is_empty() {
                let _ = deliver_outbound_welcomes(
                    mls_group_id_hex,
                    staged.welcomes,
                    &HashMap::new(),
                    session_gen,
                )
                .await;
            }
            return Ok(commit_res.summary);
        } else {
            // Standalone proposal (e.g. SelfRemove).
            publish_queue::enqueue_targeted(
                commit_event,
                QueueEventType::Group,
                group_relays,
                HashMap::new(),
            )
            .await?;
        }
    } else if staged.queued_intent_id_hex.is_some() {
        arm_convergence_timer(
            pubkey_hex.to_string(),
            mls_group_id_hex.to_string(),
            session_gen,
        );
    }

    MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .cloned()
        .ok_or_else(|| "MLS group summary unavailable after update".to_string())
}

/// Rotate group encryption keys via publish-before-apply MLS SelfUpdate (PCS).
pub async fn rotate_group_keys(mls_group_id_hex: &str) -> Result<u64, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::StageSelfUpdate {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot StageSelfUpdate".to_string()),
    };
    let summary =
        finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await?;
    Ok(summary.epoch)
}

/// Remove a member (all of their leaves + admin seat) via publish-before-apply Commit.
pub async fn remove_member(
    mls_group_id_hex: &str,
    target_pubkey_hex: &str,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::StageRemoveMember {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        target_pubkey_hex: target_pubkey_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot StageRemoveMember".to_string()),
    };
    finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await
}

/// Update group metadata (name, description, relays, admins, or irreversible disband).
pub async fn update_group_metadata(
    mls_group_id_hex: &str,
    name: Option<String>,
    description: Option<String>,
    relays: Option<Vec<String>>,
    admin_pubkeys: Option<Vec<String>>,
    disband: bool,
) -> Result<MarmotGroupSummary, String> {
    update_group_settings(
        mls_group_id_hex,
        name,
        description,
        relays,
        admin_pubkeys,
        None,
        None,
        None,
        None,
        None,
        disband,
    )
    .await
}

/// Extended group settings mutation supporting `0x8005` disappearing message
/// retention, `0x8007` avatar URL, `0x8002` encrypted Blossom avatar, `0x8004`
/// relays, `0x8003` admins, `0x8001` profile, and irreversible disband.
#[allow(clippy::too_many_arguments)]
pub async fn update_group_settings(
    mls_group_id_hex: &str,
    name: Option<String>,
    description: Option<String>,
    relays: Option<Vec<String>>,
    admin_pubkeys: Option<Vec<String>>,
    retention_secs: Option<u64>,
    avatar_url: Option<Option<String>>,
    avatar_dim: Option<String>,
    avatar_thumbhash: Option<String>,
    encrypted_avatar: Option<Option<MarmotPreparedGroupAvatar>>,
    disband: bool,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::StageUpdateGroupMetadata {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        name,
        description,
        relays,
        admin_pubkeys,
        retention_secs,
        avatar_url,
        avatar_dim,
        avatar_thumbhash,
        encrypted_avatar,
        disband,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot StageUpdateGroupMetadata".to_string()),
    };
    finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await
}

/// Leave a Marmot MLS group via MDK `StepDownAndLeave` (for co-admins) or
/// `SelfRemove` (`Leave`), then forget local copy if requested.
pub async fn leave_group(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let is_admin = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .is_some_and(|g| {
            g.admin_pubkeys
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&pubkey_hex))
        });

    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::LeaveGroup {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        step_down_if_admin: is_admin,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot LeaveGroup".to_string()),
    };
    let _ = finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await;
    Ok(())
}

/// Drop local MLS state & cached messages for a group (records MDK local reset cutoff).
pub async fn reset_group_local_state(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let mutation = match call_marmot_engine(MarmotWorkerRequest::ForgetLocalGroup {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => return Err("Unexpected response from Marmot ForgetLocalGroup".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &mutation.partition_ops).await?;
    if let Some(groups) = mutation.groups {
        refresh_group_signal(groups);
    }
    if let Some(welcomes) = mutation.pending_welcomes {
        refresh_pending_welcomes_signal(welcomes);
    }
    MARMOT_MESSAGES.resolve().remove_entry(mls_group_id_hex);
    if ACTIVE_MLS_GROUP.peek().as_deref() == Some(mls_group_id_hex) {
        *ACTIVE_MLS_GROUP.write() = None;
    }
    persist_messages_change(
        &pubkey_hex,
        Vec::new(),
        Some(mls_group_id_hex.to_string()),
        None,
    )
    .await;
    apply_drained_effects(&pubkey_hex, mutation.effects, false, session_gen).await;
    Ok(())
}

/// Fetch developer MLS diagnostics for a group (`/marmot/:group_id/info`).
pub async fn get_group_diagnostics(
    mls_group_id_hex: &str,
) -> Result<MarmotDiagnosticsSnapshot, String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::GetGroupDiagnostics {
        mls_group_id_hex: mls_group_id_hex.to_string(),
    })
    .await?
    {
        MarmotWorkerResponse::Diagnostics(d) => Ok(*d),
        _ => Err("Unexpected response from Marmot GetGroupDiagnostics".to_string()),
    }
}

/// Upgrade a group's `RequiredCapabilities` to all currently supported capabilities.
pub async fn upgrade_group_capabilities(
    mls_group_id_hex: &str,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    let staged = match call_marmot_engine(MarmotWorkerRequest::UpgradeGroupCapabilities {
        mls_group_id_hex: mls_group_id_hex.to_string(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot UpgradeGroupCapabilities".to_string()),
    };
    finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await
}

// ---------------------------------------------------------------------------
// Inbound NIP-59 account inbox (`442`, `444`, `461`, `1159`) & Welcomes
// ---------------------------------------------------------------------------

/// Dismiss / decline a pending Welcome invite.
pub fn dismiss_welcome(wrap_event_id: &str) {
    MARMOT_PENDING_WELCOMES
        .write()
        .retain(|w| w.wrap_event_id != wrap_event_id);
    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.insert(wrap_event_id.to_string());
    }
    if let Ok(mut handled) = handled_welcomes_lock().lock() {
        handled.insert(wrap_event_id.to_string());
    }
    let wrap_id = wrap_event_id.to_string();
    let session_gen = auth_store::session_generation();
    platform_spawn::spawn_forever_catch_unwind("marmot_dismiss_welcome", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let Ok(pubkey_hex) = active_pubkey_hex() else {
            return;
        };
        if let Ok(MarmotWorkerResponse::Mutation(m)) =
            call_marmot_engine(MarmotWorkerRequest::MarkWelcomeHandled {
                welcome_id_hex: wrap_id,
            })
            .await
        {
            let _ = commit_partition_ops(&pubkey_hex, &m.partition_ops).await;
            if let Some(welcomes) = m.pending_welcomes {
                refresh_pending_welcomes_signal(welcomes);
            }
        }
    });
}

/// Accept a pending Welcome (downloading an external ratchet-tree blob from
/// Blossom first when `requires_ratchet_tree_fetch` is true).
pub async fn accept_welcome(wrap_event_id: &str) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let pending = MARMOT_PENDING_WELCOMES
        .peek()
        .iter()
        .find(|w| w.wrap_event_id == wrap_event_id)
        .cloned();

    let mut ratchet_tree_blob_b64: Option<String> = None;
    if let Some(ref pw) = pending
        && pw.requires_ratchet_tree_fetch
    {
        let mut downloaded = None;
        let mut last_err = "Failed to download external ratchet tree blob".to_string();
        for url in &pw.info.ratchet_tree_urls {
            match crate::stores::blossom_store::download_blob_checked(
                url,
                pw.info.ratchet_tree_sha256_hex.as_deref(),
            )
            .await
            {
                Ok(bytes) => {
                    downloaded = Some(bytes);
                    break;
                }
                Err(e) => last_err = e,
            }
        }
        let blob = downloaded.ok_or(last_err)?;
        ratchet_tree_blob_b64 = Some(BASE64_STD.encode(&blob));
    }

    let join_res = match call_marmot_engine(MarmotWorkerRequest::AcceptPendingWelcome {
        welcome_id_hex: wrap_event_id.to_string(),
        ratchet_tree_blob_b64,
    })
    .await?
    {
        MarmotWorkerResponse::GroupMutation(r) => *r,
        _ => return Err("Unexpected response from Marmot AcceptPendingWelcome".to_string()),
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    commit_partition_ops(&pubkey_hex, &join_res.partition_ops).await?;
    if let Ok(mut handled) = handled_welcomes_lock().lock() {
        handled.insert(wrap_event_id.to_string());
    }
    refresh_group_signal(join_res.groups);
    MARMOT_PENDING_WELCOMES
        .write()
        .retain(|w| w.wrap_event_id != wrap_event_id);
    apply_drained_effects(&pubkey_hex, join_res.effects, false, session_gen).await;
    Ok(join_res.summary)
}

/// Entry point called by `dms/sync.rs` for EVERY unwrapped `kind 1059` gift wrap
/// whose inner rumor is a Marmot inbox kind (`442`, `444`, `461`, `1159`).
pub fn ingest_unwrapped_inbox_gift_wrap(
    gift_wrap_json: String,
    seal_json: String,
    rumor_json: String,
    wrap_event_id: String,
) {
    let already_handled = handled_welcomes_lock()
        .lock()
        .map(|h| h.contains(&wrap_event_id))
        .unwrap_or(false);
    if already_handled {
        return;
    }
    if let Ok(mut seen) = seen_events_lock().lock()
        && !seen.insert(wrap_event_id.clone())
    {
        return;
    }
    let session_gen = auth_store::session_generation();
    platform_spawn::spawn_forever_catch_unwind("marmot_ingest_inbox", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let _ = ingest_unwrapped_inbox_gift_wrap_async(
            gift_wrap_json,
            seal_json,
            rumor_json,
            wrap_event_id,
            session_gen,
        )
        .await;
    });
}

async fn ingest_unwrapped_inbox_gift_wrap_async(
    gift_wrap_json: String,
    seal_json: String,
    rumor_json: String,
    wrap_event_id: String,
    session_gen: u64,
) -> Result<bool, String> {
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Ok(false);
    }
    let pubkey_hex = active_pubkey_hex()?;
    let res = match call_marmot_engine(MarmotWorkerRequest::IngestInboxGiftWrap {
        gift_wrap_json,
        seal_json,
        rumor_json,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::InboxIngest(r) => *r,
        _ => return Err("Unexpected response from Marmot IngestInboxGiftWrap".to_string()),
    };
    if !auth_store::session_current(session_gen) {
        return Ok(false);
    }
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    if let Some(groups) = res.groups {
        refresh_group_signal(groups);
    }
    refresh_pending_welcomes_signal(res.pending_welcomes);
    apply_drained_effects(&pubkey_hex, res.effects, true, session_gen).await;

    // If this Welcome uses an external ratchet-tree reference (0xF2E1),
    // automatically fetch & join in the background.
    if res.outcome == "needs_ratchet_tree_fetch" {
        let _ = accept_welcome(&wrap_event_id).await;
        return Ok(true);
    }
    Ok(res.auto_joined_group.is_some() || res.welcome.is_some())
}

// ---------------------------------------------------------------------------
// Syncing inbox wraps & kind-445 group events
// ---------------------------------------------------------------------------

/// Sync incoming NIP-59 Marmot inbox payloads (`442`/`444`/`461`/`1159`),
/// retry pending outbound Welcomes, sweep expired disappearing messages,
/// and sync kind-`445` group events for all joined MLS groups.
pub async fn sync_welcomes_and_messages() -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let _ = sweep_expired_messages().await;
    flush_pending_outbound_welcomes(session_gen).await;
    let mut processed_count = 0usize;
    processed_count += sync_pending_welcomes().await.unwrap_or(0);
    processed_count += sync_group_messages().await.unwrap_or(0);
    Ok(processed_count)
}

async fn sync_pending_welcomes() -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    let pubkey_hex = active_pubkey_hex()?;
    let our_pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let active_signer = signer::get_signer()
        .ok_or_else(|| "No active signer to unwrap Welcomes".to_string())?
        .as_nostr_signer();

    let dm_relays = relay::specialty::ensure_dm_relays_connected(&client).await;
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }
    let filter = Filter::new()
        .kind(Kind::GiftWrap)
        .pubkey(our_pk)
        .limit(100);

    let wraps: Vec<Event> = if !dm_relays.is_empty() {
        relay::connection::fetch_events_from_relays(
            &client,
            filter,
            dm_relays,
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| format!("Fetch Welcome gift wraps failed: {e}"))?
    } else if !relay::nip65::get_dm_relays_10050_only().is_empty() {
        log::warn!(
            "Skipping Welcome sync fallback: explicit kind-10050 DM relays configured but unreachable"
        );
        return Ok(0);
    } else {
        nostr_client::fetch(filter, nostr_client::FetchProfile::Std)
            .await
            .map_err(|e| format!("Fetch Welcome gift wraps failed: {e}"))?
            .into_iter()
            .collect()
    };
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }

    let mut added = 0usize;
    for wrap in wraps {
        if !auth_store::session_current(session_gen) {
            return Ok(added);
        }
        let wrap_id = wrap.id.to_hex();
        let already_handled = handled_welcomes_lock()
            .lock()
            .map(|h| h.contains(&wrap_id))
            .unwrap_or(false);
        if already_handled {
            continue;
        }
        let Ok(raw) = dms::unwrap_gift_wrap_cached_with_raw(&*active_signer, &wrap).await else {
            continue;
        };
        if !auth_store::session_current(session_gen) {
            return Ok(added);
        }
        let rumor_kind = raw.unwrapped.rumor.kind.as_u16();
        if !matches!(
            rumor_kind,
            KIND_PQ_WELCOME_RUMOR
                | KIND_WELCOME_RUMOR
                | KIND_SIBLING_WELCOME
                | KIND_GROUP_RECOVERY_RUMOR
        ) {
            continue;
        }
        if ingest_unwrapped_inbox_gift_wrap_async(
            wrap.as_json(),
            raw.seal_json,
            raw.rumor_json,
            wrap_id,
            session_gen,
        )
        .await
        .unwrap_or(false)
        {
            added += 1;
        }
    }

    Ok(added)
}

/// Process a live `kind 445` group event arriving over the always-on
/// subscription.
pub fn process_live_group_event(event: Event) {
    let session_gen = auth_store::session_generation();
    platform_spawn::spawn_forever_catch_unwind("marmot_live_group_event", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Err(e) = ensure_initialized_async().await {
            log::debug!("Deferring live kind-445 event while MLS engine initializes: {e}");
            return;
        }
        if !auth_store::session_current(session_gen) {
            return;
        }
        let _ = process_incoming_group_events_locked(vec![event], true, session_gen).await;
    });
}

async fn process_incoming_group_events_locked(
    ordered: Vec<Event>,
    notify_live: bool,
    session_gen: u64,
) -> usize {
    if ordered.is_empty() || !auth_store::session_current(session_gen) {
        return 0;
    }
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return 0;
    };
    let mut h_to_mls: HashMap<String, String> = HashMap::new();
    for g in MARMOT_GROUPS.peek().iter() {
        for past_h in &g.past_nostr_group_ids {
            if !past_h.is_empty() {
                h_to_mls
                    .entry(past_h.clone())
                    .or_insert_with(|| g.mls_group_id_hex.clone());
            }
        }
        if !g.nostr_group_id_hex.is_empty() {
            h_to_mls.insert(g.nostr_group_id_hex.clone(), g.mls_group_id_hex.clone());
        }
    }
    let mut by_group: std::collections::BTreeMap<String, Vec<Event>> =
        std::collections::BTreeMap::new();
    for ev in ordered {
        let key = validate_kind_445_tags(&ev)
            .ok()
            .and_then(|h| h_to_mls.get(&h).cloned())
            .unwrap_or_else(|| "__unknown__".to_string());
        by_group.entry(key).or_default().push(ev);
    }

    let mut total = 0usize;
    for (group_key, mut events) in by_group {
        let lock = group_commit_lock(&group_key);
        let _guard = lock.lock().await;
        if !auth_store::session_current(session_gen) {
            return total;
        }
        events.sort_compact_by_key(|e| (e.created_at, e.id));

        let mut all_ops: Vec<StoragePartitionOp> = Vec::new();
        for event in events {
            if !auth_store::session_current(session_gen) {
                return total;
            }
            let eid = event.id.to_hex();
            let already_seen = seen_events_lock()
                .lock()
                .map(|s| s.contains(&eid))
                .unwrap_or(false);
            if already_seen {
                continue;
            }
            let proc = match call_marmot_engine(MarmotWorkerRequest::ProcessGroupEvent {
                event: event.clone(),
            })
            .await
            {
                Ok(MarmotWorkerResponse::ProcessedEvent(p)) => *p,
                _ => continue,
            };
            all_ops.extend(proc.partition_ops);
            if let Some(groups) = proc.groups {
                refresh_group_signal(groups);
            }
            if !matches!(
                proc.outcome,
                Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::PeelDeferred { .. })
            ) && let Ok(mut seen) = seen_events_lock().lock()
            {
                seen.insert(eid);
            }
            if !proc.effects.messages.is_empty()
                || matches!(
                    proc.outcome,
                    Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::ApplicationMessage(_))
                        | Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::EpochAdvanced { .. })
                )
            {
                total += 1;
            }
            apply_drained_effects(&pubkey_hex, proc.effects, notify_live, session_gen).await;
        }

        if !all_ops.is_empty() {
            let _ = commit_partition_ops(&pubkey_hex, &all_ops).await;
        }

        // Advance convergence once per group batch after ingest.
        if group_key != "__unknown__"
            && auth_store::session_current(session_gen)
            && let Ok(MarmotWorkerResponse::Convergence(conv)) =
                call_marmot_engine(MarmotWorkerRequest::AdvanceConvergence {
                    mls_group_id_hex: Some(group_key.clone()),
                })
                .await
        {
            let _ = commit_partition_ops(&pubkey_hex, &conv.partition_ops).await;
            refresh_group_signal(conv.groups);
            apply_drained_effects(&pubkey_hex, conv.effects, notify_live, session_gen).await;
            for rel in conv.releases {
                dispatch_convergence_release(&pubkey_hex, &group_key, rel, session_gen).await;
            }
            if conv.next_cutoff_delay_ms.is_some() {
                arm_convergence_timer(pubkey_hex.clone(), group_key.clone(), session_gen);
            }
        }
    }

    total
}

async fn sync_group_messages() -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    let groups = MARMOT_GROUPS.peek().clone();
    if groups.is_empty() {
        return Ok(0);
    }
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;

    let mut all_events: Vec<Event> = Vec::new();
    let mut seen_fetch_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let default_relays = fallback_group_relays();

    for group in &groups {
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        if group.lifecycle == GroupLifecycle::Disbanded || group.is_removed {
            continue;
        }
        let target_relays = if group.relays.is_empty() {
            default_relays.clone()
        } else {
            group.relays.clone()
        };
        let connected_relays: Vec<String> =
            relay::coverage::ensure_gossip_relays_connected(&client, &target_relays)
                .await
                .into_iter()
                .map(|u| u.to_string())
                .collect();
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        if connected_relays.is_empty() {
            continue;
        }
        let mut route_h_tags: Vec<String> = Vec::with_capacity(1 + group.past_nostr_group_ids.len());
        if !group.nostr_group_id_hex.is_empty() {
            route_h_tags.push(group.nostr_group_id_hex.clone());
        }
        for past_h in &group.past_nostr_group_ids {
            if !past_h.is_empty() && !route_h_tags.contains(past_h) {
                route_h_tags.push(past_h.clone());
            }
        }
        if route_h_tags.is_empty() {
            continue;
        }

        let mut until_ts: Option<Timestamp> = None;
        let mut seen_page_ids: HashSet<nostr::event::EventId> = HashSet::new();
        for _page in 0..MAX_SYNC_PAGES_PER_GROUP {
            if !auth_store::session_current(session_gen) {
                return Ok(0);
            }
            let mut filter = Filter::new()
                .kind(Kind::Custom(KIND_GROUP_MESSAGE))
                .custom_tags(
                    SingleLetterTag::from_char('h').expect("h is ASCII"),
                    route_h_tags.clone(),
                )
                .limit(SYNC_PAGE_LIMIT);
            if let Some(u) = until_ts {
                filter = filter.until(u);
            }

            match relay::connection::fetch_events_from_relays(
                &client,
                filter,
                connected_relays.clone(),
                Duration::from_secs(10),
            )
            .await
            {
                Ok(events) => {
                    if !auth_store::session_current(session_gen) {
                        return Ok(0);
                    }
                    let page_len = events.len();
                    let mut min_ts: Option<Timestamp> = None;
                    let mut new_in_page = 0usize;
                    for ev in events {
                        min_ts = Some(match min_ts {
                            Some(cur) if cur < ev.created_at => cur,
                            _ => ev.created_at,
                        });
                        if seen_page_ids.insert(ev.id) {
                            new_in_page += 1;
                            if seen_fetch_ids.insert(ev.id) {
                                all_events.push(ev);
                            }
                        }
                    }
                    if page_len < SYNC_PAGE_LIMIT {
                        break;
                    }
                    let Some(oldest) = min_ts else {
                        break;
                    };
                    if new_in_page == 0 {
                        if oldest.as_secs() == 0 {
                            break;
                        }
                        if until_ts.is_some_and(|prev| oldest >= prev) {
                            until_ts = Some(Timestamp::from(oldest.as_secs().saturating_sub(1)));
                        } else {
                            break;
                        }
                    } else if until_ts == Some(oldest) {
                        if oldest.as_secs() == 0 {
                            break;
                        }
                        until_ts = Some(Timestamp::from(oldest.as_secs().saturating_sub(1)));
                    } else {
                        until_ts = Some(oldest);
                    }
                }
                Err(e) => {
                    log::warn!(
                        "Failed to sync kind-445 events for group {}: {e}",
                        group.name
                    );
                    break;
                }
            }
        }
    }

    Ok(process_incoming_group_events_locked(all_events, false, session_gen).await)
}

// ---------------------------------------------------------------------------
// Device pairing helpers (`marmot-pairing` SAS flow for `/marmot/devices`)
// ---------------------------------------------------------------------------

pub async fn pairing_start_new_device(
    kp_event_id_hex: String,
    kp_ref_hex: String,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::PairingStartNewDevice {
        kp_event_id_hex,
        kp_ref_hex,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
        } => {
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingStartNewDevice".to_string()),
    }
}

pub async fn pairing_handle_message(
    kind: u16,
    content: String,
    created_at: u64,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::PairingHandleMessage {
        kind,
        content,
        created_at,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
        } => {
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingHandleMessage".to_string()),
    }
}

pub async fn pairing_answer_existing_device(
    kp_event_id_hex: String,
    kp_ref_hex: String,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::PairingAnswerExistingDevice {
        kp_event_id_hex,
        kp_ref_hex,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
        } => {
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingAnswerExistingDevice".to_string()),
    }
}

pub async fn pairing_confirm_sas(
    device_group_id_hex: Option<String>,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::PairingConfirmSas {
        device_group_id_hex,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
        } => {
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingConfirmSas".to_string()),
    }
}

pub async fn pairing_cancel(
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::PairingCancel).await? {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
        } => {
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingCancel".to_string()),
    }
}

/// Broadcast a self-addressed NIP-59 `marmot-pairing` SAS message (`kinds 452..=456`)
/// to our own `kind 10050` inbox relays so sibling devices can pair live.
pub async fn publish_pairing_message_to_self(kind: u16, content: String) -> Result<(), String> {
    let pubkey_hex = active_pubkey_hex()?;
    let our_pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let active_signer = signer::get_signer()
        .ok_or_else(|| "No active signer available for pairing".to_string())?
        .as_nostr_signer();
    use nostr::event::FinalizeUnsignedEvent;
    let mut rumor = nostr::event::EventBuilder::new(Kind::Custom(kind), content)
        .tag(nostr::event::Tag::public_key(our_pk))
        .finalize_unsigned(our_pk);
    rumor.ensure_id();
    let wrapped = signer::gift_wrap(&*active_signer, our_pk, rumor)
        .await
        .map_err(|e| format!("Failed gift-wrapping pairing message: {e}"))?;
    let inbox_urls: Vec<String> = dms::inbox_relay_urls_for(&client, our_pk)
        .await
        .into_iter()
        .map(|u| u.to_string())
        .collect();
    let targets = if inbox_urls.is_empty() {
        fallback_group_relays()
    } else {
        inbox_urls
    };
    publish_queue::enqueue_targeted(wrapped, QueueEventType::Group, targets, HashMap::new())
        .await
        .map(|_| ())
}
