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
use nostr::prelude::{
    Coordinate, Event, EventDeletionRequest, Filter, IntoEventBuilder, Keys, Kind, PublicKey,
    SecretKey, SingleLetterTag, Tag, Timestamp, UnsignedEvent,
};
use nostrblue_core::lifecycle::{
    MARMOT_GROUP_ALERTS, MARMOT_MESSAGES_REVISION, MARMOT_PAIRING_STATUS, MARMOT_PENDING_SENDS,
    MarmotPeerKpStatus, MarmotPendingSend, MarmotPendingSendState, PeerKpAvailability,
};
pub use nostrblue_core::lifecycle::{
    ACTIVE_MLS_GROUP, MARMOT_GROUPS, MARMOT_KEY_PACKAGE_REF, MARMOT_MESSAGES,
    MARMOT_PENDING_WELCOMES, PendingMarmotWelcome,
};
use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::marmot_types::{
    CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020, DecryptedMarmotMessage, GroupLifecycle,
    KIND_GROUP_RECOVERY_RUMOR, KIND_INNER_CHAT_RUMOR, KIND_INNER_POLL, KIND_INNER_THREAD_REPLY,
    KIND_KEY_PACKAGE, KIND_LEGACY_KEY_PACKAGE, KIND_PQ_WELCOME_RUMOR, KIND_WELCOME_RUMOR,
    MarmotConvergenceRelease, MarmotDiagnosticsSnapshot, MarmotDrainedEffects, MarmotGroupAlert,
    MarmotGroupSummary, MarmotOutboundWelcome, MarmotPairingStatus, MarmotPendingWelcomeInfo,
    MarmotPreparedGroupAvatar, MarmotPreparedRatchetTreeBlob, MarmotReinitReadiness,
    MarmotRejoinUnwrapped, MarmotWorkerRequest, MarmotWorkerResponse, StagedKeyPackageData,
    StoragePartitionOp, validate_kind_445_tags,
};
use nostrblue_protocol::messaging_types::{ChatFeedType, ChatNotificationMode};

#[cfg(target_arch = "wasm32")]
use super::marmot_engine_client::persist_web_group_messages;
use super::marmot_engine_client::{
    call_marmot_engine, commit_partition_ops, is_engine_loaded_for,
    load_account_partitions_and_messages, persist_chat_messages_delta,
    purge_account_storage as purge_marmot_engine_storage, reset_engine_sync,
};
use crate::platform::{os_notify, secure_storage, spawn as platform_spawn, timestamp};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::{auth_store, dms, nostr_client, publish_queue, relay, signer};

const MAX_MESSAGES_PER_GROUP: usize = 500;
const LEGACY_KP_RELAY_LIST_KIND: u16 = 10051;
/// Relay replay page limit (detects 500-event relay clamping to trigger bounded backfill).
const RELAY_REPLAY_PAGE_LIMIT: usize = 500;
const MAX_SYNC_PAGES_PER_GROUP: usize = 10;
/// Overlap window subtracted from persisted per-`(group, relay)` sync cursors
/// so out-of-order clock skew never drops recent events.
const SYNC_CURSOR_OVERLAP_SECS: u64 = 300;
/// Minimum interval between scheduled MDK maintenance passes (seconds).
const MAINTENANCE_PASS_MIN_INTERVAL_SECS: u64 = 300;
/// Policy A inline-Welcome size threshold (64 KiB, matching MDK
/// `RATCHET_TREE_INLINE_THRESHOLD_BYTES`).
const RATCHET_TREE_INLINE_THRESHOLD_BYTES: usize = 64 * 1024;
/// Maximum NIP-13 proof-of-work difficulty mined for outbound Welcomes
/// (matching MDK `MAX_GIFT_WRAP_POW_DIFFICULTY = 22`).
const MAX_WELCOME_POW_DIFFICULTY: u8 = 22;
/// Reactive PoW escalation ladder when a relay returns `pow:` without naming a
/// specific difficulty threshold.
const WELCOME_POW_LADDER: &[u8] = &[16, 20, MAX_WELCOME_POW_DIFFICULTY];
/// Maximum Blossom upload endpoints for one external ratchet-tree blob (`R5`).
const MAX_RATCHET_TREE_UPLOAD_ENDPOINTS: usize = 2;
/// Maximum `#h` tags placed in a single kind-445 REQ filter per relay
/// (matching MDK's `GROUP_BATCH_ROUTES = 50`).
pub const GROUP_BATCH_ROUTES: usize = 50;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PendingOutboundWelcome {
    id: String,
    mls_group_id_hex: String,
    invited_pubkey_hex: String,
    inbox_urls: Vec<String>,
    #[serde(default)]
    accepted_relays: Vec<String>,
    #[serde(default)]
    welcome_rumor_444: Option<UnsignedEvent>,
    #[serde(default)]
    gift_wrap_event: Option<Event>,
    #[serde(default)]
    rewrap_material_b64: Option<String>,
    #[serde(default)]
    local_id_hex: Option<String>,
    #[serde(default)]
    bound_welcome_id_hex: Option<String>,
    #[serde(default)]
    bound_welcome_delivered: bool,
    #[serde(default)]
    last_pow_difficulty: u8,
    #[serde(default)]
    attempts: u32,
    #[serde(default)]
    next_retry_at: u64,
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
static IN_FLIGHT_WELCOMES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static SEEN_EVENTS: OnceLock<Mutex<BoundedSeenSet<String>>> = OnceLock::new();
static MESSAGES_SAVE_GEN: AtomicU64 = AtomicU64::new(0);
static LAST_WRITTEN_MESSAGES_GEN: AtomicU64 = AtomicU64::new(0);
static INIT_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static MESSAGES_WRITE_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static OUTBOUND_WELCOMES_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static FLUSH_OUTBOUND_WELCOMES_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static GROUP_COMMIT_LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();
static ARMED_CONVERGENCE_TIMERS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static LAST_MAINTENANCE_PASS_SECS: AtomicU64 = AtomicU64::new(0);
static PAIRING_PEER_KP_CACHE: OnceLock<Mutex<Option<(Event, String)>>> = OnceLock::new();
const DECRYPTED_MEDIA_CACHE_ENTRIES: usize = 32;
const DECRYPTED_MEDIA_CACHE_MAX_ITEM_BYTES: usize = 4 * 1024 * 1024;
type MediaCacheKey = (String, String);
type DecryptedMediaCache = lru::LruCache<MediaCacheKey, Vec<u8>>;
type InFlightMediaLocks = HashMap<MediaCacheKey, Arc<tokio::sync::Mutex<()>>>;
static DECRYPTED_MEDIA_CACHE: OnceLock<Mutex<DecryptedMediaCache>> = OnceLock::new();
static MEDIA_DOWNLOAD_SEMAPHORE: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
static IN_FLIGHT_MEDIA_LOCKS: OnceLock<Mutex<InFlightMediaLocks>> = OnceLock::new();

fn init_mutex() -> &'static tokio::sync::Mutex<()> {
    INIT_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn messages_write_mutex() -> &'static tokio::sync::Mutex<()> {
    MESSAGES_WRITE_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn outbound_welcomes_mutex() -> &'static tokio::sync::Mutex<()> {
    OUTBOUND_WELCOMES_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn flush_outbound_welcomes_mutex() -> &'static tokio::sync::Mutex<()> {
    FLUSH_OUTBOUND_WELCOMES_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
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

fn in_flight_welcomes_lock() -> &'static Mutex<HashSet<String>> {
    IN_FLIGHT_WELCOMES.get_or_init(|| Mutex::new(HashSet::new()))
}

fn seen_events_lock() -> &'static Mutex<BoundedSeenSet<String>> {
    SEEN_EVENTS.get_or_init(|| Mutex::new(BoundedSeenSet::new(SEEN_EVENTS_CAPACITY)))
}

fn armed_convergence_timers_lock() -> &'static Mutex<HashSet<String>> {
    ARMED_CONVERGENCE_TIMERS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn pairing_peer_kp_cache_lock() -> &'static Mutex<Option<(Event, String)>> {
    PAIRING_PEER_KP_CACHE.get_or_init(|| Mutex::new(None))
}

fn decrypted_media_cache_lock() -> &'static Mutex<DecryptedMediaCache> {
    DECRYPTED_MEDIA_CACHE.get_or_init(|| {
        Mutex::new(lru::LruCache::new(
            std::num::NonZeroUsize::new(DECRYPTED_MEDIA_CACHE_ENTRIES)
                .expect("non-zero media cache capacity"),
        ))
    })
}

fn media_download_semaphore() -> &'static Arc<tokio::sync::Semaphore> {
    MEDIA_DOWNLOAD_SEMAPHORE.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(4)))
}

fn media_fetch_lock(key: &(String, String)) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = IN_FLIGHT_MEDIA_LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() > 256 {
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    map.entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn push_group_alert(alert: MarmotGroupAlert) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = MARMOT_GROUP_ALERTS.resolve();
    let gid = alert.mls_group_id_hex.clone();
    let mut list = store.peek_entry(&gid).unwrap_or_default();
    if alert.kind == "hydration_recovered" {
        list.retain(|a| a.kind != "hydration_quarantined");
    } else if !list
        .iter()
        .any(|a| a.kind == alert.kind && a.detail == alert.detail)
    {
        list.push(alert);
        if list.len() > 10 {
            let excess = list.len() - 10;
            list.drain(0..excess);
        }
    }
    store.insert_entry(gid, list);
}

pub fn dismiss_group_alert(mls_group_id_hex: &str, index: usize) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = MARMOT_GROUP_ALERTS.resolve();
    if let Some(mut list) = store.peek_entry(mls_group_id_hex)
        && index < list.len()
    {
        list.remove(index);
        if list.is_empty() {
            store.remove_entry(mls_group_id_hex);
        } else {
            store.insert_entry(mls_group_id_hex.to_string(), list);
        }
    }
}

fn upsert_pending_send(item: MarmotPendingSend) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = MARMOT_PENDING_SENDS.resolve();
    let gid = item.mls_group_id_hex.clone();
    let mut list = store.peek_entry(&gid).unwrap_or_default();
    if let Some(existing) = list.iter_mut().find(|p| p.id == item.id) {
        *existing = item;
    } else {
        list.push(item);
        if list.len() > 32 {
            let excess = list.len() - 32;
            list.drain(0..excess);
        }
    }
    store.insert_entry(gid, list);
}

fn remove_pending_send_by_intent(mls_group_id_hex: &str, intent_id: &str) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = MARMOT_PENDING_SENDS.resolve();
    if let Some(mut list) = store.peek_entry(mls_group_id_hex) {
        let before = list.len();
        list.retain(|p| {
            p.queued_intent_id_hex.as_deref() != Some(intent_id) && p.id != intent_id
        });
        if list.len() != before {
            if list.is_empty() {
                store.remove_entry(mls_group_id_hex);
            } else {
                store.insert_entry(mls_group_id_hex.to_string(), list);
            }
        }
    }
}

fn mark_pending_send_state_by_intent(
    mls_group_id_hex: &str,
    intent_id: &str,
    state: MarmotPendingSendState,
    error: Option<String>,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = MARMOT_PENDING_SENDS.resolve();
    if let Some(mut list) = store.peek_entry(mls_group_id_hex) {
        let mut modified = false;
        for p in &mut list {
            if p.queued_intent_id_hex.as_deref() == Some(intent_id) || p.id == intent_id {
                p.state = state;
                p.error = error.clone();
                modified = true;
            }
        }
        if modified {
            store.insert_entry(mls_group_id_hex.to_string(), list);
        }
    }
}

pub fn discard_pending_send(mls_group_id_hex: &str, send_id: &str) {
    remove_pending_send_by_intent(mls_group_id_hex, send_id);
}

pub async fn retry_pending_send(mls_group_id_hex: &str, send_id: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let pending_entry = MARMOT_PENDING_SENDS
        .resolve()
        .peek_entry(mls_group_id_hex)
        .and_then(|list| list.into_iter().find(|p| p.id == send_id));
    let Some(entry) = pending_entry else {
        return Ok(());
    };
    if let Some(ref intent_id) = entry.queued_intent_id_hex {
        mark_pending_send_state_by_intent(
            mls_group_id_hex,
            intent_id,
            MarmotPendingSendState::AcceptedPending,
            None,
        );
        if let Ok(MarmotWorkerResponse::Mutation(m)) =
            call_marmot_engine(MarmotWorkerRequest::RetryQueuedOutboundIntent {
                mls_group_id_hex: mls_group_id_hex.to_string(),
                intent_id_hex: intent_id.clone(),
            })
            .await
        {
            commit_partition_ops(&pubkey_hex, &m.partition_ops).await?;
        }
        arm_convergence_timer(
            pubkey_hex,
            mls_group_id_hex.to_string(),
            session_gen,
        );
    }
    Ok(())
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
    LAST_MAINTENANCE_PASS_SECS.store(0, Ordering::Relaxed);
    reset_engine_sync();
    if let Ok(mut loaded) = loaded_pubkey_lock().lock() {
        *loaded = None;
    }
    if let Ok(mut handled) = handled_welcomes_lock().lock() {
        handled.clear();
    }
    if let Ok(mut in_flight) = in_flight_welcomes_lock().lock() {
        in_flight.clear();
    }
    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.clear();
    }
    if let Ok(mut timers) = armed_convergence_timers_lock().lock() {
        timers.clear();
    }
    if let Ok(mut kp_cache) = pairing_peer_kp_cache_lock().lock() {
        *kp_cache = None;
    }
    if let Ok(mut media_cache) = decrypted_media_cache_lock().lock() {
        media_cache.clear();
    }
    if let Some(locks) = IN_FLIGHT_MEDIA_LOCKS.get()
        && let Ok(mut map) = locks.lock()
    {
        map.clear();
    }
    *MARMOT_GROUPS.write() = Vec::new();
    if dioxus::core::Runtime::try_current().is_some() {
        MARMOT_MESSAGES.resolve().clear_entries();
        MARMOT_GROUP_ALERTS.resolve().clear_entries();
        MARMOT_PENDING_SENDS.resolve().clear_entries();
        *MARMOT_MESSAGES_REVISION.write() = 0;
    }
    *MARMOT_PENDING_WELCOMES.write() = Vec::new();
    *MARMOT_KEY_PACKAGE_REF.write() = None;
    *ACTIVE_MLS_GROUP.write() = None;
    *MARMOT_PAIRING_STATUS.write() = None;
}

/// Reset in-memory Marmot signals synchronously if `pubkey_hex` matches the
/// currently loaded account (safe to invoke from `account_purge_sync`).
pub fn reset_if_active(pubkey_hex: &str) {
    let matches_loaded = loaded_pubkey_lock()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|p| p.eq_ignore_ascii_case(pubkey_hex)))
        .unwrap_or(false);
    if matches_loaded || is_engine_loaded_for(pubkey_hex) {
        if dioxus::core::Runtime::try_current().is_some() {
            reset();
        } else {
            LAST_MAINTENANCE_PASS_SECS.store(0, Ordering::Relaxed);
            reset_engine_sync();
            if let Ok(mut loaded) = loaded_pubkey_lock().lock() {
                *loaded = None;
            }
            if let Ok(mut kp_cache) = pairing_peer_kp_cache_lock().lock() {
                *kp_cache = None;
            }
            if let Ok(mut media_cache) = decrypted_media_cache_lock().lock() {
                media_cache.clear();
            }
        }
    }
}

/// Permanently wipe persisted Marmot MLS storage (native SQLite, `-wal`/`-shm`,
/// and DEK, plus Web IndexedDB partitions and message blobs) for `pubkey_hex`,
/// and publish best-effort NIP-09 `kind 5` KeyPackage slot deletions (`a` +
/// `k:30443`) when the active signer matches `pubkey_hex` so peers stop
/// encrypting Welcomes to the wiped device.
pub async fn purge_account_marmot_storage(pubkey_hex: &str) {
    let pk_lower = pubkey_hex.trim().to_ascii_lowercase();
    if pk_lower.is_empty() {
        return;
    }
    // Best-effort NIP-09 kind-5 slot deletion when the wiped account is the
    // currently active signed-in session.
    let active_matches = auth_store::get_pubkey()
        .is_some_and(|active| active.eq_ignore_ascii_case(&pk_lower));
    if active_matches
        && is_engine_loaded_for(&pk_lower)
        && let Ok(our_pk) = PublicKey::parse(&pk_lower)
        && let Ok(MarmotWorkerResponse::OwnedKeyPackageSlots { slot_ids }) =
            call_marmot_engine(MarmotWorkerRequest::ListOwnedKeyPackageSlots).await
        && !slot_ids.is_empty()
    {
        let mut req = EventDeletionRequest::new().reason("Device Marmot key store wiped");
        for slot_id in slot_ids {
            let coord = Coordinate::new(Kind::Custom(KIND_KEY_PACKAGE), our_pk)
                .identifier(slot_id);
            req = req.coordinate(coord);
        }
        let builder = req
            .into_event_builder()
            .tag(Tag::custom("k", [KIND_KEY_PACKAGE.to_string()]));
        if let Ok(signed) = publish_queue::signing::sign_event_builder(builder).await {
            let relays = fallback_group_relays();
            let _ = nostr_client::send_presigned_event_confirmed_with_timeout(
                signed,
                relays,
                Duration::from_secs(4),
            )
            .await;
        }
    }

    if let Err(e) = purge_marmot_engine_storage(&pk_lower).await {
        log::warn!("Failed purging Marmot storage for {pk_lower}: {e}");
    }
}

