//! Marmot / MLS (RFC 9420) encrypted group chat store.
//!
//! Manages the signed-in account's [`MarmotEngine`] inside account-scoped
//! encrypted storage, signs mandatory `0x8009` account identity proofs,
//! publishes current-profile kind `30443` KeyPackages to NIP-65 write relays,
//! sends and unwraps NIP-59 gift-wrapped kind `444` Welcomes strictly over
//! kind `10050` inbox relays, enforces publish-before-apply for MLS Commits,
//! buffers out-of-order future-epoch kind `445` events, and encrypts/decrypts
//! group events.

use nostrblue_protocol::CompactSortExt;
use crate::platform::{os_notify, secure_storage, spawn as platform_spawn, timestamp};
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::{auth_store, dms, nostr_client, publish_queue, relay, signer};
use dioxus::prelude::*;
use nostr::prelude::{Event, Filter, Kind, PublicKey, SingleLetterTag, UnsignedEvent};
use nostrblue_marmot::marmot::{
    validate_kind_445_tags, DecryptedMarmotMessage, MarmotEngine, MarmotGroupSummary,
    MarmotProcessedEvent, KIND_GROUP_MESSAGE, KIND_INNER_CHAT_RUMOR, KIND_KEY_PACKAGE,
    KIND_LEGACY_KEY_PACKAGE, KIND_WELCOME_RUMOR,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const MAX_MESSAGES_PER_GROUP: usize = 500;
const MAX_PENDING_FUTURE_PER_GROUP: usize = 64;
const MAX_PENDING_FUTURE_TOTAL: usize = 256;
const MAX_PENDING_BYTES_PER_GROUP: usize = 512 * 1024;
const MAX_PENDING_BYTES_TOTAL: usize = 2 * 1024 * 1024;
const PENDING_FUTURE_TTL_SECS: u64 = 15 * 60;
const KEY_PACKAGE_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;
const LEGACY_KP_RELAY_LIST_KIND: u16 = 10051;
/// Maximum `#h` tags placed in a single kind-445 REQ filter per relay
/// (matching MDK's `GROUP_BATCH_ROUTES = 50`).
pub const GROUP_BATCH_ROUTES: usize = 50;

#[derive(Clone)]
struct BufferedFutureEvent {
    event: Event,
    buffered_at: u64,
    approx_bytes: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PendingOutboundWelcome {
    id: String,
    mls_group_id_hex: String,
    invited_pubkey_hex: String,
    inbox_urls: Vec<String>,
    welcome_rumor_444: UnsignedEvent,
    created_at: u64,
}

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

/// O(1) per-group reactive store of decrypted MLS group messages keyed by
/// `mls_group_id_hex`. Using [`GlobalEntityStore`] ensures incoming messages
/// in one group never re-render or recompute timelines in other MLS groups.
pub static MARMOT_MESSAGES: GlobalEntityStore<String, Vec<DecryptedMarmotMessage>> =
    Global::new(|| EntityMap::new(256));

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

/// Incoming kind-444 Welcomes waiting to be accepted.
pub static MARMOT_PENDING_WELCOMES: GlobalSignal<Vec<PendingMarmotWelcome>> =
    Signal::global(Vec::new);

/// Active published KeyPackageRef hex for the current session (if published).
pub static MARMOT_KEY_PACKAGE_REF: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Currently active MLS group ID when `/dms` has an MLS thread open, so live
/// arrivals mark the room read immediately instead of firing OS notifications.
pub static ACTIVE_MLS_GROUP: GlobalSignal<Option<String>> = Signal::global(|| None);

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

static ENGINE: OnceLock<Mutex<Option<MarmotEngine>>> = OnceLock::new();
static LOADED_PUBKEY: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static SEEN_EVENTS: OnceLock<Mutex<BoundedSeenSet<String>>> = OnceLock::new();
/// Future-epoch / out-of-order kind-445 events buffered per `nostr_group_id_hex`
/// strictly on outer ChaCha20-Poly1305 peel failure until an intervening Commit
/// advances the local epoch. Bounded by row + byte caps + TTL, dropping new
/// arrivals at cap so an attacker can never evict legitimate earlier commits.
static PENDING_FUTURE_EVENTS: OnceLock<Mutex<HashMap<String, Vec<BufferedFutureEvent>>>> =
    OnceLock::new();
static STATE_SAVE_GEN: AtomicU64 = AtomicU64::new(0);
static LAST_WRITTEN_STATE_GEN: AtomicU64 = AtomicU64::new(0);
static MESSAGES_SAVE_GEN: AtomicU64 = AtomicU64::new(0);
static LAST_WRITTEN_MESSAGES_GEN: AtomicU64 = AtomicU64::new(0);
/// Async write mutexes serializing all encrypted vault writes so out-of-order
/// background tasks can never roll back MLS epoch state or message history.
static STATE_WRITE_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static MESSAGES_WRITE_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
/// Per-group async commit mutex serializing `stage_*` → relay `OK` → `commit_pending`/`abort_pending_commit`.
static GROUP_COMMIT_LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();
/// Engine-wide read/write lock protecting cross-group snapshot persistence:
/// - App message sends and normal incoming event batches take `.read()` (so
///   distinct groups make progress concurrently when no commit is staged).
/// - Staged commit lifecycles (`stage_*` → relay `OK` → `commit_pending` /
///   `abort_pending_commit`) take `.write()` so another group can never advance
///   its sender ratchet while snapshot persistence is suppressed by an
///   uncommitted `PendingCommit` (preventing AEAD key/nonce reuse on rollback).
static ENGINE_SNAPSHOT_LOCK: OnceLock<tokio::sync::RwLock<()>> = OnceLock::new();
/// Set whenever a snapshot persist was deferred while a commit was pending, so
/// `abort_pending_commit` flushes any dirty state immediately afterward.
static SNAPSHOT_DIRTY: AtomicBool = AtomicBool::new(false);

fn engine_snapshot_lock() -> &'static tokio::sync::RwLock<()> {
    ENGINE_SNAPSHOT_LOCK.get_or_init(|| tokio::sync::RwLock::new(()))
}

fn state_write_mutex() -> &'static tokio::sync::Mutex<()> {
    STATE_WRITE_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn messages_write_mutex() -> &'static tokio::sync::Mutex<()> {
    MESSAGES_WRITE_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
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

fn engine_lock() -> &'static Mutex<Option<MarmotEngine>> {
    ENGINE.get_or_init(|| Mutex::new(None))
}

fn loaded_pubkey_lock() -> &'static Mutex<Option<String>> {
    LOADED_PUBKEY.get_or_init(|| Mutex::new(None))
}

fn seen_events_lock() -> &'static Mutex<BoundedSeenSet<String>> {
    SEEN_EVENTS.get_or_init(|| Mutex::new(BoundedSeenSet::new(SEEN_EVENTS_CAPACITY)))
}

fn pending_future_lock() -> &'static Mutex<HashMap<String, Vec<BufferedFutureEvent>>> {
    PENDING_FUTURE_EVENTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pending_outbound_welcomes_key(pubkey_hex: &str) -> String {
    format!("marmot_outbound_welcomes_{}", pubkey_hex.to_ascii_lowercase())
}