// ---------------------------------------------------------------------------
// Message persistence (native SQLite delta + Web encrypted blob)
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
fn collect_web_touched_messages(
    upserts: &[DecryptedMarmotMessage],
    delete_message: &Option<(String, String)>,
    delete_group: &Option<String>,
    prune_before_secs: Option<u64>,
) -> (Vec<(String, Vec<DecryptedMarmotMessage>)>, Vec<String>) {
    let mut touched_gids: BTreeSet<String> = BTreeSet::new();
    for m in upserts {
        touched_gids.insert(m.mls_group_id_hex.clone());
    }
    if let Some((gid, _)) = delete_message {
        touched_gids.insert(gid.clone());
    }
    let mut deleted_groups = Vec::new();
    if let Some(gid) = delete_group {
        deleted_groups.push(gid.clone());
        touched_gids.remove(gid);
    }
    if prune_before_secs.is_some() {
        for g in MARMOT_GROUPS.peek().iter() {
            if !deleted_groups.contains(&g.mls_group_id_hex) {
                touched_gids.insert(g.mls_group_id_hex.clone());
            }
        }
    }
    let store = MARMOT_MESSAGES.resolve();
    let updated: Vec<(String, Vec<DecryptedMarmotMessage>)> = touched_gids
        .into_iter()
        .map(|gid| {
            let msgs = store.peek_entry(&gid).unwrap_or_default();
            (gid, msgs)
        })
        .collect();
    (updated, deleted_groups)
}

async fn persist_messages_change(
    pubkey_hex: &str,
    upserts: Vec<DecryptedMarmotMessage>,
    delete_message: Option<(String, String)>,
    delete_group: Option<String>,
    prune_before_secs: Option<u64>,
) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    let web_delta =
        collect_web_touched_messages(&upserts, &delete_message, &delete_group, prune_before_secs);

    persist_chat_messages_delta(
        pubkey_hex,
        upserts,
        delete_message,
        delete_group,
        prune_before_secs,
    )
    .await?;
    #[cfg(target_arch = "wasm32")]
    {
        let (updated, deleted) = web_delta;
        if !updated.is_empty() || !deleted.is_empty() {
            let _write_guard = messages_write_mutex().lock().await;
            persist_web_group_messages(pubkey_hex, updated, deleted).await?;
        }
        let _ = (&MESSAGES_SAVE_GEN, &LAST_WRITTEN_MESSAGES_GEN, &messages_storage_key);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (
            &messages_write_mutex,
            &MESSAGES_SAVE_GEN,
            &LAST_WRITTEN_MESSAGES_GEN,
            &messages_storage_key,
        );
    }
    Ok(())
}