async fn load_pending_outbound_welcomes(pubkey_hex: &str) -> Vec<PendingOutboundWelcome> {
    let key = pending_outbound_welcomes_key(pubkey_hex);
    match secure_storage::lookup_blob(&key).await {
        secure_storage::BlobLookup::Found(json) if !json.is_empty() => {
            serde_json::from_str(&json).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

async fn save_pending_outbound_welcomes(
    pubkey_hex: &str,
    items: &[PendingOutboundWelcome],
) {
    let key = pending_outbound_welcomes_key(pubkey_hex);
    if let Ok(json) = serde_json::to_string(items) {
        let _ = secure_storage::set_blob(&key, &json).await;
    }
}

async fn persist_pending_outbound_welcome(
    pubkey_hex: &str,
    welcome: PendingOutboundWelcome,
) {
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
    let pending = load_pending_outbound_welcomes(&pubkey_hex).await;
    if pending.is_empty() {
        return;
    }
    let mut remaining = Vec::new();
    let now = timestamp::now_secs();
    for item in pending {
        if !auth_store::session_current(session_gen) {
            return;
        }
        // Expire undeliverable pending Welcomes after 7 days.
        if now.saturating_sub(item.created_at) > 7 * 24 * 60 * 60 {
            continue;
        }
        let Ok(peer_pk) = PublicKey::parse(&item.invited_pubkey_hex) else {
            continue;
        };
        match signer::gift_wrap(&*active_signer, peer_pk, item.welcome_rumor_444.clone()).await {
            Ok(wrapped) => {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                if publish_queue::enqueue_targeted(
                    wrapped,
                    QueueEventType::Group,
                    item.inbox_urls.clone(),
                    HashMap::new(),
                )
                .await
                .is_err()
                {
                    remaining.push(item);
                }
            }
            Err(_) => {
                remaining.push(item);
            }
        }
    }
    save_pending_outbound_welcomes(&pubkey_hex, &remaining).await;
}

fn state_storage_key(pubkey_hex: &str) -> String {
    format!("marmot_mls_state_{}", pubkey_hex.to_ascii_lowercase())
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

/// RAII guard mirroring MDK's `PendingCommitCleanupGuard`: if an async task
/// staging a commit is cancelled, dropped mid-await, or returns early before
/// committing/aborting, Drop aborts the uncommitted `PendingCommit` so the
/// local MLS group is never wedged in an uncommitted epoch.
struct PendingCommitCleanupGuard {
    mls_group_id_hex: String,
    active: bool,
}

impl PendingCommitCleanupGuard {
    fn arm(mls_group_id_hex: impl Into<String>) -> Self {
        Self {
            mls_group_id_hex: mls_group_id_hex.into(),
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for PendingCommitCleanupGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Ok(mut guard) = engine_lock().lock()
            && let Some(engine) = guard.as_mut()
        {
            if let Err(e) = engine.abort_pending_commit(&self.mls_group_id_hex) {
                log::warn!(
                    "PendingCommitCleanupGuard failed aborting commit for {}: {e}",
                    self.mls_group_id_hex
                );
            } else {
                SNAPSHOT_DIRTY.store(true, Ordering::SeqCst);
            }
        }
    }
}

/// Export an engine snapshot AND mint its monotonic `generation` strictly
/// while the caller holds `engine_lock()` so out-of-order tasks can never
/// persist an older sender ratchet state over a newer one.
fn export_engine_snapshot_locked(engine: &MarmotEngine) -> Result<(u64, String, String), String> {
    let snapshot = engine.export_snapshot()?;
    let key = state_storage_key(engine.identity_pubkey_hex());
    let generation = STATE_SAVE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    Ok((generation, key, snapshot))
}

async fn persist_engine_snapshot_now(
    generation: u64,
    key: String,
    snapshot: String,
) -> Result<(), String> {
    let _write_guard = state_write_mutex().lock().await;
    let latest = STATE_SAVE_GEN.load(Ordering::SeqCst);
    let last_written = LAST_WRITTEN_STATE_GEN.load(Ordering::SeqCst);
    if generation != latest || generation <= last_written {
        return Ok(());
    }
    secure_storage::set_blob(&key, &snapshot)
        .await
        .map_err(|e| format!("Failed to persist encrypted MLS state: {e}"))?;
    LAST_WRITTEN_STATE_GEN.store(generation, Ordering::SeqCst);
    Ok(())
}

fn spawn_persist_engine_snapshot(generation: u64, key: String, snapshot: String) {
    platform_spawn::spawn_detached(async move {
        let _write_guard = state_write_mutex().lock().await;
        let latest = STATE_SAVE_GEN.load(Ordering::SeqCst);
        let last_written = LAST_WRITTEN_STATE_GEN.load(Ordering::SeqCst);
        if generation != latest || generation <= last_written {
            return;
        }
        match secure_storage::set_blob(&key, &snapshot).await {
            Ok(()) => {
                LAST_WRITTEN_STATE_GEN.store(generation, Ordering::SeqCst);
            }
            Err(e) => {
                log::warn!("Background MLS state persist failed: {e}");
            }
        }
    });
}

fn capture_messages_snapshot() -> Option<(u64, String, String)> {
    let pubkey_hex = active_pubkey_hex().ok()?;
    let map = MARMOT_MESSAGES.resolve().snapshot_entries();
    let json = serde_json::to_string(&map).ok()?;
    let generation = MESSAGES_SAVE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    Some((generation, messages_storage_key(&pubkey_hex), json))
}

async fn persist_messages_now() {
    let Some((generation, key, json)) = capture_messages_snapshot() else {
        return;
    };
    let _write_guard = messages_write_mutex().lock().await;
    let latest = MESSAGES_SAVE_GEN.load(Ordering::SeqCst);
    let last_written = LAST_WRITTEN_MESSAGES_GEN.load(Ordering::SeqCst);
    if generation != latest || generation <= last_written {
        return;
    }
    match secure_storage::set_blob(&key, &json).await {
        Ok(()) => {
            LAST_WRITTEN_MESSAGES_GEN.store(generation, Ordering::SeqCst);
        }
        Err(e) => {
            log::warn!("Failed to persist encrypted MLS message log: {e}");
        }
    }
}

fn spawn_persist_messages() {
    let Some((generation, key, json)) = capture_messages_snapshot() else {
        return;
    };
    platform_spawn::spawn_detached(async move {
        let _write_guard = messages_write_mutex().lock().await;
        let latest = MESSAGES_SAVE_GEN.load(Ordering::SeqCst);
        let last_written = LAST_WRITTEN_MESSAGES_GEN.load(Ordering::SeqCst);
        if generation != latest || generation <= last_written {
            return;
        }
        match secure_storage::set_blob(&key, &json).await {
            Ok(()) => {
                LAST_WRITTEN_MESSAGES_GEN.store(generation, Ordering::SeqCst);
            }
            Err(e) => {
                log::warn!("Background MLS message log persist failed: {e}");
            }
        }
    });
}

fn refresh_group_signal_locked(engine: &MarmotEngine) {
    *MARMOT_GROUPS.write() = engine.list_groups();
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
///
/// Reads `MARMOT_GROUPS` reactively so Dioxus components automatically update
/// subscriptions when groups are created, joined, left, or rotate relays.
pub fn active_subscription_targets_by_relay() -> Vec<(String, Vec<String>)> {
    let groups = MARMOT_GROUPS.read();
    if groups.is_empty() {
        return Vec::new();
    }
    let mut by_relay: std::collections::BTreeMap<String, BTreeSet<String>> =
        std::collections::BTreeMap::new();
    let mut fallback_cache: Option<Vec<String>> = None;
    for g in groups.iter() {
        if g.nostr_group_id_hex.is_empty() {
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
                    by_relay
                        .entry(r.clone())
                        .or_default()
                        .insert(g.nostr_group_id_hex.clone());
                }
            }
        } else {
            for r in non_empty_relays {
                by_relay
                    .entry(r.to_string())
                    .or_default()
                    .insert(g.nostr_group_id_hex.clone());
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
    // Invalidate any in-flight background vault writes from the prior account.
    STATE_SAVE_GEN.fetch_add(1, Ordering::SeqCst);
    MESSAGES_SAVE_GEN.fetch_add(1, Ordering::SeqCst);
    SNAPSHOT_DIRTY.store(false, Ordering::SeqCst);
    if let Ok(mut guard) = engine_lock().lock() {
        *guard = None;
    }
    if let Ok(mut loaded) = loaded_pubkey_lock().lock() {
        *loaded = None;
    }
    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.clear();
    }
    if let Ok(mut pending) = pending_future_lock().lock() {
        pending.clear();
    }
    *MARMOT_GROUPS.write() = Vec::new();
    if dioxus::core::Runtime::try_current().is_some() {
        MARMOT_MESSAGES.resolve().clear_entries();
    }
    *MARMOT_PENDING_WELCOMES.write() = Vec::new();
    *MARMOT_KEY_PACKAGE_REF.write() = None;
    *ACTIVE_MLS_GROUP.write() = None;
}

/// Async initialization: loads the signed-in account's [`MarmotEngine`] AND
/// encrypted decrypted-message history from the large-blob vault (IndexedDB on
/// web, `0o600` encrypted files on desktop/Android), migrating any legacy
/// `secure_storage` entry transparently.
pub async fn ensure_initialized_async() -> Result<(), String> {
    let pubkey_hex = active_pubkey_hex()?;
    let already_loaded = {
        let engine_matches = engine_lock()
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|e| e.identity_pubkey_hex().eq_ignore_ascii_case(&pubkey_hex)))
            .unwrap_or(false);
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

    let state_key = state_storage_key(&pubkey_hex);
    let msgs_key = messages_storage_key(&pubkey_hex);
    let saved_state_lookup = secure_storage::lookup_blob(&state_key).await;
    let saved_messages_lookup = secure_storage::lookup_blob(&msgs_key).await;

    // Abort if the signed-in account changed while awaiting storage I/O.
    if active_pubkey_hex().ok().as_deref() != Some(pubkey_hex.as_str()) {
        return Ok(());
    }

    // Fail closed on storage/decrypt/vault errors — NEVER silently wipe an
    // existing MLS keystore or message log by reinitializing a fresh engine.
    let saved_state = match saved_state_lookup {
        secure_storage::BlobLookup::Found(s) => Some(s),
        secure_storage::BlobLookup::NotFound => None,
        secure_storage::BlobLookup::Error(e) => {
            return Err(format!(
                "Unable to access encrypted MLS keystore (refusing to overwrite existing groups): {e}"
            ));
        }
    };
    let saved_messages_json = match saved_messages_lookup {
        secure_storage::BlobLookup::Found(s) => Some(s),
        secure_storage::BlobLookup::NotFound => None,
        secure_storage::BlobLookup::Error(e) => {
            return Err(format!(
                "Unable to access encrypted MLS message log (refusing to overwrite): {e}"
            ));
        }
    };

    let restored_messages: HashMap<String, Vec<DecryptedMarmotMessage>> = match saved_messages_json
        .as_deref()
    {
        Some(json) if !json.is_empty() => serde_json::from_str(json).map_err(|e| {
            format!("Corrupt persisted MLS message history (refusing to overwrite): {e}")
        })?,
        _ => HashMap::new(),
    };

    let fresh_snapshot_to_persist: Option<(u64, String, String)> = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let mut loaded = loaded_pubkey_lock()
            .lock()
            .map_err(|_| "MLS loaded-pubkey lock poisoned".to_string())?;

        // Re-check after awaiting in case a concurrent caller already completed init.
        let concurrent_done = guard
            .as_ref()
            .is_some_and(|e| e.identity_pubkey_hex().eq_ignore_ascii_case(&pubkey_hex))
            && loaded
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(&pubkey_hex));
        if concurrent_done {
            return Ok(());
        }

        let (mut engine, mut should_persist) = match saved_state.as_deref() {
            Some(saved) if !saved.is_empty() => {
                let restored = MarmotEngine::import_snapshot(saved).map_err(|e| {
                    format!(
                        "Failed to restore persisted MLS keystore (refusing to wipe groups): {e}"
                    )
                })?;
                (restored, false)
            }
            _ => (MarmotEngine::new(&pubkey_hex)?, true),
        };
        if engine.prune_retired_key_packages(timestamp::now_secs()) > 0 {
            should_persist = true;
        }

        let to_persist = if should_persist {
            export_engine_snapshot_locked(&engine).ok()
        } else {
            None
        };
        refresh_group_signal_locked(&engine);
        *MARMOT_KEY_PACKAGE_REF.write() =
            secure_storage::get_secret(&kp_ref_storage_key(&pubkey_hex));
        *guard = Some(engine);
        *loaded = Some(pubkey_hex.clone());
        to_persist
    };

    if !restored_messages.is_empty() {
        let store = MARMOT_MESSAGES.resolve();
        let mut seen_guard = seen_events_lock().lock().ok();
        for (gid, msgs) in restored_messages {
            let mut entry = store.peek_entry(&gid).unwrap_or_default();
            for msg in msgs {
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
    }

    if let Some((save_gen, key, snapshot)) = fresh_snapshot_to_persist {
        let _ = persist_engine_snapshot_now(save_gen, key, snapshot).await;
    }

    Ok(())
}

/// Ensure the local MLS leaf key carries a signed `0x8009` AccountIdentityProofV2
/// (unpublished `kind 450` Schnorr authorization, signed once per MLS leaf key).
async fn ensure_account_identity_proof_signed() -> Result<(), String> {
    ensure_initialized_async().await?;
    let now = timestamp::now_secs();
    let unsigned_req = {
        let guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_ref()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        if engine.has_account_identity_proof() {
            return Ok(());
        }
        engine.account_identity_proof_request(now)?
    };

    let active_signer = signer::get_signer()
        .ok_or_else(|| "No active signer available to authorize MLS leaf key".to_string())?
        .as_nostr_signer();
    let signed = active_signer
        .sign_event(unsigned_req)
        .await
        .map_err(|e| format!("Failed to sign kind-450 MLS identity proof: {e}"))?;

    let _snap_read = engine_snapshot_lock().read().await;
    let state_snap = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        engine.set_signed_account_identity_proof(&signed)?;
        if engine.has_any_pending_commit() {
            SNAPSHOT_DIRTY.store(true, Ordering::SeqCst);
            None
        } else {
            Some(export_engine_snapshot_locked(engine)?)
        }
    };
    if let Some((save_gen, key, snapshot)) = state_snap {
        persist_engine_snapshot_now(save_gen, key, snapshot).await?;
    }
    drop(_snap_read);
    Ok(())
}

/// Create and publish a current-profile kind-`30443` Marmot KeyPackage to the
/// account's NIP-65 write relays using this device's stable random `kp_slot_id`
/// and scheduling the prior KeyPackage for 24-hour grace-window GC.
pub async fn publish_key_package() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_account_identity_proof_signed().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let write_relays = fallback_group_relays();
    let now = timestamp::now_secs();

    let _snap_read = engine_snapshot_lock().read().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    // Stage the new KeyPackage WITHOUT retiring the previously active KP yet.
    // If signing or enqueue fails, we discard the orphaned KeyPackageBundle so
    // the previously active KP stays intact and no unreferenced private keys leak.
    let (builder, kp_ref_hex, pubkey_hex) = {
        let guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_ref()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let (builder, kp_ref_hex) = engine.stage_key_package_event(now)?;
        (builder, kp_ref_hex, engine.identity_pubkey_hex().to_string())
    };
    drop(_snap_read);

    let signed_event = match publish_queue::signing::sign_event_builder(builder).await {
        Ok(ev) => ev,
        Err(e) => {
            if let Ok(mut guard) = engine_lock().lock()
                && let Some(engine) = guard.as_mut()
            {
                engine.discard_staged_key_package(&kp_ref_hex);
            }
            return Err(e);
        }
    };
    if !auth_store::session_current(session_gen) {
        if let Ok(mut guard) = engine_lock().lock()
            && let Some(engine) = guard.as_mut()
        {
            engine.discard_staged_key_package(&kp_ref_hex);
        }
        return Err("Account session changed".to_string());
    }
    if let Err(e) = publish_queue::enqueue_targeted(
        signed_event,
        QueueEventType::Group,
        write_relays,
        HashMap::new(),
    )
    .await
    {
        if let Ok(mut guard) = engine_lock().lock()
            && let Some(engine) = guard.as_mut()
        {
            engine.discard_staged_key_package(&kp_ref_hex);
        }
        return Err(e);
    }

    // Signing and enqueue succeeded: now retire the previous KP (24h grace) and persist.
    let _snap_read = engine_snapshot_lock().read().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let state_pair = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        engine.commit_key_package_rotation(kp_ref_hex.clone(), now);
        if engine.has_any_pending_commit() {
            SNAPSHOT_DIRTY.store(true, Ordering::SeqCst);
            None
        } else {
            Some(export_engine_snapshot_locked(engine)?)
        }
    };
    if let Some((save_gen, key, snapshot)) = state_pair {
        persist_engine_snapshot_now(save_gen, key, snapshot).await?;
    }
    drop(_snap_read);

    let _ = secure_storage::set_secret(&kp_ref_storage_key(&pubkey_hex), &kp_ref_hex);
    *MARMOT_KEY_PACKAGE_REF.write() = Some(kp_ref_hex.clone());
    Ok(kp_ref_hex)
}

/// Create a new current-profile Marmot MLS encrypted group locally with the
/// signed-in account as founding admin.
pub async fn create_group(name: String, description: String) -> Result<MarmotGroupSummary, String> {
    let trimmed = name.trim().to_string();
    if trimmed.is_empty() {
        return Err("Group name cannot be empty".to_string());
    }
    ensure_account_identity_proof_signed().await?;
    let relays = fallback_group_relays();

    let _snap_read = engine_snapshot_lock().read().await;
    let (summary, state_snap) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let summary = engine.create_group(trimmed, description.trim().to_string(), relays, Vec::new())?;
        let state_snap = if engine.has_any_pending_commit() {
            SNAPSHOT_DIRTY.store(true, Ordering::SeqCst);
            None
        } else {
            Some(export_engine_snapshot_locked(engine)?)
        };
        refresh_group_signal_locked(engine);
        (summary, state_snap)
    };
    if let Some((save_gen, key, snapshot)) = state_snap {
        persist_engine_snapshot_now(save_gen, key, snapshot).await?;
    }
    drop(_snap_read);
    Ok(summary)
}

/// Resolve candidate relays where `peer_pk` publishes kind-`30443` KeyPackages:
/// canonical NIP-65 `kind 10002` write relays, unioned with legacy `kind 10051`
/// KeyPackage relay lists (read-only compatibility).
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

    // Extract newest kind-10002 write relays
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
                        && !u.is_empty() && !urls.contains(u) {
                            urls.push(u.clone());
                        }
            }
        }
    }

    // Union legacy kind-10051 relays for backwards compatibility
    if let Some(newest_10051) = relay_list_events
        .iter()
        .filter(|e| e.kind.as_u16() == LEGACY_KP_RELAY_LIST_KIND)
        .max_by_key(|e| e.created_at)
    {
        for tag in newest_10051.tags.iter() {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) == Some("relay")
                && let Some(u) = slice.get(1)
                    && !u.is_empty() && !urls.contains(u) {
                        urls.push(u.clone());
                    }
        }
    }

    urls
}