fn spawn_persist_messages_change(
    pubkey_hex: String,
    upserts: Vec<DecryptedMarmotMessage>,
    delete_message: Option<(String, String)>,
    delete_group: Option<String>,
    prune_before_secs: Option<u64>,
) {
    platform_spawn::spawn_detached(async move {
        if let Err(e) = persist_messages_change(
            &pubkey_hex,
            upserts,
            delete_message,
            delete_group,
            prune_before_secs,
        )
        .await
        {
            log::error!("Failed persisting Marmot messages: {e}");
        }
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
        let mut updated = false;
        if existing.invalidated != msg.invalidated {
            existing.invalidated = msg.invalidated;
            updated = true;
        }
        if existing.outer_event_id.is_empty() && !msg.outer_event_id.is_empty() {
            existing.outer_event_id = msg.outer_event_id;
            existing.epoch = msg.epoch;
            existing.expires_at = msg.expires_at;
            existing.retention_seconds = msg.retention_seconds;
            if existing.media_secret_hex.is_none() {
                existing.media_secret_hex = msg.media_secret_hex;
            }
            if existing.content.is_empty() && !msg.content.is_empty() {
                existing.content = msg.content;
            }
            if existing.tags.is_empty() && !msg.tags.is_empty() {
                existing.tags = msg.tags;
            }
            updated = true;
        }
        if updated {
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
            persist_messages_change(
                &pubkey_hex,
                Vec::new(),
                Some((mls_group_id_hex.to_string(), target_event_id.to_string())),
                None,
                None,
            )
            .await?;
        }
    }
    Ok(())
}

/// Inspect a peer's published KeyPackages (`kind 30443` / fallback `443`) using
/// MDK TLS `key_package_metadata` parsing + NIP-09 `kind 5` deletion filtering
/// and summarize device/post-quantum readiness for the composer UI.
pub async fn fetch_peer_kp_status(pubkey_hex: &str) -> Result<MarmotPeerKpStatus, String> {
    let pk = PublicKey::parse(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let now = timestamp::now_secs();
    let (kp_events, deletion_events, lookup_incomplete) =
        fetch_peer_key_packages_raw(&client, pk).await;
    let inspected = match call_marmot_engine(MarmotWorkerRequest::InspectPeerKeyPackages {
        candidates: kp_events,
        deletion_events,
        now_secs: now,
    })
    .await?
    {
        MarmotWorkerResponse::InspectedPeerKeyPackages(summary) => summary,
        _ => return Err("Unexpected response from Marmot InspectPeerKeyPackages".to_string()),
    };
    let availability = if inspected.valid_count > 0 {
        PeerKpAvailability::Ready
    } else if lookup_incomplete {
        PeerKpAvailability::LookupIncomplete
    } else if inspected.legacy_or_obsolete_count > 0 {
        PeerKpAvailability::ObsoleteOnly
    } else if inspected.incompatible_count > 0 {
        PeerKpAvailability::Incompatible
    } else {
        PeerKpAvailability::NotFound
    };
    Ok(MarmotPeerKpStatus {
        pubkey_hex: pk.to_hex(),
        valid_count: inspected.valid_count,
        has_post_quantum: inspected.has_post_quantum,
        has_classical: inspected.has_classical,
        device_count: inspected.device_count,
        all_devices_pq: inspected.all_devices_pq,
        availability,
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
        if let Err(e) =
            persist_messages_change(&pubkey_hex, Vec::new(), None, None, Some(now)).await
        {
            log::error!("Failed persisting expired Marmot message sweep: {e}");
        }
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

async fn upsert_pending_outbound_welcome(pubkey_hex: &str, welcome: PendingOutboundWelcome) {
    let _guard = outbound_welcomes_mutex().lock().await;
    let mut list = load_pending_outbound_welcomes(pubkey_hex).await;
    if let Some(existing) = list.iter_mut().find(|w| w.id == welcome.id) {
        *existing = welcome;
    } else {
        list.push(welcome);
        if list.len() > 64 {
            let excess = list.len() - 64;
            list.drain(0..excess);
        }
    }
    save_pending_outbound_welcomes(pubkey_hex, &list).await;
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

fn welcome_retry_backoff_secs(attempts: u32) -> u64 {
    let shift = attempts.saturating_sub(1).min(8);
    15u64.saturating_mul(1u64 << shift).min(3_600)
}

fn next_welcome_pow_target(current: u8, requested: Option<u8>) -> Option<u8> {
    if let Some(req) = requested {
        if req > MAX_WELCOME_POW_DIFFICULTY {
            return None;
        }
        return (req > current).then_some(req);
    }
    WELCOME_POW_LADDER
        .iter()
        .copied()
        .find(|&step| step > current)
}

/// Attempt confirmed delivery of one durable [`PendingOutboundWelcome`] across
/// its unacknowledged inbox relays, pre-checking cached NIP-11 / learned PoW
/// hints and performing bounded reactive PoW escalation (`[16, 20, 22]`)
/// off-UI-thread via `RewrapWelcomeWithPow` without re-prompting `BlueSigner`.
///
/// Returns `(fully_delivered, any_accepted_this_pass, last_error)`.
async fn publish_pending_welcome_with_pow(
    pubkey_hex: &str,
    item: &mut PendingOutboundWelcome,
    session_gen: u64,
) -> (bool, bool, Option<String>) {
    let remaining_urls: Vec<String> = item
        .inbox_urls
        .iter()
        .filter(|u| !item.accepted_relays.contains(u))
        .cloned()
        .collect();
    if remaining_urls.is_empty() {
        if !item.bound_welcome_delivered
            && auth_store::session_current(session_gen)
            && let Some(welcome_id_hex) = item.bound_welcome_id_hex.clone()
            && let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::MarkOutboundWelcomeDelivered {
                    welcome_id_hex,
                })
                .await
        {
            if let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                log::error!(
                    "Failed persisting MarkOutboundWelcomeDelivered for {}: {e}",
                    item.id
                );
            } else {
                item.bound_welcome_delivered = true;
            }
        }
        return (true, true, None);
    }

    // Ensure the outer gift wrap + reusable seal/rewrap material exist once.
    if item.gift_wrap_event.is_none() {
        let Some(ref rumor_444) = item.welcome_rumor_444 else {
            return (
                false,
                false,
                Some("Pending Welcome missing both gift_wrap_event and rumor_444".to_string()),
            );
        };
        let Ok(peer_pk) = PublicKey::parse(&item.invited_pubkey_hex) else {
            return (false, false, Some("Invalid Welcome recipient pubkey".to_string()));
        };
        let Some(active_signer) = signer::get_signer().map(|s| s.as_nostr_signer()) else {
            return (
                false,
                false,
                Some("No active signer available to seal Welcome".to_string()),
            );
        };
        match signer::gift_wrap_with_seal(&*active_signer, peer_pk, rumor_444.clone()).await {
            Ok((wrap, seal)) => {
                item.gift_wrap_event = Some(wrap);
                item.rewrap_material_b64 = Some(BASE64_STD.encode(seal.as_json().as_bytes()));
            }
            Err(e) => {
                return (
                    false,
                    false,
                    Some(format!("Failed NIP-59 gift-wrapping Welcome: {e}")),
                );
            }
        }
    }

    if !auth_store::session_current(session_gen) {
        return (false, false, Some("Account session changed".to_string()));
    }

    // Bind main-thread-sealed classical (`kind 444`) Welcomes onto MDK's
    // `UnsealedWelcome` row so any attached `0xF2E1` ratchet-tree blob
    // atomically transitions to `Released` and MDK tracks delivery custody.
    if item.bound_welcome_id_hex.is_none()
        && let (Some(local_id_hex), Some(wrap)) =
            (item.local_id_hex.clone(), item.gift_wrap_event.clone())
    {
        let wrap_id_hex = wrap.id.to_hex();
        match call_marmot_engine(MarmotWorkerRequest::BindSealedWelcome {
            local_id_hex,
            recipient_pubkey_hex: item.invited_pubkey_hex.clone(),
            gift_wrap_event: wrap,
            rewrap_material_b64: item.rewrap_material_b64.clone(),
            now_secs: timestamp::now_secs(),
        })
        .await
        {
            Ok(MarmotWorkerResponse::Mutation(m)) => {
                if let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                    log::error!(
                        "Failed persisting BindSealedWelcome for {}: {e}",
                        item.id
                    );
                } else {
                    item.bound_welcome_id_hex = Some(wrap_id_hex);
                }
            }
            Ok(_) => {
                log::warn!("Unexpected response from Marmot BindSealedWelcome");
            }
            Err(e) => {
                log::warn!("Marmot BindSealedWelcome failed for {}: {e}", item.id);
            }
        }
    }

    // Pre-check cached NIP-11 & learned PoW requirements across remaining relays.
    relay::nip11_info::ensure_nip11_for(remaining_urls.clone());
    let precheck_pow = remaining_urls
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
        .filter_map(|parsed| relay::nip11_info::min_pow_difficulty_for(&parsed))
        .filter(|&bits| bits <= MAX_WELCOME_POW_DIFFICULTY)
        .max()
        .unwrap_or(0);
    if precheck_pow > item.last_pow_difficulty
        && let (Some(base_wrap), Some(rewrap_b64)) = (
            item.gift_wrap_event.as_ref(),
            item.rewrap_material_b64.as_deref(),
        )
        && let Ok(MarmotWorkerResponse::RewrappedWelcome { gift_wrap_event }) =
            call_marmot_engine(MarmotWorkerRequest::RewrapWelcomeWithPow {
                recipient_pubkey_hex: item.invited_pubkey_hex.clone(),
                base_gift_wrap_json: base_wrap.as_json(),
                rewrap_material_b64: rewrap_b64.to_string(),
                pow_difficulty: precheck_pow,
                now_secs: timestamp::now_secs(),
            })
            .await
    {
        item.gift_wrap_event = Some(gift_wrap_event);
        item.last_pow_difficulty = precheck_pow;
    }

    let mut pending_targets = remaining_urls;
    let mut any_accepted = false;
    let mut last_err: Option<String> = None;

    for escalation_step in 0..=WELCOME_POW_LADDER.len() {
        if !auth_store::session_current(session_gen) || pending_targets.is_empty() {
            break;
        }
        let Some(wrap_ev) = item.gift_wrap_event.clone() else {
            break;
        };
        let classified = match nostr_client::send_presigned_event_confirmed_classified(
            wrap_ev,
            pending_targets.clone(),
            Duration::from_secs(10),
            Duration::from_secs(10),
            false,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                last_err = Some(e);
                break;
            }
        };

        let mut pow_rejected_relays: Vec<String> = Vec::new();
        let mut max_requested_pow: Option<u8> = None;
        for (url, outcome) in &classified.per_relay {
            match outcome {
                nostr_client::RelayDeliveryOutcome::Accepted => {
                    any_accepted = true;
                    if !item.accepted_relays.contains(url) {
                        item.accepted_relays.push(url.clone());
                    }
                }
                nostr_client::RelayDeliveryOutcome::Rejected {
                    reason,
                    required_pow,
                } => {
                    if required_pow.is_some()
                        || relay::refusal::is_pow_rejection_message(reason)
                    {
                        pow_rejected_relays.push(url.clone());
                        if let Some(bits) = required_pow {
                            max_requested_pow =
                                Some(max_requested_pow.map_or(*bits, |prev| prev.max(*bits)));
                        }
                    } else {
                        last_err = Some(format!("{url}: rejected ({reason})"));
                    }
                }
                nostr_client::RelayDeliveryOutcome::Ambiguous { reason } => {
                    last_err = Some(format!("{url}: {reason}"));
                }
            }
        }

        if pow_rejected_relays.is_empty() || escalation_step == WELCOME_POW_LADDER.len() {
            if !pow_rejected_relays.is_empty() {
                last_err = Some(format!(
                    "Inbox relay requires NIP-13 PoW above cap ({MAX_WELCOME_POW_DIFFICULTY} bits)"
                ));
            }
            break;
        }

        let Some(next_pow) = next_welcome_pow_target(item.last_pow_difficulty, max_requested_pow)
        else {
            last_err = Some(format!(
                "Inbox relay requires NIP-13 PoW above cap ({MAX_WELCOME_POW_DIFFICULTY} bits)"
            ));
            break;
        };
        let (Some(base_wrap), Some(rewrap_b64)) = (
            item.gift_wrap_event.as_ref(),
            item.rewrap_material_b64.as_deref(),
        ) else {
            last_err = Some("Welcome cannot be re-wrapped for PoW (missing seal material)".into());
            break;
        };
        match call_marmot_engine(MarmotWorkerRequest::RewrapWelcomeWithPow {
            recipient_pubkey_hex: item.invited_pubkey_hex.clone(),
            base_gift_wrap_json: base_wrap.as_json(),
            rewrap_material_b64: rewrap_b64.to_string(),
            pow_difficulty: next_pow,
            now_secs: timestamp::now_secs(),
        })
        .await
        {
            Ok(MarmotWorkerResponse::RewrappedWelcome { gift_wrap_event }) => {
                item.gift_wrap_event = Some(gift_wrap_event);
                item.last_pow_difficulty = next_pow;
                pending_targets = pow_rejected_relays;
            }
            Ok(_) => {
                last_err = Some("Unexpected response from Marmot RewrapWelcomeWithPow".into());
                break;
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }

    let fully_delivered = item
        .inbox_urls
        .iter()
        .all(|u| item.accepted_relays.contains(u));
    let any_accepted_ever = any_accepted || !item.accepted_relays.is_empty();
    if any_accepted_ever
        && !item.bound_welcome_delivered
        && auth_store::session_current(session_gen)
        && let Some(welcome_id_hex) = item.bound_welcome_id_hex.clone()
    {
        match call_marmot_engine(MarmotWorkerRequest::MarkOutboundWelcomeDelivered {
            welcome_id_hex,
        })
        .await
        {
            Ok(MarmotWorkerResponse::Mutation(m)) => {
                if let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                    log::error!(
                        "Failed persisting MarkOutboundWelcomeDelivered for {}: {e}",
                        item.id
                    );
                } else {
                    item.bound_welcome_delivered = true;
                }
            }
            Ok(_) => {
                log::warn!("Unexpected response from Marmot MarkOutboundWelcomeDelivered");
            }
            Err(e) => {
                log::warn!(
                    "Marmot MarkOutboundWelcomeDelivered failed for {}: {e}",
                    item.id
                );
            }
        }
    }
    (fully_delivered, any_accepted_ever, last_err)
}

async fn flush_pending_outbound_welcomes(session_gen: u64) {
    let _flush_guard = flush_outbound_welcomes_mutex().lock().await;
    if !auth_store::session_current(session_gen) {
        return;
    }
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return;
    };
    let now = timestamp::now_secs();

    // Recover any MDK-owed sealed Welcomes (from cold restarts or prior
    // crashes after commit confirmation) before draining the retry queue.
    if let Ok(MarmotWorkerResponse::OutstandingSentWelcomes {
        welcomes: mdk_owed,
        partition_ops,
    }) = call_marmot_engine(MarmotWorkerRequest::ListOutstandingSentWelcomes { now_secs: now }).await
    {
        if !partition_ops.is_empty()
            && let Err(e) = commit_partition_ops(&pubkey_hex, &partition_ops).await
        {
            log::error!("Failed persisting ListOutstandingSentWelcomes partitions: {e}");
        }
        if !mdk_owed.is_empty()
            && auth_store::session_current(session_gen)
            && let Some(client) = nostr_client::get_client()
        {
            let existing_bound_ids: HashSet<String> = {
                let _guard = outbound_welcomes_mutex().lock().await;
                load_pending_outbound_welcomes(&pubkey_hex)
                    .await
                    .into_iter()
                    .flat_map(|w| {
                        let mut ids = Vec::new();
                        if let Some(bid) = w.bound_welcome_id_hex {
                            ids.push(bid);
                        }
                        if let Some(ev) = w.gift_wrap_event {
                            ids.push(ev.id.to_hex());
                        }
                        ids
                    })
                    .collect()
            };
            for ow in mdk_owed {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                if existing_bound_ids.contains(&ow.welcome_id_hex) {
                    continue;
                }
                let Ok(peer_pk) = PublicKey::parse(&ow.recipient_pubkey_hex) else {
                    continue;
                };
                let inbox_urls: Vec<String> = dms::inbox_relay_urls_for(&client, peer_pk)
                    .await
                    .into_iter()
                    .map(|u| u.to_string())
                    .collect();
                if inbox_urls.is_empty() {
                    continue;
                }
                let item = PendingOutboundWelcome {
                    id: format!("mdk:{}", ow.welcome_id_hex),
                    mls_group_id_hex: ow.mls_group_id_hex,
                    invited_pubkey_hex: ow.recipient_pubkey_hex,
                    inbox_urls,
                    accepted_relays: Vec::new(),
                    welcome_rumor_444: None,
                    gift_wrap_event: Some(ow.gift_wrap_event),
                    rewrap_material_b64: ow.rewrap_material_b64,
                    local_id_hex: None,
                    bound_welcome_id_hex: Some(ow.welcome_id_hex),
                    bound_welcome_delivered: false,
                    last_pow_difficulty: 0,
                    attempts: 0,
                    next_retry_at: 0,
                    created_at: now,
                };
                upsert_pending_outbound_welcome(&pubkey_hex, item).await;
            }
        }
    }

    let pending = {
        let _guard = outbound_welcomes_mutex().lock().await;
        load_pending_outbound_welcomes(&pubkey_hex).await
    };
    if pending.is_empty() {
        return;
    }

    let mut removed_ids: HashSet<String> = HashSet::new();
    let mut updated_by_id: HashMap<String, PendingOutboundWelcome> = HashMap::new();

    for mut item in pending {
        if !auth_store::session_current(session_gen) {
            break;
        }
        if now.saturating_sub(item.created_at) > 7 * 24 * 60 * 60 {
            removed_ids.insert(item.id);
            continue;
        }
        if item.next_retry_at > now {
            continue;
        }
        let (fully_delivered, _, _) =
            publish_pending_welcome_with_pow(&pubkey_hex, &mut item, session_gen).await;
        if fully_delivered {
            removed_ids.insert(item.id);
        } else {
            item.attempts = item.attempts.saturating_add(1);
            item.next_retry_at = now.saturating_add(welcome_retry_backoff_secs(item.attempts));
            updated_by_id.insert(item.id.clone(), item);
        }
    }

    if (!removed_ids.is_empty() || !updated_by_id.is_empty())
        && auth_store::session_current(session_gen)
    {
        // Re-read under `outbound_welcomes_mutex()` and merge deltas so any
        // Welcomes concurrently queued by `deliver_outbound_welcomes` during
        // network delivery are never clobbered.
        let _guard = outbound_welcomes_mutex().lock().await;
        let mut current = load_pending_outbound_welcomes(&pubkey_hex).await;
        current.retain(|w| !removed_ids.contains(&w.id));
        for existing in &mut current {
            if let Some(updated) = updated_by_id.remove(&existing.id) {
                for relay in updated.accepted_relays {
                    if !existing.accepted_relays.contains(&relay) {
                        existing.accepted_relays.push(relay);
                    }
                }
                if updated.gift_wrap_event.is_some() {
                    existing.gift_wrap_event = updated.gift_wrap_event;
                }
                if updated.rewrap_material_b64.is_some() {
                    existing.rewrap_material_b64 = updated.rewrap_material_b64;
                }
                if updated.bound_welcome_id_hex.is_some() {
                    existing.bound_welcome_id_hex = updated.bound_welcome_id_hex;
                }
                existing.bound_welcome_delivered |= updated.bound_welcome_delivered;
                existing.last_pow_difficulty =
                    existing.last_pow_difficulty.max(updated.last_pow_difficulty);
                existing.attempts = existing.attempts.max(updated.attempts);
                existing.next_retry_at = existing.next_retry_at.max(updated.next_retry_at);
            }
        }
        save_pending_outbound_welcomes(&pubkey_hex, &current).await;
    }
}

/// Deliver a batch of MDK [`MarmotOutboundWelcome`] entries (`PreWrapped` PQ
/// `kind 442` and `ClassicalRumor` `kind 444`) with unified durable per-relay
/// tracking, confirmed relay delivery, exponential backoff, and off-UI-thread
/// reactive NIP-13 PoW escalation.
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
    let owner_pk_hex = active_pubkey_hex()?;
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

        let mut pending_item = match welcome {
            MarmotOutboundWelcome::PreWrapped {
                gift_wrap_event,
                local_id_hex,
                rewrap_material_b64,
                ..
            } => {
                let bound_id = gift_wrap_event.id.to_hex();
                PendingOutboundWelcome {
                    id: format!("pq:{mls_group_id_hex}:{local_id_hex}"),
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    invited_pubkey_hex: recipient_hex,
                    inbox_urls,
                    accepted_relays: Vec::new(),
                    welcome_rumor_444: None,
                    gift_wrap_event: Some(gift_wrap_event),
                    rewrap_material_b64,
                    local_id_hex: Some(local_id_hex),
                    bound_welcome_id_hex: Some(bound_id),
                    bound_welcome_delivered: false,
                    last_pow_difficulty: 0,
                    attempts: 0,
                    next_retry_at: 0,
                    created_at: now,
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
                PendingOutboundWelcome {
                    id: pending_id,
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    invited_pubkey_hex: recipient_hex,
                    inbox_urls,
                    accepted_relays: Vec::new(),
                    welcome_rumor_444: Some(rumor_444),
                    gift_wrap_event: None,
                    rewrap_material_b64: None,
                    local_id_hex: Some(local_id_hex),
                    bound_welcome_id_hex: None,
                    bound_welcome_delivered: false,
                    last_pow_difficulty: 0,
                    attempts: 0,
                    next_retry_at: 0,
                    created_at: now,
                }
            }
        };

        // Persist durably BEFORE network publish so crashes or partial relay
        // outages never lose either PQ `442` or Classical `444` Welcomes.
        upsert_pending_outbound_welcome(&owner_pk_hex, pending_item.clone()).await;

        let (fully_delivered, any_accepted, err_opt) =
            publish_pending_welcome_with_pow(&owner_pk_hex, &mut pending_item, session_gen).await;
        if any_accepted {
            delivered += 1;
        }
        if let Some(e) = err_opt {
            log::warn!(
                "Outbound Welcome {} delivery note: {e}",
                pending_item.id
            );
            last_err = Some(e);
        }
        if fully_delivered {
            remove_pending_outbound_welcome(&owner_pk_hex, &pending_item.id).await;
        } else {
            pending_item.attempts = pending_item.attempts.saturating_add(1);
            pending_item.next_retry_at =
                now.saturating_add(welcome_retry_backoff_secs(pending_item.attempts));
            upsert_pending_outbound_welcome(&owner_pk_hex, pending_item).await;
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

/// Apply the refreshed `MarmotInitResult` returned by cross-tab `ReloadPartitions`
/// on Web WASM so updated groups, pending Welcomes, handled IDs, KeyPackage refs,
/// and drained effects are never discarded.
#[cfg(target_arch = "wasm32")]
pub(super) async fn apply_reloaded_init_result(
    pubkey_hex: &str,
    init_res: nostrblue_protocol::marmot_types::MarmotInitResult,
) {
    let session_gen = auth_store::session_generation();
    if !active_pubkey_hex()
        .is_ok_and(|active| active.eq_ignore_ascii_case(pubkey_hex))
    {
        return;
    }
    refresh_group_signal(init_res.groups);
    refresh_pending_welcomes_signal(init_res.pending_welcomes);
    if let Ok(mut handled) = handled_welcomes_lock().lock() {
        for id in init_res.handled_welcome_ids {
            handled.insert(id);
        }
    }
    if let Some(kp_ref) = init_res.active_kp_ref_hex {
        *MARMOT_KEY_PACKAGE_REF.write() = Some(kp_ref);
    }
    Box::pin(apply_drained_effects(
        pubkey_hex,
        init_res.effects,
        false,
        session_gen,
    ))
    .await;
}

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

    let messages_persisted = if !changed_messages.is_empty() {
        match persist_messages_change(pubkey_hex, changed_messages, None, None, None).await {
            Ok(()) => true,
            Err(e) => {
                log::error!("Failed persisting decrypted Marmot messages: {e}");
                false
            }
        }
    } else {
        true
    };

    // Acknowledge durable MDK `pending_application_events` ONLY after the host
    // has durably persisted every decrypted message / join row they produced.
    if messages_persisted
        && !effects.pending_app_event_ids.is_empty()
        && auth_store::session_current(session_gen)
    {
        match call_marmot_engine(MarmotWorkerRequest::AcknowledgePendingApplicationEvents {
            ids: effects.pending_app_event_ids,
        })
        .await
        {
            Ok(MarmotWorkerResponse::Mutation(m)) => {
                if let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                    log::error!(
                        "Failed persisting AcknowledgePendingApplicationEvents: {e}"
                    );
                }
            }
            Ok(_) => {
                log::warn!("Unexpected response from Marmot AcknowledgePendingApplicationEvents");
            }
            Err(e) => {
                log::warn!("Marmot AcknowledgePendingApplicationEvents failed: {e}");
            }
        }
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

    // 3b. Dispatch protocol-level auto application messages (`460` private KP
    //     hand-off, `461` sibling Welcome, `463` ReInit KP offer).
    //     `461` sibling Welcomes require confirmed relay publication BEFORE
    //     calling `MarkSiblingWelcomeDelivered` (or `MarkSiblingWelcomeSendFailed`
    //     on publish failure so MDK immediately re-arms retry).
    let mut sibling_carriers: HashMap<
        String,
        nostrblue_protocol::marmot_types::MarmotSiblingWelcomeCarrierRef,
    > = effects
        .auto_sibling_welcome_carriers
        .into_iter()
        .map(|c| (c.outer_event_id_hex.clone(), c))
        .collect();
    for (outer_ev, mut relays) in effects.auto_app_messages {
        if relays.is_empty() {
            relays = fallback_group_relays();
        }
        let outer_id_hex = outer_ev.id.to_hex();
        if let Some(carrier_ref) = sibling_carriers.remove(&outer_id_hex) {
            let pk = pubkey_hex.to_string();
            platform_spawn::spawn_forever_catch_unwind("marmot_sibling_welcome_publish", async move {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                let accepted =
                    nostr_client::send_presigned_event_confirmed(outer_ev, relays)
                        .await
                        .is_ok_and(|r| r.is_success());
                if !auth_store::session_current(session_gen) {
                    return;
                }
                if accepted {
                    if let Ok(mut seen) = seen_events_lock().lock() {
                        seen.insert(outer_id_hex);
                    }
                    match call_marmot_engine(MarmotWorkerRequest::MarkSiblingWelcomeDelivered {
                        owed_id_hex: carrier_ref.owed_id_hex,
                        carrier_hex: carrier_ref.carrier_hex,
                    })
                    .await
                    {
                        Ok(MarmotWorkerResponse::Mutation(m)) => {
                            if let Err(e) = commit_partition_ops(&pk, &m.partition_ops).await {
                                log::error!(
                                    "Failed persisting MarkSiblingWelcomeDelivered: {e}"
                                );
                            }
                        }
                        Ok(_) => {
                            log::warn!("Unexpected response from Marmot MarkSiblingWelcomeDelivered");
                        }
                        Err(e) => {
                            log::warn!("Marmot MarkSiblingWelcomeDelivered failed: {e}");
                        }
                    }
                } else {
                    match call_marmot_engine(MarmotWorkerRequest::MarkSiblingWelcomeSendFailed {
                        owed_id_hex: carrier_ref.owed_id_hex,
                        carrier_hex: carrier_ref.carrier_hex,
                    })
                    .await
                    {
                        Ok(MarmotWorkerResponse::Mutation(m)) => {
                            if let Err(e) = commit_partition_ops(&pk, &m.partition_ops).await {
                                log::error!(
                                    "Failed persisting MarkSiblingWelcomeSendFailed: {e}"
                                );
                            }
                        }
                        Ok(_) => {
                            log::warn!("Unexpected response from Marmot MarkSiblingWelcomeSendFailed");
                        }
                        Err(e) => {
                            log::warn!("Marmot MarkSiblingWelcomeSendFailed failed: {e}");
                        }
                    }
                }
            });
        } else {
            if let Ok(mut seen) = seen_events_lock().lock() {
                seen.insert(outer_id_hex);
            }
            let _ = publish_queue::enqueue_targeted(
                outer_ev,
                QueueEventType::Group,
                relays,
                HashMap::new(),
            )
            .await;
        }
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
            if let Ok(Some(_summary)) = publish_staged_commit_classified(
                &pk,
                &gid,
                ap.pending_ref,
                ap.commit_event,
                relays,
                ap.welcomes,
                &HashMap::new(),
                session_gen,
            )
            .await
            {
                // Confirmed & drained inside `publish_staged_commit_classified`.
            }
        });
    }

    // 5. Log structured alerts, project into O(1) `MARMOT_GROUP_ALERTS`, and
    //    trigger targeted resyncs when MDK signals `PendingCommitRecovered`,
    //    `GroupHydrationRecovered`, or `TransportObjectResourceRefused`.
    for alert in effects.group_alerts {
        log::warn!(
            "Marmot group {} alert [{}]: {}",
            alert.mls_group_id_hex,
            alert.kind,
            alert.detail
        );
        push_group_alert(alert);
    }
    if !effects.needs_resync_group_ids.is_empty() {
        let resync_gids = effects.needs_resync_group_ids;
        platform_spawn::spawn_forever_catch_unwind("marmot_recovery_resync", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let _ = sync_group_messages_subset(Some(&resync_gids), true).await;
        });
    }

    // 6. Arm per-group convergence timers for groups with buffered/forked state.
    for gid in effects.pending_convergence_groups {
        arm_convergence_timer(pubkey_hex.to_string(), gid, session_gen);
    }

    // 7. On fresh Welcome join, refresh KeyPackage lifecycle health & trigger
    //    post-join sync + MDK-aligned maintenance pass (replacing ad-hoc 10-30s SelfUpdate).
    //    If a freshly joined group is a `0x800e` Device Group, also run an immediate
    //    `SelfUpdate` so the new device's first Commit marks its device link `Made`.
    if !effects.joined_group_ids.is_empty() {
        let joined_device_groups: Vec<String> = MARMOT_GROUPS
            .peek()
            .iter()
            .filter(|g| g.is_device_group && effects.joined_group_ids.contains(&g.mls_group_id_hex))
            .map(|g| g.mls_group_id_hex.clone())
            .collect();
        platform_spawn::spawn_forever_catch_unwind("marmot_post_join_sync", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            if let Err(e) = ensure_key_package_published().await {
                log::warn!("Post-Welcome KeyPackage lifecycle refresh failed: {e}");
            }
            let _ = sync_group_messages().await;
            for dg_id in joined_device_groups {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                if let Err(e) = rotate_group_keys(&dg_id).await {
                    log::warn!("Device group initial SelfUpdate for {dg_id} deferred: {e}");
                }
            }
            run_maintenance_pass_if_due(session_gen, true).await;
        });
    }

    // 8. Execute Phase 2 of any settled `0x8010` ReInit where this device is
    //    `primary_creator` (creates Epoch-1 successor `G_new` and fans out Welcomes).
    for old_gid in effects.owed_reinit_phase2_group_ids {
        platform_spawn::spawn_forever_catch_unwind("marmot_reinit_phase2", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            if let Err(e) = complete_reinit_phase2(&old_gid).await {
                log::warn!("Marmot ReInit Phase 2 for {old_gid} failed: {e}");
            }
        });
    }

    // 9. Complete any admitted `kind 461` sibling Welcomes carrying a `0xF2E1`
    //    external ratchet-tree reference via unauthenticated Blossom download.
    for sib in effects.pending_sibling_ratchet_tree_joins {
        let pk = pubkey_hex.to_string();
        platform_spawn::spawn_forever_catch_unwind("marmot_sibling_rt_join", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let blob_b64 = match download_ratchet_tree_blob(
                &sib.ratchet_tree_urls,
                Some(&sib.ratchet_tree_sha256_hex),
            )
            .await
            {
                Ok(b64) => b64,
                Err(e) => {
                    log::warn!(
                        "Sibling Welcome {} 0xF2E1 ratchet-tree download failed: {e}",
                        sib.message_id_hex
                    );
                    return;
                }
            };
            if !auth_store::session_current(session_gen) {
                return;
            }
            match call_marmot_engine(MarmotWorkerRequest::CompleteSiblingRatchetTreeJoin {
                message_id_hex: sib.message_id_hex.clone(),
                ratchet_tree_blob_b64: blob_b64,
            })
            .await
            {
                Ok(MarmotWorkerResponse::Mutation(m)) => {
                    if !auth_store::session_current(session_gen) {
                        return;
                    }
                    if let Err(e) = commit_partition_ops(&pk, &m.partition_ops).await {
                        log::error!(
                            "Failed persisting CompleteSiblingRatchetTreeJoin for {}: {e}",
                            sib.message_id_hex
                        );
                        return;
                    }
                    if let Some(groups) = m.groups {
                        refresh_group_signal(groups);
                    }
                    Box::pin(apply_drained_effects(&pk, m.effects, notify_live, session_gen)).await;
                }
                Ok(_) => {
                    log::warn!("Unexpected response from Marmot CompleteSiblingRatchetTreeJoin");
                }
                Err(e) => {
                    log::warn!(
                        "Marmot CompleteSiblingRatchetTreeJoin failed for {}: {e}",
                        sib.message_id_hex
                    );
                }
            }
        });
    }
}

/// Publish a staged MLS Commit (`pending_ref`) via typed per-relay confirmation:
/// - Any relay `Accepted` → `ConfirmPublished` + deliver Welcomes.
/// - ALL relays deterministically `Rejected` → `PublishFailed` rollback.
/// - Any `Ambiguous` (`CompletionUnknown`) → perform a bounded relay read-back
///   (`Filter::new().id(commit_id).kind(Kind::MlsGroupMessage)`) before deciding
///   whether the commit landed (`ConfirmPublished`) or can safely roll back
///   (`PublishFailed`).
#[allow(clippy::too_many_arguments)]
async fn publish_staged_commit_classified(
    pubkey_hex: &str,
    mls_group_id_hex: &str,
    pending_ref: u64,
    commit_event: Event,
    mut group_relays: Vec<String>,
    welcomes: Vec<MarmotOutboundWelcome>,
    inbox_overrides: &HashMap<String, Vec<String>>,
    session_gen: u64,
) -> Result<Option<MarmotGroupSummary>, String> {
    if group_relays.is_empty() {
        group_relays = fallback_group_relays();
    }
    let commit_event_id = commit_event.id;
    let commit_id_hex = commit_event_id.to_hex();

    let classified = nostr_client::send_presigned_event_confirmed_classified(
        commit_event,
        group_relays.clone(),
        Duration::from_secs(10),
        Duration::from_secs(10),
        true,
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed during MLS commit".to_string());
    }

    enum CommitDisposition {
        Confirmed,
        Rollback(String),
        Unknown(String),
    }

    let disposition = match classified {
        Ok(res) if res.any_accepted() => CommitDisposition::Confirmed,
        Ok(res) if res.all_deterministically_rejected() => {
            CommitDisposition::Rollback(res.summary_error())
        }
        Ok(res) => {
            // Ambiguous (`CompletionUnknown`): verify via bounded relay read-back
            // before ever rolling back local epoch state!
            let readback_found = verify_commit_present_on_relays(commit_event_id, &group_relays).await;
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed during MLS commit read-back".to_string());
            }
            if readback_found {
                log::info!(
                    "MLS commit {commit_id_hex} recovered via relay read-back after ambiguous publish"
                );
                CommitDisposition::Confirmed
            } else {
                CommitDisposition::Unknown(res.summary_error())
            }
        }
        Err(e) => {
            let readback_found = verify_commit_present_on_relays(commit_event_id, &group_relays).await;
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed during MLS commit read-back".to_string());
            }
            if readback_found {
                CommitDisposition::Confirmed
            } else {
                CommitDisposition::Unknown(e)
            }
        }
    };

    match disposition {
        CommitDisposition::Confirmed => {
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
            commit_partition_ops(pubkey_hex, &commit_res.partition_ops).await?;
            refresh_group_signal(commit_res.groups);
            Box::pin(apply_drained_effects(
                pubkey_hex,
                commit_res.effects,
                false,
                session_gen,
            ))
            .await;
            if !welcomes.is_empty() {
                let _ = deliver_outbound_welcomes(
                    mls_group_id_hex,
                    welcomes,
                    inbox_overrides,
                    session_gen,
                )
                .await;
            }
            Ok(Some(commit_res.summary))
        }
        CommitDisposition::Rollback(detail) => {
            if let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    pending_ref,
                })
                .await
            {
                if let Err(persist_err) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                    log::error!(
                        "Failed persisting PublishFailed rollback for {mls_group_id_hex}: {persist_err}"
                    );
                    return Err(format!(
                        "Group relays rejected the MLS Commit ({detail}); rollback persistence failed: {persist_err}"
                    ));
                }
                if let Some(groups) = m.groups {
                    refresh_group_signal(groups);
                }
            }
            Err(format!("Group relays rejected the MLS Commit: {detail}"))
        }
        CommitDisposition::Unknown(detail) => {
            // Bounded read-back did not find the commit; roll back staged state
            // and immediately schedule a group resync so any late relay delivery
            // converges cleanly without leaving the group wedged in PendingPublish.
            if let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    pending_ref,
                })
                .await
            {
                if let Err(persist_err) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                    log::error!(
                        "Failed persisting PublishFailed unknown-completion rollback for {mls_group_id_hex}: {persist_err}"
                    );
                    return Err(format!(
                        "MLS Commit delivery could not be confirmed ({detail}); rollback persistence failed: {persist_err}"
                    ));
                }
                if let Some(groups) = m.groups {
                    refresh_group_signal(groups);
                }
            }
            let gid_owned = mls_group_id_hex.to_string();
            push_group_alert(MarmotGroupAlert {
                mls_group_id_hex: gid_owned.clone(),
                kind: "completion_unknown".to_string(),
                detail: format!(
                    "Commit delivery could not be confirmed ({detail}); rolled back locally and resyncing."
                ),
                reference_id_hex: Some(commit_id_hex),
                created_at: timestamp::now_secs(),
            });
            platform_spawn::spawn_forever_catch_unwind("marmot_unknown_commit_resync", async move {
                if auth_store::session_current(session_gen) {
                    let _ = sync_group_messages_subset(Some(&[gid_owned]), true).await;
                }
            });
            Err(format!(
                "MLS Commit delivery could not be confirmed ({detail}); rolled back and scheduled resync"
            ))
        }
    }
}

async fn verify_commit_present_on_relays(
    commit_event_id: nostr::event::EventId,
    group_relays: &[String],
) -> bool {
    let Some(client) = nostr_client::get_client() else {
        return false;
    };
    let connected: Vec<String> =
        relay::coverage::ensure_gossip_relays_connected(&client, group_relays)
            .await
            .into_iter()
            .map(|u| u.to_string())
            .collect();
    if connected.is_empty() {
        return false;
    }
    let filter = Filter::new()
        .id(commit_event_id)
        .kind(Kind::MlsGroupMessage)
        .limit(1);
    relay::connection::fetch_events_from_relays(&client, filter, connected, Duration::from_secs(5))
        .await
        .is_ok_and(|events| events.iter().any(|ev| ev.id == commit_event_id))
}

/// Run MDK-aligned periodic maintenance (debounced to at most once every 5 min
/// unless `force` is true): schedules PCS `SelfUpdate` rotations honoring quiet
/// windows + group-size jitter + 24–36d periodic windows, sweeps expired
/// disappearing messages, and issues authenticated BUD-02 DELETE for condemned
/// outbound `0xF2E1` ratchet-tree blobs.
pub async fn run_maintenance_pass_if_due(session_gen: u64, force: bool) {
    if !auth_store::session_current(session_gen) {
        return;
    }
    let now = timestamp::now_secs();
    let last = LAST_MAINTENANCE_PASS_SECS.load(Ordering::Relaxed);
    if !force && last > 0 && now.saturating_sub(last) < MAINTENANCE_PASS_MIN_INTERVAL_SECS {
        return;
    }
    LAST_MAINTENANCE_PASS_SECS.store(now, Ordering::Relaxed);

    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return;
    };
    let _ = sweep_expired_messages().await;

    let plan = match call_marmot_engine(MarmotWorkerRequest::RunMaintenancePass { now_secs: now })
        .await
    {
        Ok(MarmotWorkerResponse::MaintenancePlan(p)) => *p,
        _ => return,
    };
    if !auth_store::session_current(session_gen) {
        return;
    }
    if let Err(e) = commit_partition_ops(&pubkey_hex, &plan.partition_ops).await {
        log::error!("Failed persisting Marmot maintenance plan partitions: {e}");
        return;
    }
    Box::pin(apply_drained_effects(
        &pubkey_hex,
        plan.effects,
        false,
        session_gen,
    ))
    .await;

    // 1. Execute scheduled PCS SelfUpdate rotations for due active groups.
    for gid in plan.due_self_update_groups {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if rotate_group_keys(&gid).await.is_ok()
            && let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::MarkGroupMaintenanceRotated {
                    mls_group_id_hex: gid,
                    now_secs: timestamp::now_secs(),
                })
                .await
            && let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await
        {
            log::error!("Failed persisting MarkGroupMaintenanceRotated: {e}");
        }
    }

    // 2. Delete condemned outbound `0xF2E1` ratchet-tree blobs from Blossom
    //    using each blob's per-blob ephemeral secp256k1 upload key.
    for blob in plan.condemned_ratchet_tree_blobs {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let Ok(sk) = SecretKey::from_hex(&blob.upload_secret_key_hex) else {
            continue;
        };
        let upload_keys = Keys::new(sk);
        let mut all_ok = true;
        for locator_url in &blob.locator_urls {
            if let Ok(parsed) = url::Url::parse(locator_url)
                && let Some(host) = parsed.host_str()
            {
                let origin = match parsed.port() {
                    Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
                    None => format!("{}://{host}", parsed.scheme()),
                };
                if crate::stores::blossom_store::delete_blob_with_keys(
                    &blob.blob_sha256_hex,
                    &origin,
                    &upload_keys,
                )
                .await
                .is_err()
                {
                    all_ok = false;
                }
            }
        }
        if all_ok
            && let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::MarkRatchetTreeBlobDeleted {
                    blob_sha256_hex: blob.blob_sha256_hex,
                })
                .await
            && let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await
        {
            log::error!("Failed persisting MarkRatchetTreeBlobDeleted: {e}");
        }
    }
}