/// Fetch a peer's newest valid kind-`30443` (or legacy `443`) KeyPackage from
/// their NIP-65 write relays + pool, verify their kind-`10050` inbox relays,
/// stage + publish-confirm the kind-`445` Commit (publish-before-apply), merge
/// locally, and send a NIP-59 gift-wrapped kind-`444` Welcome strictly to
/// their kind-`10050` inbox relays.
pub async fn invite_member(mls_group_id_hex: &str, peer_input: &str) -> Result<String, String> {
    ensure_account_identity_proof_signed().await?;
    let peer_pk = PublicKey::parse(peer_input.trim())
        .map_err(|e| format!("Invalid peer npub or hex pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;

    // 1. Verify peer has kind-10050 inbox relays BEFORE staging any MLS commit
    //    so we never advance the epoch for an unreachable invitee.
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

    // 2. Fetch peer KeyPackages from peer's NIP-65 write relays (∪ legacy 10051) + pool.
    let kp_filter = Filter::new()
        .author(peer_pk)
        .kinds([
            Kind::Custom(KIND_KEY_PACKAGE),
            Kind::Custom(KIND_LEGACY_KEY_PACKAGE),
        ])
        .limit(20);
    let peer_kp_relays = resolve_peer_key_package_relays(&client, peer_pk).await;
    let mut kp_events: Vec<Event> = Vec::new();
    if !peer_kp_relays.is_empty() {
        let filtered_kp_relays: Vec<String> = peer_kp_relays
            .into_iter()
            .filter(|u| !relay::is_relay_blocked(u))
            .collect();
        if !filtered_kp_relays.is_empty() {
            let eph_guard = relay::coverage::connect_ephemeral_relays_guarded(
                &client,
                &filtered_kp_relays,
            )
            .await;
            if !eph_guard.connected.is_empty()
                && let Ok(targeted) = relay::connection::fetch_events_from_relays(
                    &client,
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

    let now = timestamp::now_secs();
    // Deduplicate by event ID, drop expired (>30d) packages, and prefer modern kind 30443.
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

    // 3. Serialize staging + relay OK + commit/abort per group AND hold the
    //    engine snapshot write lock so no other group advances its sender
    //    ratchet while a pending commit is uncommitted. Drop both locks BEFORE
    //    awaiting `signer::gift_wrap` (which can prompt NIP-07/46/55).
    let session_gen = auth_store::session_generation();
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    let _snap_write = engine_snapshot_lock().write().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed during MLS invite".to_string());
    }
    let (bundle, commit_relays) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let mut group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        if group_relays.is_empty() {
            group_relays = fallback_group_relays();
        }
        let mut last_err = String::from("No compatible peer KeyPackage found");
        let mut staged = None;
        for candidate in &kp_events {
            match engine.stage_add_member(mls_group_id_hex, candidate, now) {
                Ok(b) => {
                    staged = Some(b);
                    break;
                }
                Err(e) => {
                    log::debug!("Skipping peer KeyPackage {}: {e}", candidate.id);
                    last_err = e;
                }
            }
        }
        let bundle = staged.ok_or(last_err)?;
        (bundle, group_relays)
    };
    let mut pending_guard = PendingCommitCleanupGuard::arm(mls_group_id_hex);

    // 4. Publish kind-445 Commit to group relays and confirm >=1 relay OK BEFORE merging.
    let commit_id_hex = bundle.commit_event_445.id.to_hex();
    let publish_res =
        nostr_client::send_presigned_event_confirmed(bundle.commit_event_445, commit_relays).await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed during MLS invite commit".to_string());
    }
    let commit_accepted = publish_res.as_ref().is_ok_and(|r| r.is_success());
    if !commit_accepted {
        pending_guard.disarm();
        let dirty_snapshot = {
            if let Ok(mut guard) = engine_lock().lock()
                && let Some(engine) = guard.as_mut()
            {
                let _ = engine.abort_pending_commit(mls_group_id_hex);
                if SNAPSHOT_DIRTY.swap(false, Ordering::SeqCst) && !engine.has_any_pending_commit() {
                    export_engine_snapshot_locked(engine).ok()
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((save_gen, k, s)) = dirty_snapshot {
            let _ = persist_engine_snapshot_now(save_gen, k, s).await;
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

    // 5. Commit confirmed by relay — advance local epoch & persist.
    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.insert(commit_id_hex);
    }
    let state_pair = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        engine.commit_pending(mls_group_id_hex)?;
        pending_guard.disarm();
        SNAPSHOT_DIRTY.store(false, Ordering::SeqCst);
        let pair = export_engine_snapshot_locked(engine)?;
        refresh_group_signal_locked(engine);
        pair
    };
    persist_engine_snapshot_now(state_pair.0, state_pair.1, state_pair.2).await?;
    // Release commit & snapshot locks BEFORE awaiting external signer `gift_wrap`.
    drop(_snap_write);
    drop(_commit_guard);

    // Persist the outbound Welcome rumor immediately AFTER the commit merged so
    // a failed NIP-07/46 signing prompt or app restart never strands the newly
    // added member in the ratchet tree without receiving their Welcome.
    let pending_welcome_id = bundle
        .welcome_rumor_444
        .id
        .map(|id| id.to_hex())
        .unwrap_or_else(|| format!("{}:{}:{}", mls_group_id_hex, bundle.invited_pubkey_hex, now));
    let owner_pk_hex = active_pubkey_hex().ok();
    if let Some(ref owner_pk) = owner_pk_hex {
        persist_pending_outbound_welcome(
            owner_pk,
            PendingOutboundWelcome {
                id: pending_welcome_id.clone(),
                mls_group_id_hex: mls_group_id_hex.to_string(),
                invited_pubkey_hex: bundle.invited_pubkey_hex.clone(),
                inbox_urls: inbox_urls.clone(),
                welcome_rumor_444: bundle.welcome_rumor_444.clone(),
                created_at: now,
            },
        )
        .await;
    }

    // 6. NIP-59 gift-wrap the kind-444 Welcome rumor and deliver strictly to peer's
    //    kind-10050 inbox relays via `enqueue_targeted`.
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed before sending Welcome".to_string());
    }
    let active_signer = signer::get_signer()
        .ok_or_else(|| "No active signer available to seal Welcome invite".to_string())?
        .as_nostr_signer();
    let wrapped_welcome = signer::gift_wrap(&*active_signer, peer_pk, bundle.welcome_rumor_444)
        .await
        .map_err(|e| format!("Failed to NIP-59 gift-wrap Welcome: {e}"))?;

    publish_queue::enqueue_targeted(
        wrapped_welcome,
        QueueEventType::Group,
        inbox_urls,
        HashMap::new(),
    )
    .await?;

    if let Some(ref owner_pk) = owner_pk_hex {
        remove_pending_outbound_welcome(owner_pk, &pending_welcome_id).await;
    }

    Ok(bundle.invited_pubkey_hex)
}

/// Encrypt and publish a `kind 9` chat message (or arbitrary inner app event)
/// to a Marmot MLS group as an ephemeral-key-signed kind-`445` event.
pub async fn send_app_event(
    mls_group_id_hex: &str,
    inner_kind: u16,
    content: &str,
    tags: Vec<Vec<String>>,
) -> Result<DecryptedMarmotMessage, String> {
    send_app_event_at_epoch(mls_group_id_hex, inner_kind, content, tags, None).await
}

async fn send_app_event_at_epoch(
    mls_group_id_hex: &str,
    inner_kind: u16,
    content: &str,
    tags: Vec<Vec<String>>,
    expected_epoch: Option<u64>,
) -> Result<DecryptedMarmotMessage, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    // Serialize against commits on this group AND flush any queued committable
    // pending proposals (e.g. a peer's `SelfRemove` buffered while offline) so
    // `create_message` is never wedged by `MlsGroupStateError::PendingProposal`.
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if expected_epoch.is_none()
        && let Err(e) = flush_committable_proposals_for_group_locked(mls_group_id_hex, session_gen).await
    {
        log::debug!("Pre-send pending proposal flush for {mls_group_id_hex} deferred: {e}");
    }
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    // Enforce MDK post-reorg mandatory SelfUpdate (`require_replay_rotation`)
    // before encrypting further application messages so sender ratchets can
    // never be reused after restoring or crossing an OwnCommit checkpoint.
    let needs_rotation = engine_lock()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|e| e.needs_replay_rotation(mls_group_id_hex)))
        .unwrap_or(false);
    if needs_rotation {
        if expected_epoch.is_some() {
            return Err(
                "Group state converged and requires a key rotation; please retry sending attachment"
                    .to_string(),
            );
        }
        rotate_group_keys_with_lock(mls_group_id_hex, session_gen).await?;
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
    }

    // Take the engine snapshot read lock so no other group has a staged
    // pending commit while we advance this group's sender ratchet & persist.
    let _snap_read = engine_snapshot_lock().read().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let now = timestamp::now_secs();

    let (outer_event, local_msg, group_relays, state_pair) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let mut group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        if group_relays.is_empty() {
            group_relays = fallback_group_relays();
        }
        let (outer_event, local_msg) = engine.encrypt_group_app_event_at_epoch(
            mls_group_id_hex,
            inner_kind,
            content,
            tags,
            now,
            expected_epoch,
        )?;
        let state_pair = if engine.has_any_pending_commit() {
            SNAPSHOT_DIRTY.store(true, Ordering::SeqCst);
            None
        } else {
            Some(export_engine_snapshot_locked(engine)?)
        };
        (outer_event, local_msg, group_relays, state_pair)
    };

    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.insert(outer_event.id.to_hex());
        seen.insert(local_msg.event_id.clone());
    }
    append_decrypted_message(local_msg.clone());
    if let Some((save_gen, key, snapshot)) = state_pair {
        persist_engine_snapshot_now(save_gen, key, snapshot).await?;
    }
    drop(_snap_read);
    drop(_commit_guard);
    persist_messages_now().await;

    publish_queue::enqueue_targeted(
        outer_event,
        QueueEventType::Group,
        group_relays,
        HashMap::new(),
    )
    .await?;

    Ok(local_msg)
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
        nostrblue_marmot::marmot::KIND_INNER_CHAT_RUMOR,
        trimmed,
        Vec::new(),
    )
    .await
}