/// Retry hydration for a group that was quarantined during session open.
pub async fn retry_group_hydration(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(mls_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let res = match call_marmot_engine(MarmotWorkerRequest::RetryGroupHydration {
        mls_group_id_hex: mls_group_id_hex.to_string(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => return Err("Unexpected response from Marmot RetryGroupHydration".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    if let Some(groups) = res.groups {
        refresh_group_signal(groups);
    }
    apply_drained_effects(&pubkey_hex, res.effects, false, session_gen).await;
    Ok(())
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
                    if let Err(e) = commit_partition_ops(&pubkey_hex, &partition_ops).await {
                        log::error!(
                            "Failed persisting PrepareConvergenceDelay for {mls_group_id_hex}: {e}"
                        );
                        break;
                    }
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
            if let Err(e) = commit_partition_ops(&pubkey_hex, &conv.partition_ops).await {
                log::error!(
                    "Failed persisting AdvanceConvergence for {mls_group_id_hex}: {e}"
                );
                break;
            }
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
            let accepted =
                nostr_client::send_presigned_event_confirmed(outer_event, group_relays)
                    .await
                    .is_ok_and(|r| r.is_success());
            if !auth_store::session_current(session_gen) {
                return;
            }
            if accepted {
                if let Ok(mut seen) = seen_events_lock().lock() {
                    seen.insert(eid);
                    seen.insert(local_msg.event_id.clone());
                }
                let msg = *local_msg;
                append_decrypted_message(msg.clone());
                if let Err(e) =
                    persist_messages_change(pubkey_hex, vec![msg], None, None, None).await
                {
                    log::error!("Failed persisting released Marmot message: {e}");
                }
            }
            if let Some(intent_id) = queued_intent_id_hex {
                if accepted {
                    remove_pending_send_by_intent(mls_group_id_hex, &intent_id);
                } else {
                    mark_pending_send_state_by_intent(
                        mls_group_id_hex,
                        &intent_id,
                        MarmotPendingSendState::CompletionUnknown,
                        Some("Group relays did not confirm delivery yet".to_string()),
                    );
                }
                let req = if accepted {
                    MarmotWorkerRequest::ConfirmQueuedOutboundIntent {
                        intent_id_hex: intent_id,
                    }
                } else {
                    MarmotWorkerRequest::RetryQueuedOutboundIntent {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        intent_id_hex: intent_id,
                    }
                };
                if let Ok(MarmotWorkerResponse::Mutation(m)) = call_marmot_engine(req).await
                    && let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await
                {
                    log::error!(
                        "Failed persisting queued app intent settlement for {mls_group_id_hex}: {e}"
                    );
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
            let accepted =
                nostr_client::send_presigned_event_confirmed(proposal_event, group_relays)
                    .await
                    .is_ok_and(|r| r.is_success());
            if !auth_store::session_current(session_gen) {
                return;
            }
            if let Some(intent_id) = queued_intent_id_hex {
                if accepted {
                    remove_pending_send_by_intent(mls_group_id_hex, &intent_id);
                } else {
                    mark_pending_send_state_by_intent(
                        mls_group_id_hex,
                        &intent_id,
                        MarmotPendingSendState::CompletionUnknown,
                        Some("Group relays did not confirm delivery yet".to_string()),
                    );
                }
                let req = if accepted {
                    MarmotWorkerRequest::ConfirmQueuedOutboundIntent {
                        intent_id_hex: intent_id,
                    }
                } else {
                    MarmotWorkerRequest::RetryQueuedOutboundIntent {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        intent_id_hex: intent_id,
                    }
                };
                if let Ok(MarmotWorkerResponse::Mutation(m)) = call_marmot_engine(req).await
                    && let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await
                {
                    log::error!(
                        "Failed persisting queued proposal intent settlement for {mls_group_id_hex}: {e}"
                    );
                }
            }
        }
        MarmotConvergenceRelease::GroupEvolution {
            commit_event,
            pending_ref,
            welcomes,
            group_relays,
        } => {
            let _ = publish_staged_commit_classified(
                pubkey_hex,
                mls_group_id_hex,
                pending_ref,
                commit_event,
                group_relays,
                welcomes,
                &HashMap::new(),
                session_gen,
            )
            .await;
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
            spawn_persist_messages_change(pubkey_hex.clone(), Vec::new(), None, None, Some(now));
        }
    }

    apply_drained_effects(&pubkey_hex, init_res.effects, false, session_gen).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// KeyPackage publishing (`[0x0001, 0x0020]` kind 30443, primary-first confirmed)
// ---------------------------------------------------------------------------

/// Publish a list of staged `kind 30443` KeyPackages primary-slot (`0x0001`)
/// FIRST with confirmed relay `OK`, followed by derived secondary (`0x0020`),
/// recording each confirmed ciphersuite in MDK `KeyPackageLifecycleState` and
/// deleting any unexposed private bundle if all relays deterministically reject it.
async fn publish_staged_key_packages_confirmed(
    pubkey_hex: &str,
    mut packages: Vec<StagedKeyPackageData>,
    delete_on_definite_reject: bool,
    session_gen: u64,
) -> Result<String, String> {
    // Guarantee primary classical slot (`0x0001`) is published and confirmed FIRST.
    packages.sort_by_key(|p| p.ciphersuite);
    let write_relays = fallback_group_relays();
    let now = timestamp::now_secs();

    let mut primary_ref_hex: Option<String> = None;
    let mut confirmed_any = false;

    for idx in 0..packages.len() {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let staged = packages[idx].clone();
        let ciphersuite = staged.ciphersuite;
        let kp_ref = staged.kp_ref_hex.clone();
        let is_primary = ciphersuite == CIPHERSUITE_CLASSICAL_0X0001;

        let builder = staged.into_event_builder()?;
        let signed = publish_queue::signing::sign_event_builder(builder).await?;
        let event_id_hex = signed.id.to_hex();
        let classified = nostr_client::send_presigned_event_confirmed_classified(
            signed,
            write_relays.clone(),
            Duration::from_secs(10),
            Duration::from_secs(10),
            false,
        )
        .await;

        match classified {
            Ok(res) if res.any_accepted() => {
                confirmed_any = true;
                if is_primary || primary_ref_hex.is_none() {
                    primary_ref_hex = Some(kp_ref.clone());
                }
                if let Ok(MarmotWorkerResponse::Mutation(m)) =
                    call_marmot_engine(MarmotWorkerRequest::RecordKeyPackagePublished {
                        ciphersuite,
                        event_id_hex,
                        kp_ref_hex: kp_ref,
                        published_at: now,
                    })
                    .await
                {
                    commit_partition_ops(pubkey_hex, &m.partition_ops).await?;
                }
            }
            Ok(res) if res.all_deterministically_rejected() => {
                let err_msg = res.summary_error();
                if delete_on_definite_reject {
                    if let Ok(MarmotWorkerResponse::Mutation(m)) =
                        call_marmot_engine(MarmotWorkerRequest::DeleteKeyPackage {
                            kp_ref_hex: kp_ref.clone(),
                        })
                        .await
                        && let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await
                    {
                        log::error!("Failed persisting rejected KeyPackage deletion: {e}");
                    }
                    // If the primary 0x0001 slot failed before exposure, also clean
                    // up any unexposed secondary 0x0020 bundle from the same batch.
                    if is_primary {
                        for remaining in packages.iter().skip(idx + 1) {
                            if let Ok(MarmotWorkerResponse::Mutation(m)) =
                                call_marmot_engine(MarmotWorkerRequest::DeleteKeyPackage {
                                    kp_ref_hex: remaining.kp_ref_hex.clone(),
                                })
                                .await
                                && let Err(e) =
                                    commit_partition_ops(pubkey_hex, &m.partition_ops).await
                            {
                                log::error!(
                                    "Failed persisting secondary KeyPackage deletion: {e}"
                                );
                            }
                        }
                        return Err(format!(
                            "Primary KeyPackage (0x0001) rejected by all write relays: {err_msg}"
                        ));
                    }
                }
                log::warn!(
                    "KeyPackage 0x{ciphersuite:04x} rejected by all relays: {err_msg}"
                );
            }
            Ok(res) => {
                // Ambiguous delivery (timeout/disconnect): keep local private
                // bundle intact since a relay may have persisted it.
                log::warn!(
                    "KeyPackage 0x{ciphersuite:04x} delivery ambiguous: {}",
                    res.summary_error()
                );
                if is_primary || primary_ref_hex.is_none() {
                    primary_ref_hex = Some(kp_ref);
                }
            }
            Err(e) => {
                log::warn!("KeyPackage 0x{ciphersuite:04x} publish error: {e}");
                if is_primary && !confirmed_any {
                    return Err(format!("Failed publishing primary KeyPackage: {e}"));
                }
            }
        }
    }

    let kp_ref_hex = primary_ref_hex
        .ok_or_else(|| "No KeyPackages were confirmed or retained".to_string())?;
    let _ = secure_storage::set_secret(&kp_ref_storage_key(pubkey_hex), &kp_ref_hex);
    *MARMOT_KEY_PACKAGE_REF.write() = Some(kp_ref_hex.clone());
    Ok(kp_ref_hex)
}

/// Ensure this device has valid, published `kind 30443` KeyPackages for both
/// operated ciphersuites (`0x0001` primary + `0x0020` PQ). Reuses / republishes
/// valid owned KeyPackages per MDK `KeyPackageLifecycleState` and only mints a
/// fresh rotation when packages are missing, expiring, consumed, or withdrawn.
pub async fn ensure_key_package_published() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let now = timestamp::now_secs();
    let health = match call_marmot_engine(MarmotWorkerRequest::CheckOwnKeyPackageHealth {
        now_secs: now,
    })
    .await?
    {
        MarmotWorkerResponse::KeyPackageHealth(h) => *h,
        _ => return Err("Unexpected response from Marmot CheckOwnKeyPackageHealth".to_string()),
    };

    if !health.needs_rotation && !health.owned_packages.is_empty() {
        if let Some(primary) = health
            .primary_kp_ref_hex
            .clone()
            .or_else(|| health.owned_packages.first().map(|p| p.kp_ref_hex.clone()))
            && health.last_published_at.is_some()
        {
            let _ = secure_storage::set_secret(&kp_ref_storage_key(&pubkey_hex), &primary);
            *MARMOT_KEY_PACKAGE_REF.write() = Some(primary.clone());
            return Ok(primary);
        }
        // Valid bundles already exist locally but haven't been confirmed on relays yet:
        // republish the existing bundles primary-first without minting redundant keys.
        return publish_staged_key_packages_confirmed(
            &pubkey_hex,
            health.owned_packages,
            false,
            session_gen,
        )
        .await;
    }

    rotate_key_package().await
}

/// Explicitly mint and publish fresh replacement `kind 30443` KeyPackages for
/// BOTH operated ciphersuites (`0x0001` primary first, then `0x0020` PQ).
pub async fn rotate_key_package() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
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

    publish_staged_key_packages_confirmed(&pubkey_hex, packages, true, session_gen).await
}

// ---------------------------------------------------------------------------
// Policy A (`0xF2E1`) external ratchet-tree sizing & Blossom upload helper
// ---------------------------------------------------------------------------

/// Policy A size heuristic: returns `true` when the projected inline Welcome
/// exceeds 64 KiB (`RATCHET_TREE_INLINE_THRESHOLD_BYTES`) or exceeds any
/// target inbox relay's cached NIP-11 `max_message_length` / `max_content_length`.
fn should_use_external_ratchet_tree(
    projected_leaf_count: usize,
    is_post_quantum: bool,
    inbox_urls: &[String],
) -> bool {
    // Conservative NIP-59 double-wrapped base64 Welcome overhead + per-leaf
    // ratchet-tree estimate (PQ X-Wing + ML-DSA-44 leaves are ~2.4 KiB each;
    // classical X25519 + Ed25519 leaves are ~600 bytes each; base64 + NIP-44
    // adds ~1.5x inflation).
    let per_leaf_bytes = if is_post_quantum { 3_600 } else { 900 };
    let estimated_bytes = 2_048usize.saturating_add(projected_leaf_count.saturating_mul(per_leaf_bytes));
    if estimated_bytes > RATCHET_TREE_INLINE_THRESHOLD_BYTES {
        return true;
    }
    for raw in inbox_urls {
        let Ok(parsed) = nostr::types::url::RelayUrl::parse(raw) else {
            continue;
        };
        if let Some(max_msg) = relay::nip11_info::max_message_length_for(&parsed)
            && estimated_bytes > max_msg as usize
        {
            return true;
        }
        if let Some(max_content) = relay::nip11_info::max_content_length_for(&parsed)
            && estimated_bytes > max_content as usize
        {
            return true;
        }
    }
    false
}

/// Upload an MDK-encrypted padded `0xF2E1` ratchet-tree blob to up to 2 valid
/// HTTPS Blossom endpoints using the blob's per-blob ephemeral secp256k1 key.
async fn upload_ratchet_tree_blob_to_blossom(
    blob: &MarmotPreparedRatchetTreeBlob,
) -> Result<Vec<String>, String> {
    let ciphertext = BASE64_STD
        .decode(blob.ciphertext_b64.as_bytes())
        .map_err(|e| format!("invalid ratchet_tree ciphertext_b64: {e}"))?;
    let sk = SecretKey::from_hex(&blob.upload_secret_key_hex)
        .map_err(|e| format!("invalid ratchet_tree upload_secret_key_hex: {e}"))?;
    let upload_keys = Keys::new(sk);

    let mut candidate_servers: Vec<String> = Vec::new();
    let mut push_valid = |raw: &str| {
        if let Ok(valid) = nostrblue_protocol::validation::validate_blossom_server_url(raw)
            && !candidate_servers.contains(&valid)
        {
            candidate_servers.push(valid);
        }
    };
    for ep in &blob.endpoints {
        push_valid(ep);
    }
    for ep in crate::stores::blossom_store::get_servers() {
        push_valid(&ep);
    }
    if candidate_servers.is_empty() {
        return Err("No valid HTTPS Blossom servers configured for external ratchet tree".into());
    }

    let mut uploaded_urls: Vec<String> = Vec::new();
    let mut last_err = String::new();
    for server in candidate_servers.into_iter().take(MAX_RATCHET_TREE_UPLOAD_ENDPOINTS) {
        match crate::stores::blossom_store::upload_raw_blob_with_signer(
            ciphertext.clone(),
            "application/octet-stream".to_string(),
            Some(server.clone()),
            &upload_keys,
        )
        .await
        {
            Ok(url) if nostrblue_protocol::validation::is_public_media_url(&url) => {
                if !uploaded_urls.contains(&url) {
                    uploaded_urls.push(url);
                }
            }
            Ok(bad_url) => {
                last_err = format!("Blossom server {server} returned non-public URL: {bad_url}");
            }
            Err(e) => {
                last_err = e;
            }
        }
    }
    if uploaded_urls.is_empty() {
        return Err(format!(
            "External ratchet-tree Blossom upload failed on all endpoints: {last_err}"
        ));
    }
    Ok(uploaded_urls)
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
    let mut deletion_events: Vec<Event> = Vec::new();
    let mut inbox_cache: HashMap<String, Vec<String>> = HashMap::new();
    let mut all_inbox_urls: Vec<String> = Vec::new();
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
            all_inbox_urls.extend(inbox_urls.iter().cloned());
            inbox_cache.insert(peer_hex, inbox_urls);
            let (kps, dels) = fetch_peer_key_packages(&client, peer_pk).await?;
            founding_member_kps.extend(kps);
            deletion_events.extend(dels);
        }
    }

    let group_relays = if relays.is_empty() {
        fallback_group_relays()
    } else {
        relays
    };

    let blossom_endpoints = crate::stores::blossom_store::get_servers();
    let projected_is_pq = ciphersuite != Some(CIPHERSUITE_CLASSICAL_0X0001);
    let try_external = !founding_member_kps.is_empty()
        && !blossom_endpoints.is_empty()
        && should_use_external_ratchet_tree(
            founding_member_kps.len().saturating_add(1),
            projected_is_pq,
            &all_inbox_urls,
        );

    let res = if try_external {
        match call_marmot_engine(MarmotWorkerRequest::PrepareCreateGroupExternalTree {
            name: trimmed.clone(),
            description: description.trim().to_string(),
            relays: group_relays.clone(),
            extra_admins: extra_admins.clone(),
            founding_member_kps: founding_member_kps.clone(),
            deletion_events: deletion_events.clone(),
            ciphersuite,
            retention_secs,
            blossom_endpoints: blossom_endpoints.clone(),
            now_secs: now,
        })
        .await
        {
            Ok(MarmotWorkerResponse::PreparedCreateGroupExternalTree {
                blob,
                partition_ops,
            }) => {
                commit_partition_ops(&pubkey_hex, &partition_ops).await?;
                match upload_ratchet_tree_blob_to_blossom(&blob).await {
                    Ok(uploaded_locators) => {
                        match call_marmot_engine(
                            MarmotWorkerRequest::CommitCreateGroupExternalTree {
                                blob_sha256_hex: blob.blob_sha256_hex.clone(),
                                uploaded_locators,
                                now_secs: timestamp::now_secs(),
                            },
                        )
                        .await?
                        {
                            MarmotWorkerResponse::GroupMutation(r) => *r,
                            _ => {
                                return Err(
                                    "Unexpected response from CommitCreateGroupExternalTree"
                                        .to_string(),
                                );
                            }
                        }
                    }
                    Err(upload_err) => {
                        if let Ok(MarmotWorkerResponse::Mutation(m)) =
                            call_marmot_engine(MarmotWorkerRequest::AbortCreateGroupExternalTree {
                                blob_sha256_hex: blob.blob_sha256_hex,
                                reason: "upload_failed".to_string(),
                            })
                            .await
                            && let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await
                        {
                            log::error!(
                                "Failed persisting AbortCreateGroupExternalTree rollback: {e}"
                            );
                        }
                        return Err(upload_err);
                    }
                }
            }
            // If invitees don't advertise `0xF2E1`, fall back to inline create.
            _ => match call_marmot_engine(MarmotWorkerRequest::CreateGroup {
                name: trimmed,
                description: description.trim().to_string(),
                relays: group_relays,
                extra_admins,
                founding_member_kps,
                deletion_events,
                ciphersuite,
                retention_secs,
                blossom_endpoints,
                now_secs: now,
            })
            .await?
            {
                MarmotWorkerResponse::GroupMutation(r) => *r,
                _ => return Err("Unexpected response from Marmot CreateGroup".to_string()),
            },
        }
    } else {
        match call_marmot_engine(MarmotWorkerRequest::CreateGroup {
            name: trimmed,
            description: description.trim().to_string(),
            relays: group_relays,
            extra_admins,
            founding_member_kps,
            deletion_events,
            ciphersuite,
            retention_secs,
            blossom_endpoints,
            now_secs: now,
        })
        .await?
        {
            MarmotWorkerResponse::GroupMutation(r) => *r,
            _ => return Err("Unexpected response from Marmot CreateGroup".to_string()),
        }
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

async fn fetch_peer_key_packages_raw(
    client: &nostr_sdk::client::Client,
    peer_pk: PublicKey,
) -> (Vec<Event>, Vec<Event>, bool) {
    let kp_filter = Filter::new()
        .author(peer_pk)
        .kinds([
            Kind::Custom(KIND_KEY_PACKAGE),
            Kind::Custom(KIND_LEGACY_KEY_PACKAGE),
        ])
        .limit(40);
    let del_filter = Filter::new()
        .author(peer_pk)
        .kind(Kind::EventDeletion)
        .limit(50);

    let peer_kp_relays = resolve_peer_key_package_relays(client, peer_pk).await;
    let mut kp_events: Vec<Event> = Vec::new();
    let mut del_events: Vec<Event> = Vec::new();
    let mut lookup_incomplete = false;

    if !peer_kp_relays.is_empty() {
        let filtered_kp_relays: Vec<String> = peer_kp_relays
            .into_iter()
            .filter(|u| !relay::is_relay_blocked(u))
            .collect();
        if !filtered_kp_relays.is_empty() {
            let eph_guard =
                relay::coverage::connect_ephemeral_relays_guarded(client, &filtered_kp_relays)
                    .await;
            if eph_guard.connected.len() < filtered_kp_relays.len() {
                lookup_incomplete = true;
            }
            if !eph_guard.connected.is_empty() {
                let (kp_res, del_res) = futures::future::join(
                    relay::connection::fetch_events_from_relays(
                        client,
                        kp_filter.clone(),
                        eph_guard.connected.clone(),
                        Duration::from_secs(8),
                    ),
                    relay::connection::fetch_events_from_relays(
                        client,
                        del_filter.clone(),
                        eph_guard.connected.clone(),
                        Duration::from_secs(6),
                    ),
                )
                .await;
                match kp_res {
                    Ok(targeted) => kp_events.extend(targeted),
                    Err(_) => lookup_incomplete = true,
                }
                if let Ok(dels) = del_res {
                    del_events.extend(dels);
                }
            }
        }
    } else {
        lookup_incomplete = true;
    }
    if kp_events.is_empty() {
        let (pool_kps, pool_dels) = futures::future::join(
            nostr_client::fetch(kp_filter, nostr_client::FetchProfile::Std),
            nostr_client::fetch(del_filter, nostr_client::FetchProfile::Std),
        )
        .await;
        if let Ok(events) = pool_kps {
            kp_events.extend(events);
        }
        if let Ok(dels) = pool_dels {
            del_events.extend(dels);
        }
    }

    let mut seen_kp_ids = HashSet::new();
    kp_events.retain(|e| seen_kp_ids.insert(e.id));
    kp_events.sort_compact_by(|a, b| {
        let a_modern = a.kind.as_u16() == KIND_KEY_PACKAGE;
        let b_modern = b.kind.as_u16() == KIND_KEY_PACKAGE;
        b_modern
            .cmp(&a_modern)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    let mut seen_del_ids = HashSet::new();
    del_events.retain(|e| seen_del_ids.insert(e.id));

    (kp_events, del_events, lookup_incomplete)
}

async fn fetch_peer_key_packages(
    client: &nostr_sdk::client::Client,
    peer_pk: PublicKey,
) -> Result<(Vec<Event>, Vec<Event>), String> {
    let (kp_events, del_events, _) = fetch_peer_key_packages_raw(client, peer_pk).await;
    if kp_events.is_empty() {
        return Err(
            "Peer has not published a fresh Marmot MLS KeyPackage (kind 30443) yet".to_string(),
        );
    }
    Ok((kp_events, del_events))
}

/// Invite a peer to an existing Marmot MLS group (publish-before-apply Commit,
/// optional Policy A `0xF2E1` Blossom upload, followed by PQ `442` or classical
/// `444` Welcome delivery to `kind 10050`).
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
    let (kp_events, deletion_events) = fetch_peer_key_packages(&client, peer_pk).await?;

    let (current_leaves, is_pq_group) = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .map(|g| {
            let leaves: usize = g
                .member_device_counts
                .iter()
                .map(|(_, c)| *c as usize)
                .sum::<usize>()
                .max(g.members.len());
            (leaves, g.is_post_quantum)
        })
        .unwrap_or((1, true));
    let use_external_ratchet_tree = should_use_external_ratchet_tree(
        current_leaves.saturating_add(kp_events.len().max(1)),
        is_pq_group,
        &inbox_urls,
    );

    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed during MLS invite".to_string());
    }

    let (mut bundle, mut commit_relays, stage_ops, stage_effects) = match call_marmot_engine(
        MarmotWorkerRequest::StageAddMember {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            candidates: kp_events,
            deletion_events,
            initial_admins: Vec::new(),
            use_external_ratchet_tree,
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
        } => (*bundle, group_relays, partition_ops, *effects),
        _ => return Err("Unexpected response from Marmot StageAddMember".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &stage_ops).await?;
    apply_drained_effects(&pubkey_hex, stage_effects, false, session_gen).await;

    // Policy A external ratchet-tree upload MUST complete and attach locators
    // BEFORE publishing the MLS Commit so Welcomes carry verified Blossom URLs.
    if let Some(ref ext_blob) = bundle.external_ratchet_tree {
        match upload_ratchet_tree_blob_to_blossom(ext_blob).await {
            Ok(uploaded_locators) => {
                match call_marmot_engine(
                    MarmotWorkerRequest::AttachRatchetTreeLocatorsAndFinalizeInvite {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        blob_sha256_hex: ext_blob.blob_sha256_hex.clone(),
                        uploaded_locators,
                        pending_ref: bundle.pending_ref,
                        now_secs: timestamp::now_secs(),
                    },
                )
                .await
                {
                    Ok(MarmotWorkerResponse::FinalizedExternalInvite {
                        welcomes,
                        partition_ops,
                    }) => {
                        commit_partition_ops(&pubkey_hex, &partition_ops).await?;
                        bundle.welcomes = welcomes;
                    }
                    Ok(_) | Err(_) => {
                        if let Ok(MarmotWorkerResponse::Mutation(m)) =
                            call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                                mls_group_id_hex: mls_group_id_hex.to_string(),
                                pending_ref: bundle.pending_ref,
                            })
                            .await
                            && let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await
                        {
                            log::error!(
                                "Failed persisting external-tree invite finalize rollback: {e}"
                            );
                        }
                        return Err(
                            "Failed finalizing external ratchet-tree Welcomes; invite rolled back"
                                .to_string(),
                        );
                    }
                }
            }
            Err(upload_err) => {
                if let Ok(MarmotWorkerResponse::Mutation(m)) =
                    call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        pending_ref: bundle.pending_ref,
                    })
                    .await
                {
                    if let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await {
                        log::error!(
                            "Failed persisting external-tree invite upload rollback: {e}"
                        );
                    } else if let Some(groups) = m.groups {
                        refresh_group_signal(groups);
                    }
                }
                return Err(format!(
                    "Invite aborted before Commit publish (Blossom upload failed): {upload_err}"
                ));
            }
        }
    }

    if commit_relays.is_empty() {
        commit_relays = fallback_group_relays();
    }

    let pending_ref = bundle.pending_ref;
    let mut inbox_cache = HashMap::new();
    inbox_cache.insert(bundle.invited_pubkey_hex.clone(), inbox_urls);
    publish_staged_commit_classified(
        &pubkey_hex,
        mls_group_id_hex,
        pending_ref,
        bundle.commit_event_445,
        commit_relays,
        bundle.welcomes,
        &inbox_cache,
        session_gen,
    )
    .await
    .map_err(|e| format!("Invite aborted before epoch advance: {e}"))?;
    drop(_commit_guard);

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

    if let (Some(outer_event), Some(local_msg)) = (enc.outer_event, enc.local_msg.clone()) {
        if let Ok(mut seen) = seen_events_lock().lock() {
            seen.insert(outer_event.id.to_hex());
            seen.insert(local_msg.event_id.clone());
        }
        append_decrypted_message(local_msg.clone());
        if let Err(e) =
            persist_messages_change(&pubkey_hex, vec![local_msg.clone()], None, None, None).await
        {
            log::error!("Failed persisting outbound Marmot message: {e}");
        }
        publish_queue::enqueue_targeted(
            outer_event,
            QueueEventType::Group,
            group_relays,
            HashMap::new(),
        )
        .await?;
        Ok(local_msg)
    } else if let Some(intent_id) = enc.queued_intent_id_hex
        && let Some(local_msg) = enc.local_msg
    {
        // Per MDK contract, `SendResult::Queued` is an accepted pending send
        // (`AcceptedPending`), not a failure. Project optimistically, record
        // in `MARMOT_PENDING_SENDS`, and arm convergence so it publishes &
        // retires cleanly once the group settles.
        let preview = if local_msg.content.chars().count() > 64 {
            let s: String = local_msg.content.chars().take(64).collect();
            format!("{s}…")
        } else {
            local_msg.content.clone()
        };
        upsert_pending_send(MarmotPendingSend {
            id: intent_id.clone(),
            mls_group_id_hex: mls_group_id_hex.to_string(),
            kind: local_msg.kind,
            preview,
            state: MarmotPendingSendState::AcceptedPending,
            error: None,
            queued_intent_id_hex: Some(intent_id),
            created_at: local_msg.created_at,
        });
        append_decrypted_message(local_msg.clone());
        if let Err(e) =
            persist_messages_change(&pubkey_hex, vec![local_msg.clone()], None, None, None).await
        {
            log::error!("Failed persisting queued outbound Marmot message: {e}");
        }
        arm_convergence_timer(
            pubkey_hex.clone(),
            mls_group_id_hex.to_string(),
            session_gen,
        );
        Ok(local_msg)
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
        BLOSSOM_LOCATOR_KIND_V1, MarmotMediaAttachment, encrypt_marmot_media_v1,
        encrypt_marmot_media_v2, v1_blossom_locator_matches_hash,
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

    let group_blossom_endpoints: Vec<String> = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .map(|g| g.blossom_endpoints.clone())
        .unwrap_or_default();

    // Bounded retry (up to 2 attempts) if a concurrent commit advances or
    // unsettles the epoch between `GetEpochPin` + Blossom upload and MLS send.
    const MAX_EPOCH_PIN_ATTEMPTS: usize = 3;
    let mut last_err = String::new();
    for attempt in 0..MAX_EPOCH_PIN_ATTEMPTS {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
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

        let encrypted = if pin.encrypted_media_v2 {
            encrypt_marmot_media_v2(&media_secret, &cleaned, &clean_mime, &clean_name)?
        } else {
            encrypt_marmot_media_v1(&media_secret, &cleaned, &clean_mime, &clean_name)?
        };

        // Try each configured group Blossom endpoint in order before falling
        // back to the user's configured Blossom servers.
        let mut uploaded_url: Option<String> = None;
        let mut upload_err = String::new();
        let ephemeral_keys = Keys::generate();
        for ep in &group_blossom_endpoints {
            match crate::stores::blossom_store::upload_raw_blob_with_signer(
                encrypted.ciphertext.clone(),
                "application/octet-stream".to_string(),
                Some(ep.clone()),
                &ephemeral_keys,
            )
            .await
            {
                Ok(url) if nostrblue_protocol::validation::is_public_media_url(&url) => {
                    uploaded_url = Some(url);
                    break;
                }
                Ok(bad) => upload_err = format!("Non-public Blossom URL returned: {bad}"),
                Err(e) => upload_err = e,
            }
        }
        let uploaded_url = match uploaded_url {
            Some(url) => url,
            None => crate::stores::blossom_store::upload_encrypted_blob_ephemeral(
                encrypted.ciphertext,
                group_blossom_endpoints.first().cloned(),
            )
            .await
            .map_err(|e| {
                format!(
                    "Encrypted attachment upload failed (not sent unencrypted): {upload_err}; {e}"
                )
            })?,
        };

        if !pin.encrypted_media_v2
            && !v1_blossom_locator_matches_hash(&uploaded_url, &encrypted.ciphertext_sha256_hex)
        {
            return Err(format!(
                "Blossom upload URL does not carry matching encrypted-media-v1 SHA-256 hash: {uploaded_url}"
            ));
        }

        let attachment = MarmotMediaAttachment {
            version: encrypted.version,
            locators: vec![(BLOSSOM_LOCATOR_KIND_V1.to_string(), uploaded_url)],
            ciphertext_sha256: encrypted.ciphertext_sha256_hex,
            plaintext_sha256: encrypted.plaintext_sha256_hex,
            nonce_hex: encrypted.nonce_hex,
            media_type: encrypted.canonical_mime,
            filename: encrypted.filename,
            dim: dim.clone(),
            thumbhash: thumbhash.clone(),
        };

        let mut tags = vec![attachment.build_imeta_tag()];
        if let Some(ref reply_id) = reply_to
            && !reply_id.trim().is_empty()
        {
            tags.push(vec!["e".to_string(), reply_id.trim().to_string()]);
        }

        match send_app_event_pinned(
            mls_group_id_hex,
            KIND_INNER_CHAT_RUMOR,
            caption.trim(),
            tags,
            Some(pin.epoch),
            Some(pin.identity_hex),
            Some(pin.member_pubkeys),
        )
        .await
        {
            Ok(msg) => return Ok(msg),
            Err(err)
                if attempt + 1 < MAX_EPOCH_PIN_ATTEMPTS
                    && (err.contains("app_message_epoch_mismatch")
                        || err.contains("app_message_epoch_unsettled")
                        || err.contains("MLS epoch changed")) =>
            {
                log::info!(
                    "Marmot media send hit epoch pin mismatch on attempt {}; re-pinning and retrying",
                    attempt + 1
                );
                last_err = err;
                crate::platform::timer::sleep(Duration::from_millis(250)).await;
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err)
}

/// Download a Marmot encrypted attachment from its `blossom-v1` locator(s),
/// verify `ciphertext_sha256`, decrypt via target-message + current + retained
/// MLS `encrypted-media` exporter secrets, and return the raw decrypted bytes.
///
/// Refuses automatic or uninvited media fetches for groups the user has not
/// joined, and enforces dial-safe public HTTPS checks on every locator URL.
pub async fn fetch_and_decrypt_group_media_bytes(
    mls_group_id_hex: &str,
    attachment: &nostrblue_protocol::marmot_media::MarmotMediaAttachment,
) -> Result<Vec<u8>, String> {
    ensure_initialized_async().await?;
    let is_joined_group = MARMOT_GROUPS
        .peek()
        .iter()
        .any(|g| g.mls_group_id_hex == mls_group_id_hex);
    if !is_joined_group {
        return Err(
            "Refusing to fetch encrypted media for an unaccepted or unknown group".to_string(),
        );
    }

    let cache_key = (
        mls_group_id_hex.to_string(),
        attachment.ciphertext_sha256.to_ascii_lowercase(),
    );
    // 0. Fast path: bounded in-memory decrypted media cache (deduped across rerenders/emoji).
    if let Ok(mut cache) = decrypted_media_cache_lock().lock()
        && let Some(hit) = cache.get(&cache_key)
    {
        return Ok(hit.clone());
    }

    // Deduplicate concurrent fetches for the exact same `(group, ciphertext_sha256)`
    // and bound total concurrent Blossom downloads via a 4-permit semaphore.
    let key_lock = media_fetch_lock(&cache_key);
    let _key_guard = key_lock.lock().await;
    if let Ok(mut cache) = decrypted_media_cache_lock().lock()
        && let Some(hit) = cache.get(&cache_key)
    {
        return Ok(hit.clone());
    }
    let _permit = media_download_semaphore()
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| "Media download semaphore closed".to_string())?;

    let mut candidates: Vec<(u64, zeroize::Zeroizing<[u8; 32]>)> = Vec::new();
    let mut seen_pairs: HashSet<(u64, [u8; 32])> = HashSet::new();
    let mut push_secret = |ep: u64, secret_hex: &str| {
        if let Ok(decoded) = hex::decode(secret_hex)
            && decoded.len() == 32
        {
            let mut raw = [0u8; 32];
            raw.copy_from_slice(&decoded);
            if seen_pairs.insert((ep, raw)) {
                candidates.push((ep, zeroize::Zeroizing::new(raw)));
            }
        }
    };

    // 1. Prioritize the target message's own cached `media_secret_hex` FIRST
    //    (matching by attachment `ciphertext_sha256`) so decryption succeeds in
    //    one AEAD attempt even after epoch forks or anchor pruning.
    let cached_msgs = peek_group_messages(mls_group_id_hex);
    for msg in &cached_msgs {
        if let Some(ref secret_hex) = msg.media_secret_hex
            && msg.tags.iter().any(|tag| {
                tag.first().map(String::as_str) == Some("imeta")
                    && tag
                        .iter()
                        .any(|field| field.contains(&attachment.ciphertext_sha256))
            })
        {
            push_secret(msg.epoch, secret_hex);
        }
    }

    // 2. Append live and retained anchor secrets from MDK.
    if let Ok(MarmotWorkerResponse::CandidateMediaSecrets { secrets }) = call_marmot_engine(
        MarmotWorkerRequest::CandidateMediaSecrets {
            mls_group_id_hex: mls_group_id_hex.to_string(),
        },
    )
    .await
    {
        for (ep, secret_hex) in secrets {
            push_secret(ep, &secret_hex);
        }
    }

    // 3. Append any remaining distinct per-message secrets (preserving multiple
    //    different secrets at the same epoch number across forks/ReInit).
    for msg in &cached_msgs {
        if let Some(ref secret_hex) = msg.media_secret_hex {
            push_secret(msg.epoch, secret_hex);
        }
    }

    let is_v1 = attachment.version == nostrblue_protocol::marmot_media::ENCRYPTED_MEDIA_VERSION_V1;
    let urls: Vec<String> = attachment
        .blossom_urls()
        .into_iter()
        .filter(|u| {
            nostrblue_protocol::validation::is_public_media_url(u)
                && (!is_v1
                    || nostrblue_protocol::marmot_media::v1_blossom_locator_matches_hash(
                        u,
                        &attachment.ciphertext_sha256,
                    ))
        })
        .collect();
    if urls.is_empty() {
        return Err(if is_v1 {
            "encrypted-media-v1 attachment has no dial-safe public HTTPS blossom-v1 locator URL bound to ciphertext_sha256"
                .to_string()
        } else {
            "Attachment has no dial-safe public HTTPS blossom-v1 locator URL".to_string()
        });
    }

    let mut ciphertext = None;
    let mut last_err = String::from("Failed to download encrypted attachment");
    for url in urls {
        match crate::stores::blossom_store::download_public_blob_unauthenticated(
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
    let decrypted = nostrblue_protocol::marmot_media::decrypt_marmot_media(
        &candidates,
        &ciphertext,
        attachment,
    )?;
    if decrypted.len() <= DECRYPTED_MEDIA_CACHE_MAX_ITEM_BYTES
        && let Ok(mut cache) = decrypted_media_cache_lock().lock()
    {
        cache.put(cache_key, decrypted.clone());
    }
    Ok(decrypted)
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

    let group_endpoints: Vec<String> = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .map(|g| g.blossom_endpoints.clone())
        .unwrap_or_default();
    let mut uploaded = false;
    for ep in &group_endpoints {
        if crate::stores::blossom_store::upload_raw_blob_with_signer(
            ciphertext.clone(),
            "application/octet-stream".to_string(),
            Some(ep.clone()),
            &upload_keys,
        )
        .await
        .is_ok()
        {
            uploaded = true;
            break;
        }
    }
    if !uploaded {
        crate::stores::blossom_store::upload_encrypted_blob_with_keys(
            ciphertext,
            &upload_keys,
            group_endpoints.first().cloned(),
        )
        .await?;
    }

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
        match crate::stores::blossom_store::download_public_blob_unauthenticated(
            &url,
            Some(&hash_hex),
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
            if let Some(summary) = publish_staged_commit_classified(
                pubkey_hex,
                mls_group_id_hex,
                pending_ref,
                commit_event,
                group_relays,
                staged.welcomes,
                &HashMap::new(),
                session_gen,
            )
            .await?
            {
                return Ok(summary);
            }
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
        None,
        Some(mls_group_id_hex.to_string()),
        None,
    )
    .await?;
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
                welcome_id_hex: wrap_id.clone(),
            })
            .await
        {
            if let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await {
                log::error!("Failed persisting MarkWelcomeHandled for {wrap_id}: {e}");
            } else if let Some(welcomes) = m.pending_welcomes {
                refresh_pending_welcomes_signal(welcomes);
            }
        }
    });
}

/// Download an external `0xF2E1` ratchet-tree ciphertext blob from public
/// Blossom locator URLs strictly WITHOUT BUD-11 `Authorization: Nostr` headers
/// or HTTP 402 payment prompts.
async fn download_ratchet_tree_blob(
    urls: &[String],
    expected_sha256: Option<&str>,
) -> Result<String, String> {
    let mut downloaded = None;
    let mut last_err = "Failed to download external ratchet tree blob".to_string();
    for url in urls {
        if !nostrblue_protocol::validation::is_public_media_url(url) {
            last_err = format!("Refusing non-public external ratchet-tree URL: {url}");
            continue;
        }
        match crate::stores::blossom_store::download_public_blob_unauthenticated(
            url,
            expected_sha256,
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
    Ok(BASE64_STD.encode(&blob))
}

/// Accept a pending Welcome (downloading an external `0xF2E1` ratchet-tree blob
/// unauthenticated from Blossom first when required for either an initial join
/// or a Rejoin Welcome).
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
        && !pw.info.ratchet_tree_urls.is_empty()
    {
        ratchet_tree_blob_b64 = Some(
            download_ratchet_tree_blob(
                &pw.info.ratchet_tree_urls,
                pw.info.ratchet_tree_sha256_hex.as_deref(),
            )
            .await?,
        );
    }

    let mut rejoin_unwrapped: Option<MarmotRejoinUnwrapped> = None;
    if pending.as_ref().is_none_or(|pw| pw.info.is_rejoin)
        && let Ok(MarmotWorkerResponse::StoredRejoinWelcome {
            gift_wrap_json,
            local_state_token_b64,
            ..
        }) = call_marmot_engine(MarmotWorkerRequest::LoadStoredRejoinWelcome {
            welcome_id_hex: wrap_event_id.to_string(),
        })
        .await
    {
        let active_signer = signer::get_signer()
            .ok_or_else(|| "No active signer to confirm rejoin Welcome".to_string())?
            .as_nostr_signer();
        let wrap_ev = Event::from_json(&gift_wrap_json)
            .map_err(|e| format!("Invalid stored rejoin gift wrap: {e}"))?;
        let raw = dms::unwrap_gift_wrap_cached_with_raw(&*active_signer, &wrap_ev)
            .await
            .map_err(|e| format!("Failed unwrapping rejoin Welcome: {e}"))?;
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let unwrapped = MarmotRejoinUnwrapped {
            gift_wrap_json,
            seal_json: raw.seal_json,
            rumor_json: raw.rumor_json,
            local_state_token_b64,
        };
        // Inspect the unwrapped Rejoin Welcome via MDK's
        // `inspect_rejoin_welcome_for_ratchet_tree_fetch` whenever we haven't
        // already downloaded its external `0xF2E1` ratchet-tree blob.
        if ratchet_tree_blob_b64.is_none()
            && let MarmotWorkerResponse::RejoinRatchetTreeFetch {
                requires_fetch: true,
                ratchet_tree_urls,
                ratchet_tree_sha256_hex,
            } = call_marmot_engine(MarmotWorkerRequest::InspectRejoinWelcomeRatchetTree {
                welcome_id_hex: wrap_event_id.to_string(),
                rejoin_unwrapped: unwrapped.clone(),
            })
            .await?
        {
            ratchet_tree_blob_b64 = Some(
                download_ratchet_tree_blob(
                    &ratchet_tree_urls,
                    ratchet_tree_sha256_hex.as_deref(),
                )
                .await?,
            );
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed".to_string());
            }
        }
        rejoin_unwrapped = Some(unwrapped);
    }

    let join_res = match call_marmot_engine(MarmotWorkerRequest::AcceptPendingWelcome {
        welcome_id_hex: wrap_event_id.to_string(),
        ratchet_tree_blob_b64,
        rejoin_unwrapped,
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
    let already_seen = seen_events_lock()
        .lock()
        .map(|s| s.contains(&wrap_event_id))
        .unwrap_or(false);
    if already_seen {
        return;
    }
    if let Ok(mut in_flight) = in_flight_welcomes_lock().lock()
        && !in_flight.insert(wrap_event_id.clone())
    {
        return;
    }
    let session_gen = auth_store::session_generation();
    platform_spawn::spawn_forever_catch_unwind("marmot_ingest_inbox", async move {
        let wid = wrap_event_id.clone();
        let res = if auth_store::session_current(session_gen) {
            ingest_unwrapped_inbox_gift_wrap_async(
                gift_wrap_json,
                seal_json,
                rumor_json,
                wrap_event_id,
                session_gen,
            )
            .await
        } else {
            Ok(false)
        };
        if let Ok(mut in_flight) = in_flight_welcomes_lock().lock() {
            in_flight.remove(&wid);
        }
        if res.is_ok()
            && auth_store::session_current(session_gen)
            && let Ok(mut seen) = seen_events_lock().lock()
        {
            seen.insert(wid);
        }
    });
}

async fn ingest_unwrapped_inbox_gift_wrap_async(
    gift_wrap_json: String,
    seal_json: String,
    rumor_json: String,
    _wrap_event_id: String,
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

    // External ratchet-tree (`0xF2E1`) Welcomes are parked durably in
    // `AccountPartition` and `MARMOT_PENDING_WELCOMES` until the user
    // explicitly accepts — never auto-fetch untrusted Blossom URLs on receipt.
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
    run_maintenance_pass_if_due(session_gen, false).await;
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

    struct InFlightWelcomeGuard {
        wrap_id: String,
    }
    impl Drop for InFlightWelcomeGuard {
        fn drop(&mut self) {
            if let Ok(mut in_flight) = in_flight_welcomes_lock().lock() {
                in_flight.remove(&self.wrap_id);
            }
        }
    }

    let mut added = 0usize;
    let mut pending_pairing: Vec<(u64, u16, String, InFlightWelcomeGuard)> = Vec::new();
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
        let already_seen = seen_events_lock()
            .lock()
            .map(|s| s.contains(&wrap_id))
            .unwrap_or(false);
        if already_seen {
            continue;
        }
        if let Ok(mut in_flight) = in_flight_welcomes_lock().lock()
            && !in_flight.insert(wrap_id.clone())
        {
            continue;
        }
        let guard = InFlightWelcomeGuard {
            wrap_id: wrap_id.clone(),
        };
        let Ok(raw) = dms::unwrap_gift_wrap_cached_with_raw(&*active_signer, &wrap).await else {
            continue;
        };
        if !auth_store::session_current(session_gen) {
            return Ok(added);
        }
        let rumor_kind = raw.unwrapped.rumor.kind.as_u16();
        if matches!(
            rumor_kind,
            KIND_PQ_WELCOME_RUMOR | KIND_WELCOME_RUMOR | KIND_GROUP_RECOVERY_RUMOR
        ) {
            match ingest_unwrapped_inbox_gift_wrap_async(
                wrap.as_json(),
                raw.seal_json,
                raw.rumor_json,
                wrap_id.clone(),
                session_gen,
            )
            .await
            {
                Ok(changed) => {
                    if auth_store::session_current(session_gen)
                        && let Ok(mut seen) = seen_events_lock().lock()
                    {
                        seen.insert(wrap_id);
                    }
                    if changed {
                        added += 1;
                    }
                }
                Err(e) => {
                    log::debug!("Pending Marmot Welcome ingest failed (will retry): {e}");
                }
            }
            drop(guard);
        } else if (452..=456).contains(&rumor_kind)
            && raw.unwrapped.sender.to_hex().eq_ignore_ascii_case(&pubkey_hex)
        {
            // Replay self-authored device-pairing SAS rumors (452..=456) instead of
            // dropping them during batch sync; sort chronologically before feeding MDK.
            pending_pairing.push((
                raw.unwrapped.rumor.created_at.as_secs(),
                rumor_kind,
                raw.unwrapped.rumor.content,
                guard,
            ));
        }
    }

    pending_pairing.sort_compact_by_key(|(created_at, kind, _, _)| (*created_at, *kind));
    for (created_at, rumor_kind, content, guard) in pending_pairing {
        if !auth_store::session_current(session_gen) {
            return Ok(added);
        }
        let wrap_id = guard.wrap_id.clone();
        match pairing_handle_message(rumor_kind, content, created_at).await {
            Ok(_) => {
                if auth_store::session_current(session_gen)
                    && let Ok(mut seen) = seen_events_lock().lock()
                {
                    seen.insert(wrap_id);
                }
                added += 1;
            }
            Err(e) => {
                log::debug!(
                    "Pending Marmot pairing message (kind {rumor_kind}) handling failed: {e}"
                );
            }
        }
        drop(guard);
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
        let _ = process_incoming_group_events_locked(vec![event], true, false, session_gen).await;
    });
}

struct BatchIngestSummary {
    processed: usize,
    failed_groups: HashSet<String>,
}

async fn process_incoming_group_events_locked(
    ordered: Vec<Event>,
    notify_live: bool,
    bypass_seen: bool,
    session_gen: u64,
) -> BatchIngestSummary {
    let mut summary = BatchIngestSummary {
        processed: 0,
        failed_groups: HashSet::new(),
    };
    if ordered.is_empty() || !auth_store::session_current(session_gen) {
        return summary;
    }
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return summary;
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

    for (group_key, mut events) in by_group {
        let lock = group_commit_lock(&group_key);
        let _guard = lock.lock().await;
        if !auth_store::session_current(session_gen) {
            return summary;
        }
        events.sort_compact_by_key(|e| (e.created_at, e.id));

        let mut all_ops: Vec<StoragePartitionOp> = Vec::new();
        let mut newly_seen_eids: Vec<String> = Vec::new();
        let mut batch_effects: Vec<MarmotDrainedEffects> = Vec::new();
        let mut latest_groups: Option<Vec<MarmotGroupSummary>> = None;
        let mut group_processed = 0usize;
        let mut group_failed = false;

        for event in events {
            if !auth_store::session_current(session_gen) {
                return summary;
            }
            let eid = event.id.to_hex();
            if !bypass_seen {
                let already_seen = seen_events_lock()
                    .lock()
                    .map(|s| s.contains(&eid))
                    .unwrap_or(false);
                if already_seen {
                    continue;
                }
            }
            let proc = match call_marmot_engine(MarmotWorkerRequest::ProcessGroupEvent {
                event: event.clone(),
            })
            .await
            {
                Ok(MarmotWorkerResponse::ProcessedEvent(p)) => *p,
                Ok(_) => {
                    log::warn!("Unexpected response from Marmot ProcessGroupEvent for {group_key}");
                    group_failed = true;
                    continue;
                }
                Err(e) => {
                    log::warn!("Marmot ProcessGroupEvent failed for {group_key}: {e}");
                    group_failed = true;
                    continue;
                }
            };
            all_ops.extend(proc.partition_ops);
            if let Some(groups) = proc.groups {
                latest_groups = Some(groups);
            }
            match &proc.outcome {
                Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::Retryable { .. })
                | Err(_) => {
                    group_failed = true;
                }
                Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::PeelDeferred {
                    ..
                }) => {}
                _ => {
                    newly_seen_eids.push(eid);
                }
            }
            if !proc.effects.messages.is_empty()
                || matches!(
                    proc.outcome,
                    Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::ApplicationMessage(_))
                        | Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::EpochAdvanced { .. })
                )
            {
                group_processed += 1;
            }
            batch_effects.push(proc.effects);
        }

        if !all_ops.is_empty()
            && let Err(e) = commit_partition_ops(&pubkey_hex, &all_ops).await
        {
            log::error!(
                "Failed persisting Marmot batch partitions for {group_key}: {e}; skipping cursor advance"
            );
            summary.failed_groups.insert(group_key);
            continue;
        }

        if !newly_seen_eids.is_empty()
            && let Ok(mut seen) = seen_events_lock().lock()
        {
            for eid in newly_seen_eids {
                seen.insert(eid);
            }
        }
        if let Some(groups) = latest_groups {
            refresh_group_signal(groups);
        }
        summary.processed += group_processed;
        for eff in batch_effects {
            apply_drained_effects(&pubkey_hex, eff, notify_live, session_gen).await;
        }

        // Advance convergence once per group batch after ingest.
        if group_key != "__unknown__" && auth_store::session_current(session_gen) {
            match call_marmot_engine(MarmotWorkerRequest::AdvanceConvergence {
                mls_group_id_hex: Some(group_key.clone()),
            })
            .await
            {
                Ok(MarmotWorkerResponse::Convergence(conv)) => {
                    if let Err(e) = commit_partition_ops(&pubkey_hex, &conv.partition_ops).await {
                        log::error!(
                            "Failed persisting AdvanceConvergence for {group_key}: {e}"
                        );
                        group_failed = true;
                    } else {
                        refresh_group_signal(conv.groups);
                        apply_drained_effects(&pubkey_hex, conv.effects, notify_live, session_gen)
                            .await;
                        for rel in conv.releases {
                            dispatch_convergence_release(
                                &pubkey_hex,
                                &group_key,
                                rel,
                                session_gen,
                            )
                            .await;
                        }
                        if conv.next_cutoff_delay_ms.is_some() {
                            arm_convergence_timer(
                                pubkey_hex.clone(),
                                group_key.clone(),
                                session_gen,
                            );
                        }
                    }
                }
                Ok(_) => {
                    log::warn!("Unexpected response from Marmot AdvanceConvergence for {group_key}");
                    group_failed = true;
                }
                Err(e) => {
                    log::warn!("Marmot AdvanceConvergence failed for {group_key}: {e}");
                    group_failed = true;
                }
            }
        }

        if group_failed {
            summary.failed_groups.insert(group_key);
        }
    }

    summary
}

async fn sync_group_messages() -> Result<usize, String> {
    sync_group_messages_subset(None, false).await
}

async fn sync_group_messages_subset(
    only_groups: Option<&[String]>,
    recovery_resync: bool,
) -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    let groups: Vec<MarmotGroupSummary> = MARMOT_GROUPS
        .peek()
        .iter()
        .filter(|g| {
            only_groups
                .is_none_or(|list| list.iter().any(|id| id == &g.mls_group_id_hex))
        })
        .cloned()
        .collect();
    if groups.is_empty() {
        return Ok(0);
    }
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let pubkey_hex = active_pubkey_hex().ok();

    let mut cursor_map: HashMap<(String, String), u64> =
        match call_marmot_engine(MarmotWorkerRequest::GetGroupSyncCursors).await {
            Ok(MarmotWorkerResponse::GroupSyncCursors { cursors }) => cursors
                .into_iter()
                .map(|(gid, r, ts)| ((gid, r), ts))
                .collect(),
            _ => HashMap::new(),
        };

    let mut all_events: Vec<Event> = Vec::new();
    let mut seen_fetch_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let mut cursor_updates: Vec<(String, String, u64)> = Vec::new();
    let default_relays = fallback_group_relays();

    for group in &groups {
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        if group.lifecycle == GroupLifecycle::Disbanded
            || group.is_removed
            || group.quarantined_reason.is_some()
        {
            continue;
        }
        let target_relays = if group.relays.is_empty() {
            default_relays.clone()
        } else {
            group.relays.clone()
        };
        relay::nip11_info::ensure_nip11_for(target_relays.clone());
        let connected_urls =
            relay::coverage::ensure_gossip_relays_connected(&client, &target_relays).await;
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        if connected_urls.is_empty() {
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

        for parsed_relay in connected_urls {
            if !auth_store::session_current(session_gen) {
                return Ok(0);
            }
            let relay_str = parsed_relay.to_string();
            let norm_relay = relay_str.trim_end_matches('/').to_ascii_lowercase();
            let cursor_key = (group.mls_group_id_hex.clone(), norm_relay.clone());
            let prev_cursor = cursor_map.get(&cursor_key).copied();
            // On recovery resync, bypass stale high-water cursors so missed
            // commits/events prior to the cursor are actually re-fetched.
            let since_ts = if recovery_resync {
                None
            } else {
                prev_cursor.map(|c| Timestamp::from(c.saturating_sub(SYNC_CURSOR_OVERLAP_SECS)))
            };

            let mut max_seen_ts = prev_cursor.unwrap_or(0);
            let mut synced_via_nip77 = false;
            let mut relay_fetch_complete = false;

            // 1. Prefer NIP-77 Negentropy down-sync when the relay advertises
            //    NIP-77 and is not in the negative cache.
            if relay::nip11_info::supports_nip77(&parsed_relay) {
                let mut neg_filter = Filter::new()
                    .kind(Kind::MlsGroupMessage)
                    .custom_tags(SingleLetterTag::LOWERCASE_H, route_h_tags.clone());
                if let Some(since) = since_ts {
                    neg_filter = neg_filter.since(since);
                }
                let opts = nostr_sdk::relay::SyncOptions::new()
                    .direction(nostr_sdk::relay::SyncDirection::Down)
                    .initial_timeout(Duration::from_secs(8));
                match nostr_client::sync_filter_with_relays_deduped(
                    &client,
                    neg_filter.clone(),
                    vec![parsed_relay.clone()],
                    opts,
                    1,
                )
                .await
                {
                    Ok(report) if report.succeeded > 0 => {
                        match client.database().query(neg_filter).await {
                            Ok(db_events) => {
                                synced_via_nip77 = true;
                                relay_fetch_complete = true;
                                for ev in db_events {
                                    max_seen_ts = max_seen_ts.max(ev.created_at.as_secs());
                                    if seen_fetch_ids.insert(ev.id) {
                                        all_events.push(ev);
                                    }
                                }
                            }
                            Err(e) => {
                                log::warn!(
                                    "Local DB query after NIP-77 sync failed for group {} on {relay_str}: {e}",
                                    group.name
                                );
                            }
                        }
                    }
                    Ok(report) => {
                        let unsupported = report.failed.iter().any(|(_, msg)| {
                            let l = msg.to_ascii_lowercase();
                            l.contains("unsupported") || l.contains("negentropy")
                        });
                        if unsupported {
                            relay::nip11_info::mark_nip77_unsupported(&relay_str);
                        }
                    }
                    Err(_) => {
                        relay::nip11_info::mark_nip77_unsupported(&relay_str);
                    }
                }
            }

            // 2. Fallback (or standard) per-(group, relay) cursor-paginated
            //    REQ with 500-event clamp detection (`RELAY_REPLAY_PAGE_LIMIT`).
            if !synced_via_nip77 {
                let page_limit = relay::nip11_info::effective_max_limit(&parsed_relay)
                    .map(|l| l.clamp(50, RELAY_REPLAY_PAGE_LIMIT))
                    .unwrap_or(RELAY_REPLAY_PAGE_LIMIT);
                let mut until_ts: Option<Timestamp> = None;
                let mut seen_page_ids: HashSet<nostr::event::EventId> = HashSet::new();
                let mut fetch_errored = false;
                let mut reached_end = false;
                for _page in 0..MAX_SYNC_PAGES_PER_GROUP {
                    if !auth_store::session_current(session_gen) {
                        return Ok(0);
                    }
                    let mut filter = Filter::new()
                        .kind(Kind::MlsGroupMessage)
                        .custom_tags(SingleLetterTag::LOWERCASE_H, route_h_tags.clone())
                        .limit(page_limit);
                    if let Some(since) = since_ts {
                        filter = filter.since(since);
                    }
                    if let Some(u) = until_ts {
                        filter = filter.until(u);
                    }

                    match relay::connection::fetch_events_from_relays(
                        &client,
                        filter,
                        vec![relay_str.clone()],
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
                                max_seen_ts = max_seen_ts.max(ev.created_at.as_secs());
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
                            // Detect relay page clamping (either `page_limit` or 500-event hard cap).
                            if page_len < page_limit && page_len < RELAY_REPLAY_PAGE_LIMIT {
                                reached_end = true;
                                break;
                            }
                            let Some(oldest) = min_ts else {
                                reached_end = true;
                                break;
                            };
                            if let Some(since) = since_ts
                                && oldest <= since
                            {
                                reached_end = true;
                                break;
                            }
                            if new_in_page == 0 || until_ts == Some(oldest) {
                                if oldest.as_secs() == 0 {
                                    reached_end = true;
                                    break;
                                }
                                until_ts = Some(Timestamp::from(oldest.as_secs().saturating_sub(1)));
                            } else {
                                until_ts = Some(oldest);
                            }
                        }
                        Err(e) => {
                            log::warn!(
                                "Failed to sync kind-445 events for group {} on {relay_str}: {e}",
                                group.name
                            );
                            fetch_errored = true;
                            break;
                        }
                    }
                }
                relay_fetch_complete = !fetch_errored && reached_end;
            }

            if relay_fetch_complete && max_seen_ts > prev_cursor.unwrap_or(0) {
                cursor_map.insert(cursor_key, max_seen_ts);
                cursor_updates.push((group.mls_group_id_hex.clone(), norm_relay, max_seen_ts));
            }
        }
    }

    let ingest = process_incoming_group_events_locked(
        all_events,
        false,
        recovery_resync,
        session_gen,
    )
    .await;

    // Never advance high-water cursors for groups whose ingestion or persistence
    // encountered an error/retryable failure.
    if ingest.failed_groups.contains("__unknown__") {
        cursor_updates.clear();
    } else if !ingest.failed_groups.is_empty() {
        cursor_updates.retain(|(gid, _, _)| !ingest.failed_groups.contains(gid));
    }

    if !cursor_updates.is_empty()
        && auth_store::session_current(session_gen)
        && let Some(ref pk) = pubkey_hex
        && let Ok(MarmotWorkerResponse::Mutation(m)) =
            call_marmot_engine(MarmotWorkerRequest::UpdateGroupSyncCursors {
                updates: cursor_updates,
            })
            .await
    {
        commit_partition_ops(pk, &m.partition_ops).await?;
    }

    Ok(ingest.processed)
}