/// Encrypt an attachment under Marmot `encrypted-media-v2` (HKDF-SHA256-Expand
/// from `MLS-Exporter("marmot", b"encrypted-media", 32)` + ChaCha20-Poly1305),
/// upload ONLY the ciphertext to Blossom (failing fast — never unencrypted),
/// verify the group epoch did not advance during upload, and send an inner
/// `kind 9` message carrying the exact `imeta` tag (never `blurhash`).
pub async fn send_group_media(
    mls_group_id_hex: &str,
    bytes: Vec<u8>,
    filename: String,
    mime_type: String,
    caption: String,
) -> Result<DecryptedMarmotMessage, String> {
    use nostrblue_marmot::marmot::GroupLifecycle;
    use nostrblue_marmot::marmot_media::{
        encrypt_marmot_media_v2, MarmotMediaAttachment, BLOSSOM_LOCATOR_KIND_V1,
    };

    ensure_initialized_async().await?;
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

    // Strip EXIF/metadata and derive optional dim + ThumbHash (never blurhash)
    // before client-side encryption.
    let cleaned = nostrblue_protocol::media_strip::strip_media_metadata(&bytes, &clean_mime);
    let (dim, _blurhash_omitted, thumbhash) =
        crate::stores::blossom_store::extract_image_placeholder_meta(&cleaned, &clean_mime).await;

    let (upload_epoch, media_secret) = {
        let guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_ref()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let summary = engine.group_summary(mls_group_id_hex)?;
        if summary.lifecycle == GroupLifecycle::Disbanded {
            return Err("Cannot send attachments to a disbanded MLS group".to_string());
        }
        engine.export_media_secret(mls_group_id_hex)?
    };

    let encrypted = encrypt_marmot_media_v2(&media_secret, &cleaned, &clean_mime, &clean_name)?;
    let uploaded_url =
        crate::stores::blossom_store::upload_encrypted_blob(encrypted.ciphertext, None)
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

    // Atomic epoch check inside the same ENGINE lock as `encrypt_group_app_event`
    // eliminates the TOCTOU window between upload and inner locator emission.
    send_app_event_at_epoch(
        mls_group_id_hex,
        KIND_INNER_CHAT_RUMOR,
        caption.trim(),
        vec![attachment.build_imeta_tag()],
        Some(upload_epoch),
    )
    .await
}

/// Download a Marmot encrypted attachment from its `blossom-v1` locator(s),
/// verify `ciphertext_sha256`, decrypt via current or retained past-epoch MLS
/// `encrypted-media` exporter secrets, verify `plaintext_sha256`, and return a
/// safe `data:<mime>;base64,...` URI.
pub async fn fetch_and_decrypt_group_media(
    mls_group_id_hex: &str,
    attachment: &nostrblue_marmot::marmot_media::MarmotMediaAttachment,
) -> Result<String, String> {
    use base64::engine::general_purpose::STANDARD as BASE64_STD;
    use base64::Engine;

    ensure_initialized_async().await?;
    let candidates = {
        let guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_ref()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        engine.candidate_media_secrets(mls_group_id_hex)?
    };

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
            Err(e) => {
                last_err = e;
            }
        }
    }
    let ciphertext = ciphertext.ok_or(last_err)?;
    let plaintext = nostrblue_marmot::marmot_media::decrypt_marmot_media(
        &candidates,
        &ciphertext,
        attachment,
    )?;

    let safe_mime = sanitize_encrypted_media_mime(&attachment.media_type);
    if let Some(blob_url) = crate::platform::download::create_object_url(&plaintext, safe_mime) {
        return Ok(blob_url);
    }
    Ok(format!(
        "data:{};base64,{}",
        safe_mime,
        BASE64_STD.encode(&plaintext)
    ))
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

/// Publish a staged Commit event to group relays with publish-before-apply
/// semantics: merge locally only if ≥1 relay returns `OK`, otherwise roll back.
///
/// Caller MUST hold `group_commit_lock(mls_group_id_hex)` AND
/// `engine_snapshot_lock().write().await`.
async fn publish_and_commit_staged(
    mls_group_id_hex: &str,
    commit_event: Event,
    group_relays: Vec<String>,
    session_gen: u64,
) -> Result<MarmotGroupSummary, String> {
    let mut pending_guard = PendingCommitCleanupGuard::arm(mls_group_id_hex);
    let commit_id = commit_event.id.to_hex();
    let res = nostr_client::send_presigned_event_confirmed(commit_event, group_relays).await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed during MLS commit publish".to_string());
    }
    let accepted = res.as_ref().is_ok_and(|r| r.is_success());
    if !accepted {
        pending_guard.disarm();
        let dirty_snapshot = {
            if let Ok(mut guard) = engine_lock().lock()
                && let Some(engine) = guard.as_mut()
            {
                let _ = engine.abort_pending_commit(mls_group_id_hex);
                if SNAPSHOT_DIRTY.swap(false, Ordering::SeqCst) && !engine.has_any_pending_commit() {
                    export_engine_snapshot_locked(engine).ok()
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((save_gen, k, s)) = dirty_snapshot {
            let _ = persist_engine_snapshot_now(save_gen, k, s).await;
        }
        let detail = match res {
            Err(e) => e,
            Ok(r) => format!(
                "No group relay accepted the MLS Commit ({} failed)",
                r.failed_relays.len()
            ),
        };
        return Err(detail);
    }

    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.insert(commit_id);
    }
    let (summary, state_pair) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let summary = engine.commit_pending(mls_group_id_hex)?;
        pending_guard.disarm();
        SNAPSHOT_DIRTY.store(false, Ordering::SeqCst);
        let state_pair = export_engine_snapshot_locked(engine)?;
        refresh_group_signal_locked(engine);
        (summary, state_pair)
    };
    persist_engine_snapshot_now(state_pair.0, state_pair.1, state_pair.2).await?;
    Ok(summary)
}