// ---------------------------------------------------------------------------
// Device pairing (`marmot-pairing` SAS), `0x800e` Device Group, & `0x8010` PQ ReInit
// ---------------------------------------------------------------------------

async fn fetch_own_key_package_event_by_id(
    kp_event_id_hex: &str,
) -> Result<Event, String> {
    let pubkey_hex = active_pubkey_hex()?;
    let our_pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let event_id = nostr::event::EventId::from_hex(kp_event_id_hex.trim())
        .map_err(|e| format!("Invalid peer KeyPackage event ID: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;

    let id_filter = Filter::new()
        .id(event_id)
        .author(our_pk)
        .kind(Kind::Custom(KIND_KEY_PACKAGE))
        .limit(1);

    // 1. Check local database first.
    if let Ok(local) = client.database().query(id_filter.clone()).await
        && let Some(ev) = local.into_iter().find(|e| e.id == event_id)
    {
        return Ok(ev);
    }

    // 2. Query our NIP-65 write relays + pool by event ID.
    let write_relays = fallback_group_relays();
    let connected: Vec<String> =
        relay::coverage::ensure_gossip_relays_connected(&client, &write_relays)
            .await
            .into_iter()
            .map(|u| u.to_string())
            .collect();
    if !connected.is_empty()
        && let Ok(events) = relay::connection::fetch_events_from_relays(
            &client,
            id_filter.clone(),
            connected.clone(),
            Duration::from_secs(6),
        )
        .await
        && let Some(ev) = events.into_iter().find(|e| e.id == event_id)
    {
        return Ok(ev);
    }

    if let Ok(events) = nostr_client::fetch(id_filter, nostr_client::FetchProfile::Std).await
        && let Some(ev) = events.into_iter().find(|e| e.id == event_id)
    {
        return Ok(ev);
    }

    // 3. Fallback: fetch all of our own kind-30443 KeyPackages and match ID.
    let (all_kps, _, _) = fetch_peer_key_packages_raw(&client, our_pk).await;
    all_kps
        .into_iter()
        .find(|e| e.id == event_id)
        .ok_or_else(|| {
            format!(
                "Could not fetch new device KeyPackage event {} from relays; wait a moment and retry",
                kp_event_id_hex
            )
        })
}

async fn execute_pairing_link_device_commit(
    device_group_id_hex: &str,
    peer_kp_event: Event,
    peer_slot_hex: String,
    session_gen: u64,
) -> Result<MarmotGroupSummary, String> {
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(device_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let relays = fallback_group_relays();
    let res = match call_marmot_engine(MarmotWorkerRequest::PairingLinkDeviceCommit {
        device_group_id_hex: device_group_id_hex.to_string(),
        peer_kp_event,
        peer_slot_hex,
        relays,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::DeviceLink(r) => *r,
        _ => return Err("Unexpected response from Marmot PairingLinkDeviceCommit".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    refresh_group_signal(res.groups);
    Box::pin(apply_drained_effects(
        &pubkey_hex,
        res.effects,
        false,
        session_gen,
    ))
    .await;

    if !res.is_founding
        && let (Some(commit_ev), Some(pending_ref)) = (res.commit_event_445, res.pending_ref)
    {
        if let Some(summary) = publish_staged_commit_classified(
            &pubkey_hex,
            &res.device_group_id_hex,
            pending_ref,
            commit_ev,
            res.group_relays,
            res.welcomes,
            &HashMap::new(),
            session_gen,
        )
        .await?
        {
            return Ok(summary);
        }
    } else if !res.welcomes.is_empty() {
        deliver_outbound_welcomes(
            &res.device_group_id_hex,
            res.welcomes,
            &HashMap::new(),
            session_gen,
        )
        .await?;
    }

    MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == res.device_group_id_hex)
        .cloned()
        .ok_or_else(|| "Device group summary unavailable after linking".to_string())
}

pub async fn pairing_start_new_device(
    kp_event_id_hex: String,
    kp_ref_hex: String,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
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
            partition_ops,
        } => {
            commit_partition_ops(&pubkey_hex, &partition_ops).await?;
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingStartNewDevice".to_string()),
    }
}

/// High-level new-device pairing starter: ensures our primary `0x0001`
/// KeyPackage is published on relays, uses its REAL published event ID +
/// KeyPackageRef (never reusing `kp_ref` as `kp_event_id`), and broadcasts
/// `PairingRequest (452)` to our own `kind 10050` inbox.
pub async fn pairing_start_new_device_flow() -> Result<Option<MarmotPairingStatus>, String> {
    ensure_initialized_async().await?;
    let mut health = match call_marmot_engine(MarmotWorkerRequest::CheckOwnKeyPackageHealth {
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::KeyPackageHealth(h) => *h,
        _ => return Err("Unexpected response from CheckOwnKeyPackageHealth".to_string()),
    };
    if health.primary_published_event_id_hex.is_none() || health.primary_kp_ref_hex.is_none() {
        ensure_key_package_published().await?;
        health = match call_marmot_engine(MarmotWorkerRequest::CheckOwnKeyPackageHealth {
            now_secs: timestamp::now_secs(),
        })
        .await?
        {
            MarmotWorkerResponse::KeyPackageHealth(h) => *h,
            _ => return Err("Unexpected response from CheckOwnKeyPackageHealth".to_string()),
        };
    }
    let kp_event_id_hex = health
        .primary_published_event_id_hex
        .ok_or_else(|| "Primary KeyPackage has not been confirmed by relays yet".to_string())?;
    let kp_ref_hex = health
        .primary_kp_ref_hex
        .ok_or_else(|| "Primary KeyPackageRef unavailable".to_string())?;
    let (status, outbound_kind, outbound_content) =
        pairing_start_new_device(kp_event_id_hex, kp_ref_hex).await?;
    if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
        publish_pairing_message_to_self(kind, content).await?;
    }
    Ok(status)
}

pub async fn pairing_handle_message(
    kind: u16,
    content: String,
    created_at: u64,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let (status, outbound_kind, outbound_content, partition_ops) = match call_marmot_engine(
        MarmotWorkerRequest::PairingHandleMessage {
            kind,
            content,
            created_at,
            now_secs: timestamp::now_secs(),
        },
    )
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
            partition_ops,
        } => (status, outbound_kind, outbound_content, partition_ops),
        _ => return Err("Unexpected response from Marmot PairingHandleMessage".to_string()),
    };

    // Persist dirty partition ops (e.g. `DeviceGroupWelcomeExpectation`) BEFORE
    // publishing any outbound pairing step (`Reveal 454` / `Confirm 455` / `Cancel 456`).
    commit_partition_ops(&pubkey_hex, &partition_ops).await?;
    if status.is_some() {
        *MARMOT_PAIRING_STATUS.write() = status.clone();
    }

    if let (Some(out_kind), Some(out_content)) = (outbound_kind, outbound_content.clone())
        && auth_store::session_current(session_gen)
    {
        publish_pairing_message_to_self(out_kind, out_content).await?;
    }

    // Existing device reached `Linked` -> found or link the `0x800e` device group
    // and deliver the device-group Welcome to the new device!
    if let Some(ref st) = status
        && st.ready_to_link_group
        && let Some(ref dg_id) = st.device_group_id_hex
        && auth_store::session_current(session_gen)
    {
        let cached = pairing_peer_kp_cache_lock()
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        let (peer_kp_ev, peer_slot_hex) = match cached {
            Some(pair) => pair,
            None => {
                let eid = st
                    .peer_key_package_event_id_hex
                    .as_deref()
                    .ok_or_else(|| "Missing peer KeyPackage event ID on Linked status".to_string())?;
                let ev = fetch_own_key_package_event_by_id(eid).await?;
                (ev, String::new())
            }
        };
        execute_pairing_link_device_commit(dg_id, peer_kp_ev, peer_slot_hex, session_gen).await?;
    }

    Ok((status, outbound_kind, outbound_content))
}

pub async fn pairing_answer_existing_device(
    kp_event_id_hex: String,
    kp_ref_hex: String,
    peer_kp_event: Option<Event>,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    match call_marmot_engine(MarmotWorkerRequest::PairingAnswerExistingDevice {
        kp_event_id_hex,
        kp_ref_hex,
        peer_kp_event,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
            partition_ops,
        } => {
            commit_partition_ops(&pubkey_hex, &partition_ops).await?;
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingAnswerExistingDevice".to_string()),
    }
}

/// High-level existing-device pairing answer: reads the incoming request's
/// `peer_key_package_event_id_hex`, fetches and verifies that `kind 30443`
/// KeyPackage from relays, caches it for the post-SAS `LinkDevice` commit,
/// and broadcasts `PairingAnswer (453)`.
pub async fn pairing_answer_existing_device_flow() -> Result<Option<MarmotPairingStatus>, String> {
    ensure_initialized_async().await?;
    let current = MARMOT_PAIRING_STATUS
        .peek()
        .clone()
        .ok_or_else(|| "No incoming device pairing request received yet".to_string())?;
    let peer_eid = current
        .peer_key_package_event_id_hex
        .ok_or_else(|| "Incoming pairing request is missing KeyPackage event ID".to_string())?;
    let peer_ref = current
        .peer_key_package_ref_hex
        .ok_or_else(|| "Incoming pairing request is missing KeyPackageRef".to_string())?;
    let peer_kp_ev = fetch_own_key_package_event_by_id(&peer_eid).await?;
    let (status, outbound_kind, outbound_content) =
        pairing_answer_existing_device(peer_eid, peer_ref, Some(peer_kp_ev.clone())).await?;
    let peer_slot = status
        .as_ref()
        .and_then(|s| s.peer_slot_hex.clone())
        .unwrap_or_default();
    if let Ok(mut cache) = pairing_peer_kp_cache_lock().lock() {
        *cache = Some((peer_kp_ev, peer_slot));
    }
    if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
        publish_pairing_message_to_self(kind, content).await?;
    }
    Ok(status)
}

pub async fn pairing_confirm_sas(
    device_group_id_hex: Option<String>,
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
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
            partition_ops,
        } => {
            // Persist `DeviceGroupWelcomeExpectation` BEFORE returning `Confirm (455)`.
            commit_partition_ops(&pubkey_hex, &partition_ops).await?;
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingConfirmSas".to_string()),
    }
}

pub async fn pairing_confirm_sas_flow(
    device_group_id_hex: Option<String>,
) -> Result<Option<MarmotPairingStatus>, String> {
    let (status, outbound_kind, outbound_content) =
        pairing_confirm_sas(device_group_id_hex).await?;
    if let (Some(kind), Some(content)) = (outbound_kind, outbound_content) {
        publish_pairing_message_to_self(kind, content).await?;
    }
    Ok(status)
}

pub async fn pairing_cancel(
) -> Result<(Option<MarmotPairingStatus>, Option<u16>, Option<String>), String> {
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    if let Ok(mut cache) = pairing_peer_kp_cache_lock().lock() {
        *cache = None;
    }
    match call_marmot_engine(MarmotWorkerRequest::PairingCancel).await? {
        MarmotWorkerResponse::PairingStep {
            status,
            outbound_kind,
            outbound_content,
            partition_ops,
        } => {
            commit_partition_ops(&pubkey_hex, &partition_ops).await?;
            *MARMOT_PAIRING_STATUS.write() = status.clone();
            Ok((status, outbound_kind, outbound_content))
        }
        _ => Err("Unexpected response from Marmot PairingCancel".to_string()),
    }
}

/// Request single-use private KeyPackages (`kind 459`) from a sibling device
/// inside our trusted `0x800e` Device Group so we can admit it to existing chats.
pub async fn request_sibling_private_key_packages(
    device_group_id_hex: &str,
    target_slot_hex: &str,
    ciphersuite: u16,
    want: u32,
) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(device_group_id_hex);
    let _guard = lock.lock().await;
    let enc = match call_marmot_engine(MarmotWorkerRequest::DeviceGroupRequestPrivateKeyPackages {
        device_group_id_hex: device_group_id_hex.to_string(),
        target_slot_hex: target_slot_hex.to_string(),
        ciphersuite,
        want,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::EncryptedApp(e) => *e,
        _ => {
            return Err(
                "Unexpected response from DeviceGroupRequestPrivateKeyPackages".to_string(),
            );
        }
    };
    commit_partition_ops(&pubkey_hex, &enc.partition_ops).await?;
    apply_drained_effects(&pubkey_hex, enc.effects, false, session_gen).await;
    drop(_guard);

    let mut relays = enc.group_relays;
    if relays.is_empty() {
        relays = fallback_group_relays();
    }
    if let Some(outer_ev) = enc.outer_event {
        if let Ok(mut seen) = seen_events_lock().lock() {
            seen.insert(outer_ev.id.to_hex());
        }
        publish_queue::enqueue_targeted(outer_ev, QueueEventType::Group, relays, HashMap::new())
            .await?;
    } else if enc.queued_intent_id_hex.is_some() {
        arm_convergence_timer(
            pubkey_hex,
            device_group_id_hex.to_string(),
            session_gen,
        );
    }
    Ok(())
}

/// Add our own linked sibling devices into an existing `0x800d` chat group via
/// `SendIntent::AddOwnAccountDevices` (which queues `kind 461` sibling Welcomes
/// over our trusted Device Group automatically on commit confirmation).
/// If no validated sibling private KeyPackages are cached yet, automatically
/// broadcasts an inner `kind 459` `PrivateKeyPackageRequest` inside the trusted
/// device group so online siblings supply them.
pub async fn sync_own_devices_into_chat(
    chat_group_id_hex: &str,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(chat_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    match call_marmot_engine(MarmotWorkerRequest::DeviceGroupAddOwnDevicesToChat {
        chat_group_id_hex: chat_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await
    {
        Ok(MarmotWorkerResponse::StagedCommit(s)) => {
            finish_staged_commit_flow(&pubkey_hex, chat_group_id_hex, *s, session_gen).await
        }
        Ok(_) => Err("Unexpected response from DeviceGroupAddOwnDevicesToChat".to_string()),
        Err(err) if err.contains("no validated sibling private KeyPackages") => {
            drop(_guard);
            let device_group_id = MARMOT_GROUPS
                .peek()
                .iter()
                .find(|g| g.is_device_group)
                .map(|g| g.mls_group_id_hex.clone());
            let chat_suite = MARMOT_GROUPS
                .peek()
                .iter()
                .find(|g| g.mls_group_id_hex == chat_group_id_hex)
                .map(|g| g.ciphersuite)
                .unwrap_or(CIPHERSUITE_PQ_0X0020);
            if let Some(dg_id) = device_group_id {
                let _ = request_sibling_private_key_packages(&dg_id, "", chat_suite, 4).await;
                return Err(
                    "Requested private KeyPackages from your linked devices; try syncing again once they respond."
                        .to_string(),
                );
            }
            Err(err)
        }
        Err(err) => Err(err),
    }
}

/// Inspect aggregate privacy-safe readiness to upgrade a classical `0x0001`
/// group to Post-Quantum `0x0020` via `0x8010` `ReInit`.
pub async fn get_reinit_readiness(mls_group_id_hex: &str) -> Result<MarmotReinitReadiness, String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::GetReinitReadiness {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        target_ciphersuite: CIPHERSUITE_PQ_0X0020,
    })
    .await?
    {
        MarmotWorkerResponse::ReinitReadiness(r) => Ok(r),
        _ => Err("Unexpected response from Marmot GetReinitReadiness".to_string()),
    }
}

/// Broadcast an inner `kind 462` `ReInitKeyPackageRequest` inside a classical
/// group so member leaves automatically reply with fresh `0x0020` PQ offers (`463`).
pub async fn request_reinit_key_packages(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(mls_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let enc = match call_marmot_engine(MarmotWorkerRequest::RequestReinitKeyPackages {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        target_ciphersuite: CIPHERSUITE_PQ_0X0020,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::EncryptedApp(e) => *e,
        _ => return Err("Unexpected response from Marmot RequestReinitKeyPackages".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &enc.partition_ops).await?;
    apply_drained_effects(&pubkey_hex, enc.effects, false, session_gen).await;
    drop(_guard);

    let mut relays = enc.group_relays;
    if relays.is_empty() {
        relays = fallback_group_relays();
    }
    if let Some(outer_ev) = enc.outer_event {
        if let Ok(mut seen) = seen_events_lock().lock() {
            seen.insert(outer_ev.id.to_hex());
        }
        publish_queue::enqueue_targeted(outer_ev, QueueEventType::Group, relays, HashMap::new())
            .await?;
    } else if enc.queued_intent_id_hex.is_some() {
        arm_convergence_timer(
            pubkey_hex,
            mls_group_id_hex.to_string(),
            session_gen,
        );
    }
    Ok(())
}

/// Upgrade a classical `0x0001` group to Post-Quantum `0x0020`:
/// - Checks `reinit_readiness`.
/// - If peer `0x0020` KeyPackage offers (`463`) are still missing, broadcasts
///   inner `kind 462` to request them and returns a progress status message.
/// - Once all required offers are present, stages and publishes the Phase-1
///   `ReInit` Commit (`0x8010`). Phase 2 (`complete_reinit_phase2`) fires
///   automatically once the predecessor group settles.
pub async fn upgrade_group_to_post_quantum(mls_group_id_hex: &str) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let readiness = get_reinit_readiness(mls_group_id_hex).await?;
    if !readiness.all_capabilities_ready {
        return Err(format!(
            "Cannot upgrade yet: {}/{} member devices advertise Post-Quantum (0x0020) support",
            readiness.capability_ready_leaves, readiness.total_leaves
        ));
    }
    if !readiness.all_offers_ready {
        request_reinit_key_packages(mls_group_id_hex).await?;
        return Ok(format!(
            "Requested post-quantum keys from peers ({}/{} offers ready). Try upgrading again once peers respond.",
            readiness.offer_ready_leaves, readiness.offer_required_leaves
        ));
    }
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(mls_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::StageReinitCommit {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        target_ciphersuite: CIPHERSUITE_PQ_0X0020,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot StageReinitCommit".to_string()),
    };
    let _ = finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await?;
    Ok("Post-quantum ReInit commit published; successor group will open once settled.".to_string())
}

/// Complete Phase 2 of a settled `0x8010` `ReInit` as `primary_creator`:
/// creates the Epoch-1 `0x0020` successor group `G_new`, persists partitions,
/// updates `MARMOT_GROUPS`, and delivers Epoch-1 Welcomes to all members.
pub async fn complete_reinit_phase2(old_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(old_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let res = match call_marmot_engine(MarmotWorkerRequest::CompleteReinitPhase2 {
        old_group_id_hex: old_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::ReinitPhase2(r) => *r,
        _ => return Err("Unexpected response from Marmot CompleteReinitPhase2".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    refresh_group_signal(res.groups);
    Box::pin(apply_drained_effects(
        &pubkey_hex,
        res.effects,
        false,
        session_gen,
    ))
    .await;
    if !res.welcomes.is_empty() {
        deliver_outbound_welcomes(
            &res.new_group.mls_group_id_hex,
            res.welcomes,
            &HashMap::new(),
            session_gen,
        )
        .await?;
    }
    Ok(res.new_group)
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