/// Auto-commit any authorized queued pending proposals (non-self non-admin
/// `SelfRemove`s and peer `Update`s) for `mls_group_id_hex`.
///
/// Caller MUST already hold `group_commit_lock(mls_group_id_hex)` and MUST NOT
/// hold `engine_snapshot_lock()` (this acquires `.write()` internally).
async fn flush_committable_proposals_for_group_locked(
    mls_group_id_hex: &str,
    session_gen: u64,
) -> Result<bool, String> {
    if !auth_store::session_current(session_gen) {
        return Ok(false);
    }
    let has_committable = engine_lock()
        .lock()
        .ok()
        .and_then(|g| {
            g.as_ref()
                .map(|e| e.has_committable_pending_proposals(mls_group_id_hex))
        })
        .unwrap_or(false);
    if !has_committable {
        return Ok(false);
    }

    let _snap_write = engine_snapshot_lock().write().await;
    if !auth_store::session_current(session_gen) {
        return Ok(false);
    }
    let now = timestamp::now_secs();
    let staged = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let Some(engine) = guard.as_mut() else {
            return Ok(false);
        };
        let mut group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        if group_relays.is_empty() {
            group_relays = fallback_group_relays();
        }
        engine
            .stage_commit_pending_proposals(mls_group_id_hex, now)?
            .map(|(commit_event, _)| (commit_event, group_relays))
    };
    let Some((commit_event, group_relays)) = staged else {
        return Ok(false);
    };
    publish_and_commit_staged(mls_group_id_hex, commit_event, group_relays, session_gen).await?;
    Ok(true)
}

/// Internal SelfUpdate helper for callers that already hold `group_commit_lock(mls_group_id_hex)`.
async fn rotate_group_keys_with_lock(
    mls_group_id_hex: &str,
    session_gen: u64,
) -> Result<u64, String> {
    let _snap_write = engine_snapshot_lock().write().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let now = timestamp::now_secs();
    let (commit_event, group_relays) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let mut group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        if group_relays.is_empty() {
            group_relays = fallback_group_relays();
        }
        let (commit_event, _target_epoch) = engine.stage_self_update(mls_group_id_hex, now)?;
        (commit_event, group_relays)
    };

    let summary =
        publish_and_commit_staged(mls_group_id_hex, commit_event, group_relays, session_gen)
            .await?;
    Ok(summary.epoch)
}

/// Rotate group encryption keys via publish-before-apply MLS SelfUpdate (PCS).
pub async fn rotate_group_keys(mls_group_id_hex: &str) -> Result<u64, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    rotate_group_keys_with_lock(mls_group_id_hex, session_gen).await
}

/// Remove a member (all of their leaves + admin seat) via publish-before-apply Commit.
pub async fn remove_member(
    mls_group_id_hex: &str,
    target_pubkey_hex: &str,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    let _snap_write = engine_snapshot_lock().write().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let now = timestamp::now_secs();
    let (commit_event, group_relays) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let mut group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        if group_relays.is_empty() {
            group_relays = fallback_group_relays();
        }
        let (commit_event, _) =
            engine.stage_remove_member(mls_group_id_hex, target_pubkey_hex, now)?;
        (commit_event, group_relays)
    };
    publish_and_commit_staged(mls_group_id_hex, commit_event, group_relays, session_gen).await
}

/// Update group metadata (name, description, relays, admins, or irreversible
/// disband) via publish-before-apply `AppDataUpdate` Commit.
pub async fn update_group_metadata(
    mls_group_id_hex: &str,
    name: Option<String>,
    description: Option<String>,
    relays: Option<Vec<String>>,
    admin_pubkeys: Option<Vec<String>>,
    disband: bool,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    let _snap_write = engine_snapshot_lock().write().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let now = timestamp::now_secs();
    let (commit_event, group_relays) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let mut group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        if group_relays.is_empty() {
            group_relays = fallback_group_relays();
        }
        let (commit_event, _) = engine.stage_update_group_metadata(
            mls_group_id_hex,
            name,
            description,
            relays,
            admin_pubkeys,
            disband,
            now,
        )?;
        (commit_event, group_relays)
    };
    publish_and_commit_staged(mls_group_id_hex, commit_event, group_relays, session_gen).await
}

/// Leave a Marmot MLS group via `SelfRemove` proposal (`kind 445`) and wipe
/// local state for the group.
pub async fn leave_group(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let now = timestamp::now_secs();
    let (self_remove_event, group_relays) = {
        let _snap_read = engine_snapshot_lock().read().await;
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let mut group_relays = engine
            .group_summary(mls_group_id_hex)
            .map(|g| g.relays)
            .unwrap_or_default();
        if group_relays.is_empty() {
            group_relays = fallback_group_relays();
        }
        let ev = engine.create_self_remove(mls_group_id_hex, now)?;
        (ev, group_relays)
    };

    let _ = publish_queue::enqueue_targeted(
        self_remove_event,
        QueueEventType::Group,
        group_relays,
        HashMap::new(),
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }

    reset_group_local_state_locked(mls_group_id_hex, session_gen).await
}

/// Drop local MLS state & cached messages for a group (used when leaving or
/// recovering from an unrecoverable epoch desync before requesting re-invite).
pub async fn reset_group_local_state(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    reset_group_local_state_locked(mls_group_id_hex, session_gen).await
}

async fn reset_group_local_state_locked(
    mls_group_id_hex: &str,
    session_gen: u64,
) -> Result<(), String> {
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let _snap_write = engine_snapshot_lock().write().await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let state_pair = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        engine.forget_local_group(mls_group_id_hex);
        let pair = export_engine_snapshot_locked(engine)?;
        refresh_group_signal_locked(engine);
        pair
    };
    MARMOT_MESSAGES.resolve().remove_entry(mls_group_id_hex);
    if ACTIVE_MLS_GROUP.peek().as_deref() == Some(mls_group_id_hex) {
        *ACTIVE_MLS_GROUP.write() = None;
    }
    persist_engine_snapshot_now(state_pair.0, state_pair.1, state_pair.2).await?;
    persist_messages_now().await;
    Ok(())
}

/// Dismiss / reject a pending Welcome invite without joining, persisting the
/// handled wrap ID so relays replaying it after restart never resurface it.
pub fn dismiss_welcome(wrap_event_id: &str) {
    MARMOT_PENDING_WELCOMES
        .write()
        .retain(|w| w.wrap_event_id != wrap_event_id);
    if let Ok(mut seen) = seen_events_lock().lock() {
        seen.insert(wrap_event_id.to_string());
    }
    let to_persist = engine_lock().lock().ok().and_then(|mut guard| {
        let engine = guard.as_mut()?;
        engine.mark_welcome_handled(wrap_event_id.to_string());
        if !engine.has_any_pending_commit() {
            export_engine_snapshot_locked(engine).ok()
        } else {
            SNAPSHOT_DIRTY.store(true, Ordering::SeqCst);
            None
        }
    });
    if let Some((save_gen, key, snapshot)) = to_persist {
        spawn_persist_engine_snapshot(save_gen, key, snapshot);
    }
}

/// Accept a pending kind-`444` Welcome invite, join the MLS group, and sync its
/// encrypted messages.
pub async fn accept_welcome(wrap_event_id: &str) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pending = MARMOT_PENDING_WELCOMES
        .peek()
        .iter()
        .find(|w| w.wrap_event_id == wrap_event_id)
        .cloned()
        .ok_or_else(|| "Pending MLS invite not found".to_string())?;

    let _snap_write = engine_snapshot_lock().write().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let (summary, state_pair) = {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        let engine = guard
            .as_mut()
            .ok_or_else(|| "MLS engine not initialized".to_string())?;
        let summary = engine.join_from_welcome(&pending.rumor)?;
        engine.mark_welcome_handled(wrap_event_id.to_string());
        let pair = export_engine_snapshot_locked(engine)?;
        refresh_group_signal_locked(engine);
        (summary, pair)
    };
    persist_engine_snapshot_now(state_pair.0, state_pair.1, state_pair.2).await?;
    drop(_snap_write);
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    MARMOT_PENDING_WELCOMES
        .write()
        .retain(|w| w.wrap_event_id != wrap_event_id);

    // Rotate our published KeyPackage after consuming one in a Welcome so
    // future invitations use fresh init keys (while keeping the previous
    // `last_resort` KP for 24h so concurrent invites still decrypt).
    let rotate_session = session_gen;
    crate::platform::spawn::spawn_forever_catch_unwind("marmot_rotate_kp", async move {
        if !auth_store::session_current(rotate_session) {
            return;
        }
        if let Err(e) = publish_key_package().await {
            log::warn!("Post-Welcome KeyPackage rotation failed: {e}");
        }
    });

    let _ = sync_group_messages().await;

    // Schedule a post-join SelfUpdate (PCS) after initial sync + a 10–30s random
    // jitter window to avoid multi-joiner commit collisions while establishing
    // fresh post-compromise leaf key material for the newly joined device.
    let joined_gid = summary.mls_group_id_hex.clone();
    let self_update_session = session_gen;
    crate::platform::spawn::spawn_forever_catch_unwind("marmot_post_join_self_update", async move {
        let mut jitter_byte = [0u8; 1];
        let _ = getrandom::getrandom(&mut jitter_byte);
        let delay_secs = 10u64 + u64::from(jitter_byte[0] % 21);
        crate::platform::timer::sleep(Duration::from_secs(delay_secs)).await;
        if !auth_store::session_current(self_update_session) {
            return;
        }
        let still_active = MARMOT_GROUPS.peek().iter().any(|g| {
            g.mls_group_id_hex == joined_gid
                && g.lifecycle == nostrblue_marmot::marmot::GroupLifecycle::Active
        });
        if !still_active {
            return;
        }
        if let Err(e) = rotate_group_keys(&joined_gid).await {
            log::debug!("Post-join jittered SelfUpdate for {joined_gid} skipped/deferred: {e}");
        }
    });

    Ok(summary)
}

/// Sync incoming NIP-59 gift-wrapped kind-`444` Welcomes, retry any pending
/// outbound Welcomes, AND sync kind-`445` group events for all joined MLS groups.
pub async fn sync_welcomes_and_messages() -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    flush_pending_outbound_welcomes(session_gen).await;
    let mut processed_count = 0usize;
    processed_count += sync_pending_welcomes().await.unwrap_or(0);
    processed_count += sync_group_messages().await.unwrap_or(0);
    Ok(processed_count)
}

/// Ingest an already-unwrapped NIP-59 gift wrap if its inner rumor is a
/// Marmot kind-`444` Welcome. Returns `true` if a new pending invite was added.
pub fn ingest_unwrapped_welcome(
    wrap_event_id: String,
    unwrapped: &nostr::nips::nip59::UnwrappedGift,
) -> bool {
    let already_handled = engine_lock()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|e| e.is_welcome_handled(&wrap_event_id)))
        .unwrap_or(false);
    if already_handled {
        return false;
    }
    if let Ok(mut seen) = seen_events_lock().lock()
        && !seen.insert(wrap_event_id.clone())
    {
        return false;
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
    let session_gen = auth_store::session_generation();
    let pubkey_hex = active_pubkey_hex()?;
    let our_pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let active_signer = signer::get_signer()
        .ok_or_else(|| "No active signer to unwrap Welcomes".to_string())?
        .as_nostr_signer();

    // Target the user's GOSSIP kind-10050 DM inbox relays (not the general READ pool!).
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
        // User explicitly configured kind-10050 DM inbox relays but none are
        // reachable right now: fail closed instead of leaking `#p` GiftWrap
        // queries to public READ relays (NIP-17 / MIP-02 privacy invariant).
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
        let already_seen = seen_events_lock()
            .lock()
            .map(|s| s.contains(&wrap_id))
            .unwrap_or(false);
        if already_seen {
            continue;
        }
        let Ok(unwrapped) = dms::unwrap_gift_wrap_cached(&*active_signer, &wrap).await else {
            continue;
        };
        if !auth_store::session_current(session_gen) {
            return Ok(added);
        }
        if ingest_unwrapped_welcome(wrap_id, &unwrapped) {
            added += 1;
        }
    }

    Ok(added)
}

/// Process a live `kind 445` group event arriving over the always-on
/// subscription: serialized per-group under `group_commit_lock` and gated on
/// `auth_store::session_current` so incoming events never race with outbound
/// commits or apply across an account switch.
pub fn process_live_group_event(event: Event) {
    let session_gen = auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("marmot_live_group_event", async move {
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
    let h_to_mls: HashMap<String, String> = MARMOT_GROUPS
        .peek()
        .iter()
        .map(|g| (g.nostr_group_id_hex.clone(), g.mls_group_id_hex.clone()))
        .collect();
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
    for (group_key, events) in by_group {
        let lock = group_commit_lock(&group_key);
        let _guard = lock.lock().await;
        if !auth_store::session_current(session_gen) {
            return total;
        }
        let (count, queued_groups) = {
            let _snap_read = engine_snapshot_lock().read().await;
            if !auth_store::session_current(session_gen) {
                return total;
            }
            process_incoming_group_events_inner(events, notify_live)
        };
        total += count;
        // Auto-commit authorized queued proposals (e.g. non-admin `SelfRemove`)
        // AFTER dropping `_snap_read` while still inside `group_commit_lock(&group_key)`.
        for gid in queued_groups {
            if gid == group_key
                && let Err(e) =
                    flush_committable_proposals_for_group_locked(&gid, session_gen).await
            {
                log::debug!("Auto-commit pending proposals for {gid} deferred: {e}");
            }
        }
    }
    total
}

fn process_incoming_group_events_inner(
    mut ordered: Vec<Event>,
    notify_live: bool,
) -> (usize, Vec<String>) {
    if ordered.is_empty() {
        return (0, Vec::new());
    }
    ordered.sort_compact_by_key(|e| (e.created_at, e.id));

    let mut new_messages = Vec::new();
    let mut state_changed = false;
    let mut processed = 0usize;
    let mut state_to_persist: Option<(u64, String, String)> = None;
    let mut proposal_queued_groups: HashSet<String> = HashSet::new();

    {
        let Ok(mut guard) = engine_lock().lock() else {
            return (0, Vec::new());
        };
        let Some(engine) = guard.as_mut() else {
            return (0, Vec::new());
        };

        let mut advanced_groups: HashSet<String> = HashSet::new();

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
                        seen.insert(msg.event_id.clone());
                    }
                    new_messages.push(msg);
                    state_changed = true;
                    processed += 1;
                }
                Ok(MarmotProcessedEvent::EpochAdvanced { .. }) => {
                    if let Ok(mut seen) = seen_events_lock().lock() {
                        seen.insert(eid);
                    }
                    if let Ok(h_tag) = validate_kind_445_tags(&event) {
                        advanced_groups.insert(h_tag);
                    }
                    state_changed = true;
                    processed += 1;
                }
                Ok(MarmotProcessedEvent::ProposalQueued { mls_group_id_hex }) => {
                    if let Ok(mut seen) = seen_events_lock().lock() {
                        seen.insert(eid);
                    }
                    proposal_queued_groups.insert(mls_group_id_hex);
                    state_changed = true;
                    processed += 1;
                }
                Ok(MarmotProcessedEvent::PeelDeferred {
                    nostr_group_id_hex: h_tag,
                    ..
                }) => {
                    // Buffer ONLY outer ChaCha20-Poly1305 peel failures for joined groups
                    // under strict per-group/global row + byte caps + TTL, dropping new
                    // arrivals at cap rather than evicting earlier legitimate commits.
                    let now_ts = timestamp::now_secs();
                    let approx_bytes = event.content.len().saturating_add(256);
                    if engine.has_nostr_group_id(&h_tag)
                        && approx_bytes <= MAX_PENDING_BYTES_PER_GROUP
                        && let Ok(mut pending_map) = pending_future_lock().lock()
                    {
                        for buf in pending_map.values_mut() {
                            buf.retain(|b| {
                                now_ts.saturating_sub(b.buffered_at) <= PENDING_FUTURE_TTL_SECS
                            });
                        }
                        pending_map.retain(|_, buf| !buf.is_empty());

                        let total_buffered: usize = pending_map.values().map(Vec::len).sum();
                        let total_bytes: usize = pending_map
                            .values()
                            .flat_map(|buf| buf.iter())
                            .map(|b| b.approx_bytes)
                            .sum();
                        let buf = pending_map.entry(h_tag).or_default();
                        let group_bytes: usize = buf.iter().map(|b| b.approx_bytes).sum();
                        if !buf.iter().any(|existing| existing.event.id == event.id)
                            && buf.len() < MAX_PENDING_FUTURE_PER_GROUP
                            && total_buffered < MAX_PENDING_FUTURE_TOTAL
                            && group_bytes.saturating_add(approx_bytes)
                                <= MAX_PENDING_BYTES_PER_GROUP
                            && total_bytes.saturating_add(approx_bytes) <= MAX_PENDING_BYTES_TOTAL
                        {
                            buf.push(BufferedFutureEvent {
                                event,
                                buffered_at: now_ts,
                                approx_bytes,
                            });
                        }
                    }
                    log::debug!("Deferred future-epoch kind-445 event {eid} on peel failure");
                }
                Ok(MarmotProcessedEvent::Ignored) => {
                    if let Ok(mut seen) = seen_events_lock().lock() {
                        seen.insert(eid);
                    }
                }
                Err(e) => {
                    log::debug!("Rejected kind-445 event {eid}: {e}");
                }
            }
        }

        // Fixed-point replay of buffered future-epoch events for any group whose
        // epoch just advanced.
        while !advanced_groups.is_empty() {
            let to_replay: Vec<String> = advanced_groups.drain().collect();
            let now_ts = timestamp::now_secs();
            for h_tag in to_replay {
                let candidates = pending_future_lock()
                    .lock()
                    .ok()
                    .and_then(|mut map| map.remove(&h_tag))
                    .unwrap_or_default();
                if candidates.is_empty() {
                    continue;
                }
                let mut still_pending = Vec::new();
                for entry in candidates {
                    if now_ts.saturating_sub(entry.buffered_at) > PENDING_FUTURE_TTL_SECS {
                        continue;
                    }
                    let ev = entry.event;
                    let eid = ev.id.to_hex();
                    match engine.process_group_event(&ev) {
                        Ok(MarmotProcessedEvent::ApplicationMessage(msg)) => {
                            if let Ok(mut seen) = seen_events_lock().lock() {
                                seen.insert(eid);
                                seen.insert(msg.event_id.clone());
                            }
                            new_messages.push(msg);
                            state_changed = true;
                            processed += 1;
                        }
                        Ok(MarmotProcessedEvent::EpochAdvanced { .. }) => {
                            if let Ok(mut seen) = seen_events_lock().lock() {
                                seen.insert(eid);
                            }
                            advanced_groups.insert(h_tag.clone());
                            state_changed = true;
                            processed += 1;
                        }
                        Ok(MarmotProcessedEvent::ProposalQueued { mls_group_id_hex }) => {
                            if let Ok(mut seen) = seen_events_lock().lock() {
                                seen.insert(eid);
                            }
                            proposal_queued_groups.insert(mls_group_id_hex);
                            state_changed = true;
                            processed += 1;
                        }
                        Ok(MarmotProcessedEvent::PeelDeferred { .. }) => {
                            still_pending.push(BufferedFutureEvent {
                                event: ev,
                                buffered_at: entry.buffered_at,
                                approx_bytes: entry.approx_bytes,
                            });
                        }
                        Ok(MarmotProcessedEvent::Ignored) => {
                            if let Ok(mut seen) = seen_events_lock().lock() {
                                seen.insert(eid);
                            }
                        }
                        Err(_) => {
                            // Structural/cryptographic failure after peel: drop permanently.
                        }
                    }
                }
                if !still_pending.is_empty()
                    && let Ok(mut map) = pending_future_lock().lock()
                {
                    let slot = map.entry(h_tag).or_default();
                    for item in still_pending {
                        if slot.len() < MAX_PENDING_FUTURE_PER_GROUP
                            && !slot.iter().any(|existing| existing.event.id == item.event.id)
                        {
                            slot.push(item);
                        }
                    }
                }
            }
        }

        if state_changed {
            // Never persist an engine snapshot while an outbound commit is
            // staged and waiting on relay OK; mark dirty so abort flushes.
            if !engine.has_any_pending_commit() {
                state_to_persist = export_engine_snapshot_locked(engine).ok();
            } else {
                SNAPSHOT_DIRTY.store(true, Ordering::SeqCst);
            }
            refresh_group_signal_locked(engine);
        }
    }

    if let Some((save_gen, key, snapshot)) = state_to_persist {
        spawn_persist_engine_snapshot(save_gen, key, snapshot);
    }

    if !new_messages.is_empty() {
        let our_pk = auth_store::AUTH_STATE
            .peek()
            .pubkey
            .clone()
            .unwrap_or_default();
        let active_gid = ACTIVE_MLS_GROUP.peek().clone();
        let mut active_groups_touched: HashSet<String> = HashSet::new();
        let mut should_notify = false;
        let mut should_notify_calendar = false;
        let mut appended_any = false;

        for msg in new_messages {
            let gid = msg.mls_group_id_hex.clone();
            let is_inbound = !our_pk.is_empty() && !msg.sender_pubkey_hex.eq_ignore_ascii_case(&our_pk);
            let is_chat = msg.kind == KIND_INNER_CHAT_RUMOR;
            let is_calendar_event = matches!(
                msg.kind,
                nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT
                    | nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT
            );
            if append_decrypted_message(msg) {
                appended_any = true;
                if active_gid.as_deref() == Some(gid.as_str()) {
                    active_groups_touched.insert(gid);
                } else if notify_live && is_inbound {
                    if is_calendar_event {
                        should_notify_calendar = true;
                    } else if is_chat {
                        should_notify = true;
                    }
                }
            }
        }

        for gid in active_groups_touched {
            dms::mark_mls_group_read(&gid);
        }
        if appended_any {
            spawn_persist_messages();
        }
        if should_notify_calendar {
            let now_ts = crate::platform::timestamp::now_secs();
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
                Some("/dms"),
                false,
                true,
                false,
            );
        }
        if should_notify {
            let now_ts = crate::platform::timestamp::now_secs();
            crate::stores::ui::notifications::dispatch_category_os_alert(
                nostrblue_protocol::notification_policy::AlertCategory::DirectMessage,
                os_notify::NotifyKind::DirectMessage,
                &format!("mls-dm-{now_ts}"),
                None,
                Some("mls-dm"),
                now_ts,
                None,
                "New encrypted group message",
                "You received a message in an MLS group",
                Some("/dms"),
                false,
                true,
                false,
            );
        }
    }

    (processed, proposal_queued_groups.into_iter().collect())
}

async fn sync_group_messages() -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    let groups = MARMOT_GROUPS.peek().clone();
    if groups.is_empty() {
        return Ok(0);
    }
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;

    // Group active MLS rooms by their relay list so every group fetches
    // directly from the relays advertised in its `0x8004` routing component.
    let mut all_events: Vec<Event> = Vec::new();
    let mut seen_fetch_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let default_relays = fallback_group_relays();

    for group in &groups {
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        let target_relays = if group.relays.is_empty() {
            default_relays.clone()
        } else {
            group.relays.clone()
        };
        // Ensure group `0x8004` relays are in the pool as session-persistent
        // `GOSSIP` relays before issuing targeted REQs (preventing `RelayNotFound`
        // without tearing down sockets used by the live kind-445 watcher).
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
            log::debug!("No group relays reachable for MLS group {}", group.name);
            continue;
        }
        let filter = Filter::new()
            .kind(Kind::Custom(KIND_GROUP_MESSAGE))
            .custom_tag(
                SingleLetterTag::from_char('h').expect("h is ASCII"),
                group.nostr_group_id_hex.clone(),
            )
            .limit(200);

        match relay::connection::fetch_events_from_relays(
            &client,
            filter,
            connected_relays,
            Duration::from_secs(10),
        )
        .await
        {
            Ok(events) => {
                if !auth_store::session_current(session_gen) {
                    return Ok(0);
                }
                for ev in events {
                    if seen_fetch_ids.insert(ev.id) {
                        all_events.push(ev);
                    }
                }
            }
            Err(e) => {
                log::warn!(
                    "Failed to sync kind-445 events for group {}: {e}",
                    group.name
                );
            }
        }
    }

    Ok(process_incoming_group_events_locked(all_events, false, session_gen).await)
}

fn append_decrypted_message(msg: DecryptedMarmotMessage) -> bool {
    let store = MARMOT_MESSAGES.resolve();
    let gid = msg.mls_group_id_hex.clone();
    let mut entry = store.peek_entry(&gid).unwrap_or_default();
    if entry.iter().any(|m| m.event_id == msg.event_id) {
        return false;
    }
    entry.push(msg);
    entry.sort_compact_by_key(|m| (m.created_at, m.event_id.clone()));
    if entry.len() > MAX_MESSAGES_PER_GROUP {
        let excess = entry.len() - MAX_MESSAGES_PER_GROUP;
        entry.drain(0..excess);
    }
    store.insert_entry(gid, entry);
    true
}
