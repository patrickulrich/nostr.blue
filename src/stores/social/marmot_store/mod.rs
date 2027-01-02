//! Marmot / MLS (RFC 9420 + MDK) encrypted group chat store.
//!
//! Powered directly by MDK (`cgka-engine`, `transport-nostr-peeler`,
//! `marmot-pairing`) over dirty-partition encrypted storage (workspace SQLite
//! with ChaCha20-Poly1305 on Native Desktop/Android, and IndexedDB `STORE_BLOBS`
//! with the lazy `/marmot-worker.js` sidecar on Web WASM).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
    MARMOT_DEVICE_SYNC_PROGRESS, MARMOT_GROUP_ALERTS, MARMOT_GROUP_HAS_OLDER,
    MARMOT_HISTORY_NOTICES, MARMOT_IMPORT_STATE, MARMOT_MESSAGES_REVISION, MARMOT_PAIRING_STATUS,
    MARMOT_PEER_PQ_ALERTS, MARMOT_PENDING_SENDS, MARMOT_PUSH_GOSSIP_STATUS, MARMOT_REJOIN_STATUS,
    MARMOT_SIGN_IN_ALERTS,
    MarmotDeviceSyncProgress, MarmotGroupRejoinStatus, MarmotHistoryNotice,
    MarmotPairingApprovalOptions, MarmotPeerKpStatus, MarmotPendingSend, MarmotPendingSendState,
    MarmotSignInAlertsStore, PeerKpAvailability,
};
pub use nostrblue_core::lifecycle::{
    ACTIVE_MLS_GROUP, MARMOT_GROUPS, MARMOT_KEY_PACKAGE_REF, MARMOT_MESSAGES, MARMOT_OPTED_IN,
    MARMOT_PENDING_WELCOMES, MARMOT_READINESS_STATE, MarmotReadinessState, PendingMarmotWelcome,
};
use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::marmot_types::{
    CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020, DecryptedMarmotMessage, GroupLifecycle,
    KIND_GROUP_RECOVERY_RUMOR, KIND_INNER_CHAT_RUMOR, KIND_INNER_EDIT, KIND_INNER_POLL,
    KIND_INNER_REACTION, KIND_INNER_THREAD_REPLY, KIND_KEY_PACKAGE, KIND_LEGACY_KEY_PACKAGE,
    KIND_PQ_WELCOME_RUMOR, KIND_WELCOME_RUMOR, MAX_RATCHET_TREE_BLOB_SIZE_BYTES,
    MarmotConvergenceRelease, MarmotDeclinePendingResult, MarmotDeviceSecuritySummary,
    MarmotDiagnosticsSnapshot, MarmotDrainedEffects, MarmotGroupAlert, MarmotGroupSummary,
    MarmotHistoryImportBatch, MarmotHistoryImportProvenance, MarmotLinkedDeviceInfo,
    MarmotOutboundRecoveryRumor, MarmotOutboundWelcome, MarmotOwnedKeyPackageHealth,
    MarmotPairingStatus, MarmotPeerPqKeyAlert, MarmotPendingWelcomeInfo, MarmotPreparedGroupAvatar,
    MarmotPreparedRatchetTreeBlob, MarmotPushGossipGroupStatus, MarmotReinitReadiness,
    MarmotRejoinStatusSnapshot,
    MarmotRejoinUnwrapped, MarmotSignInAlertsSnapshot, MarmotSmallStateEvent,
    MarmotSmallStateLocalChange, MarmotWorkerRequest, MarmotWorkerResponse, StagedKeyPackageData,
    StoragePartitionOp, validate_kind_445_tags,
};
use nostrblue_protocol::messaging_types::ChatNotificationMode;

use super::marmot_engine_client::{
    call_marmot_engine, commit_partition_ops, has_local_vault_sync, is_engine_loaded_for,
    load_account_partitions_and_messages, load_older_group_messages as load_older_group_messages_page,
    persist_chat_messages_delta, purge_account_storage as purge_marmot_engine_storage,
    reset_engine_sync, snapshot_owned_kp_slots_sync,
};
use crate::platform::{os_notify, secure_storage, spawn as platform_spawn, storage, timestamp};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::{auth_store, dms, nostr_client, publish_queue, relay, signer};


mod commits;
mod maintenance;
mod media;
mod pairing;
mod sync;
mod welcomes;

pub use commits::*;
pub use maintenance::*;
pub use media::*;
pub use pairing::*;
pub use sync::*;
pub use welcomes::*;

/// Initial recent message page hydrated per group on startup; older history
/// remains durably persisted in SQLite / Web archive chunks and loads on demand.
const INITIAL_MESSAGES_PER_GROUP: usize = 500;
const HISTORY_PAGE_SIZE: usize = 200;
const LEGACY_KP_RELAY_LIST_KIND: u16 = 10051;
/// Relay replay page limit (detects 500-event relay clamping to trigger bounded backfill).
const RELAY_REPLAY_PAGE_LIMIT: usize = 500;
const MAX_SYNC_PAGES_PER_GROUP: usize = 10;
/// Overlap window subtracted from persisted per-`(group, relay)` sync cursors
/// so out-of-order clock skew never drops recent events.
const SYNC_CURSOR_OVERLAP_SECS: u64 = 300;
/// Maximum future clock skew permitted when clamping persisted sync cursors
/// and inbox watermarks (`P1-30`).
const MAX_SYNC_CURSOR_FUTURE_SKEW_SECS: u64 = 300;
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

/// Process-local wake handle for `MarmotLiveWatcher`'s maintenance loop so
/// newly queued outbound fanout tail replication, rejoin work, or KP refresh
/// runs immediately instead of waiting up to 60s.
static MAINTENANCE_WAKE_NOTIFY: OnceLock<Arc<tokio::sync::Notify>> = OnceLock::new();

pub(crate) fn maintenance_wake_notify() -> Arc<tokio::sync::Notify> {
    MAINTENANCE_WAKE_NOTIFY
        .get_or_init(|| Arc::new(tokio::sync::Notify::new()))
        .clone()
}

/// Immediately wake `MarmotLiveWatcher`'s maintenance & fanout-replication loop.
pub fn wake_marmot_maintenance() {
    if let Some(n) = MAINTENANCE_WAKE_NOTIFY.get() {
        n.notify_one();
    }
}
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

    fn remove(&mut self, value: &str)
    where
        T: std::borrow::Borrow<str>,
    {
        let _ = self.0.pop(value);
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

static LOADED_PUBKEY: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static HANDLED_WELCOMES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static IN_FLIGHT_WELCOMES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static SEEN_EVENTS: OnceLock<Mutex<BoundedSeenSet<String>>> = OnceLock::new();
static AUTHENTICATED_EVENTS: OnceLock<Mutex<BoundedSeenSet<String>>> = OnceLock::new();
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
static SIBLING_WELCOME_RETRY_ARMED: AtomicBool = AtomicBool::new(false);
static SIBLING_WELCOME_RETRY_ATTEMPTS: AtomicU32 = AtomicU32::new(0);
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

/// Clear the cached loaded pubkey when the Web Worker crashes or times out so
/// the next `ensure_initialized_async()` transparently re-hydrates MDK state.
#[cfg(target_arch = "wasm32")]
pub(crate) fn mark_engine_unloaded() {
    if let Ok(mut loaded) = loaded_pubkey_lock().lock() {
        *loaded = None;
    }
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

fn authenticated_events_lock() -> &'static Mutex<BoundedSeenSet<String>> {
    AUTHENTICATED_EVENTS.get_or_init(|| Mutex::new(BoundedSeenSet::new(SEEN_EVENTS_CAPACITY)))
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

pub(super) fn push_history_notice(notice: MarmotHistoryNotice) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = MARMOT_HISTORY_NOTICES.resolve();
    let gid = notice.mls_group_id_hex.clone();
    let mut list = store.peek_entry(&gid).unwrap_or_default();
    if !list.iter().any(|n| n.kind == notice.kind) {
        list.push(notice);
        store.insert_entry(gid, list);
    }
}

pub(super) fn clear_history_notices(mls_group_id_hex: &str) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = MARMOT_HISTORY_NOTICES.resolve();
    if store.peek_entry(mls_group_id_hex).is_some() {
        store.remove_entry(mls_group_id_hex);
    }
}

pub fn dismiss_history_notice(mls_group_id_hex: &str) {
    clear_history_notices(mls_group_id_hex);
}

pub(super) fn snapshot_to_rejoin_status(snap: &MarmotRejoinStatusSnapshot) -> MarmotGroupRejoinStatus {
    match snap.state.as_str() {
        "pending" => MarmotGroupRejoinStatus::Pending {
            attempts: snap.attempts,
        },
        "parked" => MarmotGroupRejoinStatus::Parked {
            attempts: snap.attempts,
        },
        _ => MarmotGroupRejoinStatus::Inactive,
    }
}

pub(super) fn project_rejoin_statuses(statuses: &[MarmotRejoinStatusSnapshot]) {
    if dioxus::core::Runtime::try_current().is_none() || statuses.is_empty() {
        return;
    }
    let store = MARMOT_REJOIN_STATUS.resolve();
    for snap in statuses {
        let status = snapshot_to_rejoin_status(snap);
        if status == MarmotGroupRejoinStatus::Inactive {
            store.remove_entry(&snap.mls_group_id_hex);
        } else {
            store.insert_entry(snap.mls_group_id_hex.clone(), status);
        }
    }
}

/// Explicitly trigger or renew an automatic `kind 1159` rejoin handshake for
/// an unrecoverable Marmot group copy.
pub async fn retry_group_rejoin(
    mls_group_id_hex: &str,
) -> Result<MarmotGroupRejoinStatus, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let (status_snap, partition_ops, effects) =
        match call_marmot_engine(MarmotWorkerRequest::RetryGroupRejoin {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            now_secs: timestamp::now_secs(),
        })
        .await?
        {
            MarmotWorkerResponse::RejoinStatus {
                status,
                partition_ops,
                effects,
            } => (status, partition_ops, *effects),
            _ => return Err("Unexpected response from Marmot RetryGroupRejoin".to_string()),
        };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    commit_partition_ops(&pubkey_hex, &partition_ops).await?;
    let status = snapshot_to_rejoin_status(&status_snap);
    project_rejoin_statuses(&[status_snap]);
    apply_drained_effects(&pubkey_hex, effects, false, session_gen).await;
    wake_marmot_maintenance();
    Ok(status)
}

pub(super) fn project_imported_history_batches(batches: &[MarmotHistoryImportBatch]) {
    if dioxus::core::Runtime::try_current().is_none() || batches.is_empty() {
        return;
    }
    let store = MARMOT_IMPORT_STATE.resolve();
    for batch in batches {
        let gid = batch.mls_group_id_hex.to_ascii_lowercase();
        let mut st = store.peek_entry(&gid).unwrap_or_default();
        if batch.in_progress {
            let label = match &batch.provenance {
                MarmotHistoryImportProvenance::Device { label, .. } => label
                    .clone()
                    .unwrap_or_else(|| "linked device".to_string()),
                MarmotHistoryImportProvenance::AnotherDevice => "another device".to_string(),
                MarmotHistoryImportProvenance::Backup => "backup".to_string(),
            };
            st.in_progress_label = Some(label);
        } else {
            st.in_progress_label = None;
            st.batches.push(batch.clone());
            if st.batches.len() > 32 {
                let excess = st.batches.len() - 32;
                st.batches.drain(0..excess);
            }
        }
        store.insert_entry(gid, st);
    }
}

pub(super) fn update_sign_in_alerts_store(snapshot: &MarmotSignInAlertsSnapshot) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    MARMOT_SIGN_IN_ALERTS
        .resolve()
        .set(MarmotSignInAlertsStore {
            unrecognized_sign_ins: snapshot.unrecognized_sign_ins.clone(),
            compromise_warnings: snapshot.compromise_warnings.clone(),
        });
}

pub(super) fn project_push_gossip_statuses(statuses: &[MarmotPushGossipGroupStatus]) {
    if dioxus::core::Runtime::try_current().is_none() || statuses.is_empty() {
        return;
    }
    let store = MARMOT_PUSH_GOSSIP_STATUS.resolve();
    for status in statuses {
        store.insert_entry(status.mls_group_id_hex.clone(), status.clone());
    }
}

/// Fire-and-forget bridge from local DM prefs / read-state actions into
/// `kind 475` device-group small-state sync when a trusted device group exists.
pub fn record_small_state_local_change_bg(change: MarmotSmallStateLocalChange) {
    if !auth_store::is_authenticated() || !dms::is_feed_enabled_peek(nostrblue_protocol::messaging_types::ChatFeedType::Marmot) {
        return;
    }
    let has_dg = MARMOT_GROUPS.peek().iter().any(|g| g.is_device_group);
    if !has_dg {
        return;
    }
    let session_gen = auth_store::session_generation();
    platform_spawn::spawn_forever_catch_unwind("marmot_small_state_local_change", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let Ok(pubkey_hex) = active_pubkey_hex() else {
            return;
        };
        if let Ok(MarmotWorkerResponse::Mutation(m)) =
            call_marmot_engine(MarmotWorkerRequest::RecordSmallStateChange {
                change,
                now_secs: timestamp::now_secs(),
            })
            .await
            && auth_store::session_current(session_gen)
        {
            let _ = commit_partition_ops(&pubkey_hex, &m.partition_ops).await;
            Box::pin(apply_drained_effects(&pubkey_hex, m.effects, false, session_gen)).await;
        }
    });
}

/// Apply winning sibling `kind 475` small-state updates into `DM_LAST_READ`,
/// `DM_PREFS` (pins/mutes/archives), and pending Marmot invitations.
pub(super) async fn apply_small_state_updates_to_host(
    updates: Vec<MarmotSmallStateEvent>,
    session_gen: u64,
) {
    if updates.is_empty() || !auth_store::session_current(session_gen) {
        return;
    }
    for ev in updates {
        match ev {
            MarmotSmallStateEvent::Read {
                mls_group_id_hex,
                read_at,
                ..
            } => {
                dms::apply_mls_read_from_small_state(&mls_group_id_hex, read_at);
            }
            MarmotSmallStateEvent::Pin {
                mls_group_id_hex,
                pinned,
                ..
            } => {
                let room_key = dms::mls_read_key(&mls_group_id_hex);
                dms::set_room_pinned_from_small_state(&room_key, pinned);
            }
            MarmotSmallStateEvent::Archive {
                mls_group_id_hex,
                archived,
                ..
            } => {
                let room_key = dms::mls_read_key(&mls_group_id_hex);
                dms::set_room_archived_from_small_state(&room_key, archived);
            }
            MarmotSmallStateEvent::Mute {
                mls_group_id_hex,
                muted,
                ..
            } => {
                let room_key = dms::mls_read_key(&mls_group_id_hex);
                let mode = if muted {
                    ChatNotificationMode::Muted
                } else {
                    ChatNotificationMode::All
                };
                dms::set_room_notification_mode_from_small_state(&room_key, mode);
            }
            MarmotSmallStateEvent::InviteDecision {
                mls_group_id_hex,
                accepted,
                ..
            } => {
                let is_pending = MARMOT_GROUPS.peek().iter().any(|g| {
                    g.mls_group_id_hex.eq_ignore_ascii_case(&mls_group_id_hex)
                        && g.pending_confirmation
                });
                if is_pending {
                    if accepted {
                        let _ = accept_pending_group_invitation(&mls_group_id_hex).await;
                    } else {
                        let _ = decline_pending_group_invitation_local(&mls_group_id_hex).await;
                    }
                }
            }
        }
    }
}

/// Complete two-phase `kind 478` account PQ seed adoption on the main thread:
/// sign the returned `kind 490` events via `BlueSigner`, invoke
/// `ApplyPqSeedProofs`, and trigger KeyPackage + leaf rotation.
pub(super) async fn sign_and_apply_pq_seed_proofs(
    pubkey_hex: String,
    unsigned_proofs: Vec<UnsignedEvent>,
    proof_created_at: u64,
    session_gen: u64,
) {
    if unsigned_proofs.is_empty() || !auth_store::session_current(session_gen) {
        return;
    }
    let Some(active_signer) = signer::get_signer() else {
        log::warn!("Deferring kind-478 PQ seed proof signing: no active signer");
        return;
    };
    let nostr_signer = active_signer.as_nostr_signer();
    let mut signed = Vec::with_capacity(unsigned_proofs.len());
    for unsigned in unsigned_proofs {
        match nostr_signer.sign_event(unsigned).await {
            Ok(ev) => signed.push(ev),
            Err(e) => {
                log::warn!("Failed signing kind-490 proof for adopted PQ seed: {e}");
                return;
            }
        }
    }
    if !auth_store::session_current(session_gen) {
        return;
    }
    match call_marmot_engine(MarmotWorkerRequest::ApplyPqSeedProofs {
        signed_events: signed,
        proof_created_at,
    })
    .await
    {
        Ok(MarmotWorkerResponse::Mutation(m)) => {
            if !auth_store::session_current(session_gen) {
                return;
            }
            if let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await {
                log::error!("Failed persisting ApplyPqSeedProofs: {e}");
                return;
            }
            if let Some(groups) = m.groups {
                refresh_group_signal(groups);
            }
            Box::pin(apply_drained_effects(&pubkey_hex, m.effects, false, session_gen)).await;
            // Refresh KeyPackages & trigger maintenance leaf rotation so every
            // group leaf adopts our new account-wide `0x8011` PQ key promptly.
            let _ = ensure_key_package_published().await;
            wake_marmot_maintenance();
        }
        Ok(_) => log::warn!("Unexpected response from ApplyPqSeedProofs"),
        Err(e) => log::warn!("ApplyPqSeedProofs failed: {e}"),
    }
}

/// Fetch our own `kind 30443` slots from relays and inspect them against our
/// trusted `0x800e` Device Roster to detect unrecognized sign-ins and foreign
/// own-slot KeyPackages.
pub async fn check_sign_in_alerts() -> Result<MarmotSignInAlertsSnapshot, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let our_pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let (observed_events, _, complete) = fetch_peer_key_packages_raw(&client, our_pk).await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let (snapshot, partition_ops, effects) =
        match call_marmot_engine(MarmotWorkerRequest::InspectOwnKeyPackageSlots {
            observed_events,
            complete,
            now_secs: timestamp::now_secs(),
        })
        .await?
        {
            MarmotWorkerResponse::SignInAlerts {
                snapshot,
                partition_ops,
                effects,
            } => (snapshot, partition_ops, *effects),
            _ => return Err("Unexpected response from InspectOwnKeyPackageSlots".to_string()),
        };
    commit_partition_ops(&pubkey_hex, &partition_ops).await?;
    update_sign_in_alerts_store(&snapshot);
    Box::pin(apply_drained_effects(&pubkey_hex, effects, false, session_gen)).await;
    Ok(snapshot)
}

pub(super) async fn refresh_sign_in_alerts_store(session_gen: u64) {
    if !auth_store::session_current(session_gen) {
        return;
    }
    if let Ok(MarmotWorkerResponse::SignInAlerts { snapshot, .. }) =
        call_marmot_engine(MarmotWorkerRequest::GetSignInAlerts {
            now_secs: timestamp::now_secs(),
        })
        .await
        && auth_store::session_current(session_gen)
    {
        update_sign_in_alerts_store(&snapshot);
    }
}

/// Answer an unrecognized sign-in prompt (`"not_now"`, `"reject"`, `"dismiss"`).
pub async fn respond_to_unrecognized_sign_in(
    slot_id_hex: &str,
    action: &str,
) -> Result<MarmotSignInAlertsSnapshot, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let (snapshot, staged_commit, partition_ops, effects) =
        match call_marmot_engine(MarmotWorkerRequest::RespondToUnrecognizedSignIn {
            slot_id_hex: slot_id_hex.to_string(),
            action: action.to_string(),
            now_secs: timestamp::now_secs(),
        })
        .await?
        {
            MarmotWorkerResponse::SignInActionResult {
                snapshot,
                staged_commit,
                partition_ops,
                effects,
            } => (snapshot, staged_commit, partition_ops, *effects),
            _ => return Err("Unexpected response from RespondToUnrecognizedSignIn".to_string()),
        };
    commit_partition_ops(&pubkey_hex, &partition_ops).await?;
    update_sign_in_alerts_store(&snapshot);
    Box::pin(apply_drained_effects(&pubkey_hex, effects, false, session_gen)).await;
    let device_group_id = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.is_device_group)
        .map(|g| g.mls_group_id_hex.clone());
    if let (Some(staged), Some(dg_id)) = (staged_commit, device_group_id) {
        let _ = finish_staged_commit_flow(&pubkey_hex, &dg_id, *staged, session_gen).await;
    }
    Ok(snapshot)
}

/// Dismiss the current compromise warning on this device only.
pub async fn dismiss_compromise_warning() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let m = match call_marmot_engine(MarmotWorkerRequest::DismissCompromiseWarning {
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => return Err("Unexpected response from DismissCompromiseWarning".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &m.partition_ops).await?;
    refresh_sign_in_alerts_store(session_gen).await;
    Box::pin(apply_drained_effects(&pubkey_hex, m.effects, false, session_gen)).await;
    Ok(())
}

/// Read the read-only device-group security & `0x8011` PQ key convergence snapshot.
pub async fn get_device_security_summary() -> Result<MarmotDeviceSecuritySummary, String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::GetDeviceSecuritySummary {
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::DeviceSecuritySummary(s) => Ok(*s),
        _ => Err("Unexpected response from GetDeviceSecuritySummary".to_string()),
    }
}

/// Locally untrust and forget a broken/unrecoverable `0x800e` Device Group so
/// the user can cleanly re-link or found a fresh device group.
pub async fn reset_device_group_for_repair() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let m = match call_marmot_engine(MarmotWorkerRequest::ResetDeviceGroupForRepair {
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => return Err("Unexpected response from ResetDeviceGroupForRepair".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &m.partition_ops).await?;
    if let Some(groups) = m.groups {
        refresh_group_signal(groups);
    }
    Box::pin(apply_drained_effects(&pubkey_hex, m.effects, false, session_gen)).await;
    Ok(())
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
    bump_marmot_messages_revision();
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
            bump_marmot_messages_revision();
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
            bump_marmot_messages_revision();
        }
    }
}

/// Callback invoked by `publish_queue::processor` when a queued Marmot group
/// application event (`kind 445`) settles (`Success`/`Duplicate`) or fails
/// terminally (`Failed`/`MaxRetriesExceeded`).
pub fn handle_group_send_outcome(
    group_id: String,
    send_id: String,
    succeeded: bool,
    error: Option<String>,
    session_gen: u64,
) {
    if !auth_store::session_current(session_gen) {
        return;
    }
    if succeeded {
        remove_pending_send_by_intent(&group_id, &send_id);
    } else {
        mark_pending_send_state_by_intent(
            &group_id,
            &send_id,
            MarmotPendingSendState::Failed,
            error.or_else(|| Some("Relay rejected or timed out delivering group message".to_string())),
        );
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

/// Resolve `reinit_successor_group_id_hex` chain with cycle protection to check
/// whether `mls_group_id_hex` or its `ReInit` lineage head is still awaiting
/// explicit user invitation confirmation (`P0-27`).
pub(super) fn is_group_pending_in_slice(
    groups: &[MarmotGroupSummary],
    mls_group_id_hex: &str,
) -> bool {
    let mut cur = mls_group_id_hex.trim().to_ascii_lowercase();
    let mut visited = HashSet::new();
    let mut any_pending = false;
    while visited.insert(cur.clone()) {
        let Some(g) = groups
            .iter()
            .find(|g| g.mls_group_id_hex.eq_ignore_ascii_case(&cur))
        else {
            break;
        };
        if g.pending_confirmation {
            any_pending = true;
        }
        match g
            .reinit_successor_group_id_hex
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            Some(next) => cur = next.to_ascii_lowercase(),
            None => break,
        }
    }
    any_pending
}

/// Store-level helper checking whether `mls_group_id_hex` (resolved through any
/// `ReInit` successor lineage) is still `pending_confirmation` (`P0-27`).
pub fn is_group_pending_confirmation_resolved(mls_group_id_hex: &str) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    let groups = MARMOT_GROUPS.peek();
    is_group_pending_in_slice(&groups, mls_group_id_hex)
}

pub(super) async fn refresh_pending_welcomes_signal(welcomes: Vec<MarmotPendingWelcomeInfo>) {
    let mut mapped: Vec<PendingMarmotWelcome> = Vec::with_capacity(welcomes.len());
    for info in welcomes {
        let mut pw: PendingMarmotWelcome = info.into();
        if pw.requires_ratchet_tree_fetch
            && let Ok(MarmotWorkerResponse::WelcomeTrustedBlossomEndpoints { endpoints }) =
                call_marmot_engine(MarmotWorkerRequest::GetWelcomeTrustedBlossomEndpoints {
                    welcome_id_hex: pw.wrap_event_id.clone(),
                })
                .await
        {
            pw.reinit_predecessor_blossom_endpoints = endpoints;
        }
        mapped.push(pw);
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *MARMOT_PENDING_WELCOMES.write() = mapped;
    }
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
        // Keep removed (non-disbanded) groups subscribed so fork restoration
        // (`LocalGroupCopyRestored`) can receive winning canonical commits,
        // but NEVER dial or subscribe to untrusted relays of groups still
        // awaiting explicit user invitation confirmation (`P2-40`).
        if g.lifecycle == GroupLifecycle::Disbanded
            || g.pending_confirmation
            || is_group_pending_in_slice(&groups, &g.mls_group_id_hex)
            || g.quarantined_reason.is_some()
        {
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
    if let Ok(mut authed) = authenticated_events_lock().lock() {
        authed.clear();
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
        MARMOT_GROUP_HAS_OLDER.resolve().clear_entries();
        MARMOT_GROUP_ALERTS.resolve().clear_entries();
        MARMOT_HISTORY_NOTICES.resolve().clear_entries();
        MARMOT_IMPORT_STATE.resolve().clear_entries();
        MARMOT_REJOIN_STATUS.resolve().clear_entries();
        MARMOT_PUSH_GOSSIP_STATUS.resolve().clear_entries();
        MARMOT_SIGN_IN_ALERTS.resolve().set(Default::default());
        MARMOT_DEVICE_SYNC_PROGRESS.resolve().set(Default::default());
        MARMOT_PENDING_SENDS.resolve().clear_entries();
        *MARMOT_MESSAGES_REVISION.write() = 0;
        *MARMOT_OPTED_IN.write() = false;
        MARMOT_READINESS_STATE.resolve().set(Default::default());
    }
    *MARMOT_PENDING_WELCOMES.write() = Vec::new();
    *MARMOT_KEY_PACKAGE_REF.write() = None;
    *ACTIVE_MLS_GROUP.write() = None;
    *MARMOT_PAIRING_STATUS.write() = None;
    *MARMOT_PEER_PQ_ALERTS.write() = Vec::new();
    SIBLING_WELCOME_RETRY_ARMED.store(false, Ordering::Relaxed);
    SIBLING_WELCOME_RETRY_ATTEMPTS.store(0, Ordering::Relaxed);
}

static PENDING_PURGE_KP_SLOTS: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();

fn pending_purge_kp_slots_lock() -> &'static Mutex<HashMap<String, Vec<String>>> {
    PENDING_PURGE_KP_SLOTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn kp_slots_storage_key(pubkey_hex: &str) -> String {
    format!("marmot_kp_slots_{}", pubkey_hex.to_ascii_lowercase())
}

fn record_owned_kp_slots_cache(pubkey_hex: &str, new_slots: &[String]) {
    let key = kp_slots_storage_key(pubkey_hex);
    let mut existing: Vec<String> = storage::get(&key).unwrap_or_default();
    let mut changed = false;
    for slot in new_slots {
        let trimmed = slot.trim();
        if !trimmed.is_empty() && !existing.iter().any(|s| s == trimmed) {
            existing.push(trimmed.to_string());
            changed = true;
        }
    }
    if changed {
        let _ = storage::set(&key, &existing);
    }
}

/// Reset in-memory Marmot signals synchronously if `pubkey_hex` matches the
/// currently loaded account (safe to invoke from `account_purge_sync`).
/// Captures owned KeyPackage `d`-slot IDs *before* tearing down the engine so
/// the follow-up async `purge_account_marmot_storage` pass can publish NIP-09
/// `kind 5` withdrawals cleanly.
pub fn reset_if_active(pubkey_hex: &str) {
    let pk_lower = pubkey_hex.trim().to_ascii_lowercase();
    let mut captured_slots = snapshot_owned_kp_slots_sync(&pk_lower);
    if let Ok(cached) = storage::get::<Vec<String>>(&kp_slots_storage_key(&pk_lower)) {
        for slot in cached {
            if !slot.is_empty() && !captured_slots.contains(&slot) {
                captured_slots.push(slot);
            }
        }
    }
    if !captured_slots.is_empty()
        && let Ok(mut map) = pending_purge_kp_slots_lock().lock()
    {
        map.insert(pk_lower.clone(), captured_slots);
    }

    let matches_loaded = loaded_pubkey_lock()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|p| p.eq_ignore_ascii_case(&pk_lower)))
        .unwrap_or(false);
    if matches_loaded || is_engine_loaded_for(&pk_lower) {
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
    // Collect owned KeyPackage slots captured before engine teardown (plus live
    // engine or cached storage fallback if purge was invoked directly).
    let mut slot_ids: Vec<String> = pending_purge_kp_slots_lock()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(&pk_lower))
        .unwrap_or_default();
    if let Ok(cached) = storage::get::<Vec<String>>(&kp_slots_storage_key(&pk_lower)) {
        for slot in cached {
            if !slot.is_empty() && !slot_ids.contains(&slot) {
                slot_ids.push(slot);
            }
        }
    }
    if is_engine_loaded_for(&pk_lower)
        && let Ok(MarmotWorkerResponse::OwnedKeyPackageSlots {
            slot_ids: live_slots,
        }) = call_marmot_engine(MarmotWorkerRequest::ListOwnedKeyPackageSlots).await
    {
        for slot in live_slots {
            if !slot.is_empty() && !slot_ids.contains(&slot) {
                slot_ids.push(slot);
            }
        }
    }

    // Best-effort NIP-09 kind-5 slot deletion when the wiped account matches
    // the currently active signed-in signer.
    let active_matches = auth_store::get_pubkey()
        .is_some_and(|active| active.eq_ignore_ascii_case(&pk_lower));
    if active_matches
        && !slot_ids.is_empty()
        && let Ok(our_pk) = PublicKey::parse(&pk_lower)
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
                Duration::from_secs(3),
            )
            .await;
        }
    }

    let _ = storage::delete(&kp_slots_storage_key(&pk_lower));
    let _ = secure_storage::delete_secret_async(&format!("marmot_inbox_watermark_{pk_lower}")).await;
    if let Err(e) = purge_marmot_engine_storage(&pk_lower).await {
        log::warn!("Failed purging Marmot storage for {pk_lower}: {e}");
    }
}

// ---------------------------------------------------------------------------
// Message persistence (native SQLite delta + lossless chunked Web IndexedDB)
// ---------------------------------------------------------------------------

async fn persist_messages_change(
    pubkey_hex: &str,
    upserts: Vec<DecryptedMarmotMessage>,
    delete_message: Option<(String, String)>,
    delete_group: Option<String>,
    prune_before_secs: Option<u64>,
) -> Result<(), String> {
    persist_chat_messages_delta(
        pubkey_hex,
        upserts,
        delete_message,
        delete_group,
        prune_before_secs,
    )
    .await?;
    let _ = (
        &messages_write_mutex,
        &MESSAGES_SAVE_GEN,
        &LAST_WRITTEN_MESSAGES_GEN,
        &messages_storage_key,
    );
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

/// Evict cached decrypted media bytes for all `imeta` attachments carried by
/// `msgs` in `gid` (`W2-P1-14`).
pub(super) fn evict_decrypted_media_for_messages(gid: &str, msgs: &[DecryptedMarmotMessage]) {
    let mut hashes: Vec<String> = Vec::new();
    for msg in msgs {
        for tag in &msg.tags {
            if tag.first().map(String::as_str) != Some("imeta") {
                continue;
            }
            for field in tag.iter().skip(1) {
                if let Some((k, v)) = field.split_once(' ')
                    && matches!(k, "ciphertext_sha256" | "plaintext_sha256" | "x" | "ox")
                {
                    let h = v.trim().to_ascii_lowercase();
                    if !h.is_empty() && !hashes.contains(&h) {
                        hashes.push(h);
                    }
                }
            }
        }
    }
    if hashes.is_empty() {
        return;
    }
    if let Ok(mut cache) = decrypted_media_cache_lock().lock() {
        for h in hashes {
            let _ = cache.pop(&(gid.to_string(), h.clone()));
            let gid_lower = gid.to_ascii_lowercase();
            if gid_lower != gid {
                let _ = cache.pop(&(gid_lower, h));
            }
        }
    }
}

fn append_decrypted_message(mut msg: DecryptedMarmotMessage) -> bool {
    let now = timestamp::now_secs();
    let incoming_expired = msg.expires_at.is_some_and(|exp| exp <= now);
    if incoming_expired {
        evict_decrypted_media_for_messages(&msg.mls_group_id_hex, std::slice::from_ref(&msg));
        msg.scrub_expired_in_place();
    }
    let store = MARMOT_MESSAGES.resolve();
    let gid = msg.mls_group_id_hex.clone();
    let mut entry = store.peek_entry(&gid).unwrap_or_default();
    if let Some(existing) = entry.iter_mut().find(|m| m.event_id == msg.event_id) {
        // W2-P1-14: Never allow relay backfill to resurrect an already-scrubbed
        // disappearing-message tombstone.
        if existing.is_content_scrubbed() {
            return false;
        }
        if incoming_expired {
            evict_decrypted_media_for_messages(&gid, std::slice::from_ref(existing));
            existing.scrub_expired_in_place();
            store.insert_entry(gid, entry);
            bump_marmot_messages_revision();
            return true;
        }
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
    store.insert_entry(gid, entry);
    bump_marmot_messages_revision();
    true
}

/// Paginate older persisted history for `mls_group_id_hex` from encrypted local
/// storage (Native SQLite or Web IndexedDB archive chunks) into `MARMOT_MESSAGES`.
/// Returns how many older messages were prepended.
pub async fn load_older_group_messages(mls_group_id_hex: &str) -> Result<usize, String> {
    let pubkey_hex = active_pubkey_hex()?;
    let session_gen = auth_store::session_generation();
    let gid = mls_group_id_hex.to_string();
    let (before_created_at, before_event_id) = {
        let existing = MARMOT_MESSAGES.resolve().peek_entry(&gid).unwrap_or_default();
        match existing.first() {
            Some(oldest) => (oldest.created_at, oldest.event_id.clone()),
            None => (u64::MAX, String::new()),
        }
    };
    let (older_msgs, has_more) = load_older_group_messages_page(
        &pubkey_hex,
        &gid,
        before_created_at,
        &before_event_id,
        HISTORY_PAGE_SIZE,
    )
    .await?;
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }
    let now = timestamp::now_secs();
    let store = MARMOT_MESSAGES.resolve();
    let mut entry = store.peek_entry(&gid).unwrap_or_default();
    let mut added = 0usize;
    for msg in older_msgs {
        if msg.is_content_scrubbed() || msg.expires_at.is_some_and(|exp| exp <= now) {
            continue;
        }
        if !entry.iter().any(|existing| existing.event_id == msg.event_id) {
            entry.push(msg);
            added += 1;
        }
    }
    if added > 0 {
        entry.sort_compact_by_key(|m| (m.created_at, m.event_id.clone()));
        store.insert_entry(gid.clone(), entry);
        bump_marmot_messages_revision();
    }
    MARMOT_GROUP_HAS_OLDER
        .resolve()
        .insert_entry(gid, has_more);
    Ok(added)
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
        let removed_msgs: Vec<DecryptedMarmotMessage> = msgs
            .iter()
            .filter(|m| m.event_id == target_event_id)
            .cloned()
            .collect();
        if !removed_msgs.is_empty() {
            evict_decrypted_media_for_messages(mls_group_id_hex, &removed_msgs);
        }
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

/// Scrub expired disappearing messages (`0x8005` `expires_at`) in-place into
/// durable `content_scrubbed` tombstones, cascade-clean edit (`1009`) and
/// reaction (`7`) modifiers targeting expired IDs, evict their cached decrypted
/// media bytes from `DECRYPTED_MEDIA_CACHE`, and scrub cold persisted storage
/// whenever any hot message expired OR `force_cold_prune` is true (`W2-P1-14`).
pub async fn sweep_expired_messages_with_cold_prune(force_cold_prune: bool) -> usize {
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return 0;
    };
    let now = timestamp::now_secs();
    let store = MARMOT_MESSAGES.resolve();
    let snapshot = store.snapshot_entries();
    let mut scrubbed_count = 0usize;
    for (gid, mut msgs) in snapshot {
        let mut expired_ids: HashSet<String> = HashSet::new();
        let mut evicted_msgs: Vec<DecryptedMarmotMessage> = Vec::new();
        let mut group_changed = false;
        for m in &mut msgs {
            if !m.is_content_scrubbed() && m.expires_at.is_some_and(|exp| exp <= now) {
                expired_ids.insert(m.event_id.clone());
                evicted_msgs.push(m.clone());
                m.scrub_expired_in_place();
                scrubbed_count += 1;
                group_changed = true;
            } else if m.is_content_scrubbed() {
                expired_ids.insert(m.event_id.clone());
            }
        }
        // Cascade-scrub edit (`1009`) and reaction (`7`) modifiers targeting expired IDs.
        if !expired_ids.is_empty() {
            for m in &mut msgs {
                if m.is_content_scrubbed()
                    || !matches!(m.kind, KIND_INNER_EDIT | KIND_INNER_REACTION)
                {
                    continue;
                }
                let targets_expired = m.tags.iter().any(|t| {
                    t.first().map(String::as_str) == Some("e")
                        && t.get(1).is_some_and(|id| expired_ids.contains(id))
                });
                if targets_expired {
                    evicted_msgs.push(m.clone());
                    m.scrub_expired_in_place();
                    scrubbed_count += 1;
                    group_changed = true;
                }
            }
        }
        if !evicted_msgs.is_empty() {
            evict_decrypted_media_for_messages(&gid, &evicted_msgs);
        }
        if group_changed {
            store.insert_entry(gid, msgs);
        }
    }
    if scrubbed_count > 0 {
        bump_marmot_messages_revision();
    }
    if (scrubbed_count > 0 || force_cold_prune)
        && let Err(e) =
            persist_messages_change(&pubkey_hex, Vec::new(), None, None, Some(now)).await
    {
        log::error!("Failed persisting expired Marmot message sweep: {e}");
    }
    scrubbed_count
}

/// Scrub expired disappearing messages (`0x8005` `expires_at`) in-place from
/// reactive UI state, `DECRYPTED_MEDIA_CACHE`, and persisted encrypted storage.
pub async fn sweep_expired_messages() -> usize {
    sweep_expired_messages_with_cold_prune(false).await
}


// ---------------------------------------------------------------------------
// Two-phase initialization + legacy v2 archival
// ---------------------------------------------------------------------------

/// Synchronous, zero-signer check for whether this device already holds a local
/// Marmot vault for `pubkey_hex`.
pub fn has_local_marmot_vault_sync(pubkey_hex: &str) -> bool {
    has_local_vault_sync(pubkey_hex)
}

/// Update `MARMOT_READINESS_STATE` cleanly on the Dioxus runtime.
pub fn set_marmot_readiness_state(next: MarmotReadinessState) {
    if dioxus::core::Runtime::try_current().is_some() {
        MARMOT_READINESS_STATE.resolve().set(next);
    }
}

/// Initial login & startup prerequisite check for Marmot (`P0-9`):
/// verifies `HAS_SIGNER`, NIP-65 relays (`kind 10002`), Welcome/DM inbox relays
/// (`kind 10050`), Blossom media servers (`kind 10063`), and local vault /
/// `kind 30443` KeyPackage readiness.
///
/// Anti-spam signer discipline:
/// - When `ChatFeedType::Marmot` is opted out, returns immediately with zero
///   engine initialization, zero worker spawn, and zero signing prompts.
/// - When opted in and this device ALREADY holds an initialized local vault
///   (proofs persisted), initializes silently with zero signer prompts.
/// - When opted in on a brand-new device with an external interactive signer
///   (NIP-07 / NIP-46 / NIP-55) OR when `10050`/`10063` prerequisites are
///   missing, sets `needs_setup_action = true` instead of ambushing the user
///   with background signing popups.
pub async fn check_marmot_startup_readiness(
    auto_setup_if_local_signer: bool,
) -> MarmotReadinessState {
    use nostrblue_protocol::messaging_types::ChatFeedType;

    let enabled = dms::is_feed_enabled_peek(ChatFeedType::Marmot);
    if !enabled {
        let state = MarmotReadinessState {
            checked: true,
            enabled: false,
            ..Default::default()
        };
        set_marmot_readiness_state(state.clone());
        return state;
    }

    let session_gen = auth_store::session_generation();
    let has_signer = *nostr_client::HAS_SIGNER.peek() && auth_store::is_authenticated();
    let has_nip65_relays = relay::nip65::USER_RELAY_METADATA
        .peek()
        .as_ref()
        .is_some_and(|m| !m.relays.is_empty());
    let has_dm_inbox_relays = !relay::nip65::get_dm_relays_10050_only().is_empty();
    let has_blossom_servers = !crate::stores::blossom_store::get_servers().is_empty();
    let pk_opt = auth_store::get_pubkey().map(|p| p.trim().to_ascii_lowercase());
    let has_local_vault = pk_opt
        .as_deref()
        .is_some_and(has_local_marmot_vault_sync);
    let local_signer = signer::is_active_signer_local();

    let mut vault_initialized = pk_opt
        .as_deref()
        .is_some_and(is_engine_loaded_for);
    let mut key_packages_ready = MARMOT_KEY_PACKAGE_REF.peek().is_some();
    let mut last_error: Option<String> = None;

    // Only auto-initialize in the background when zero surprise external-signer
    // popups can occur: either this device already has a local vault, OR the
    // caller allowed auto-setup on a local-key signer.
    let can_silent_init = has_signer && (has_local_vault || (auto_setup_if_local_signer && local_signer));
    if can_silent_init {
        match ensure_initialized_async().await {
            Ok(()) => {
                if !auth_store::session_current(session_gen) {
                    return MarmotReadinessState::default();
                }
                vault_initialized = true;
                if let Ok(health) = check_own_key_package_health().await {
                    if !auth_store::session_current(session_gen) {
                        return MarmotReadinessState::default();
                    }
                    let healthy = !health.needs_rotation
                        && !health.owned_packages.is_empty()
                        && health.last_published_at.is_some();
                    if healthy {
                        key_packages_ready = true;
                    } else if local_signer && has_nip65_relays {
                        match ensure_key_package_published().await {
                            Ok(_) => key_packages_ready = true,
                            Err(e) => last_error = Some(e),
                        }
                    }
                }
            }
            Err(e) => {
                last_error = Some(e);
            }
        }
    }

    let mut missing_items = Vec::new();
    if !has_signer {
        missing_items.push("Signing capability (not read-only)".to_string());
    }
    if !has_nip65_relays {
        missing_items.push("NIP-65 relay list (kind 10002)".to_string());
    }
    if !has_dm_inbox_relays {
        missing_items.push("DM / Welcome inbox relays (kind 10050)".to_string());
    }
    if !has_blossom_servers {
        missing_items.push("Blossom media servers (kind 10063)".to_string());
    }
    if !vault_initialized {
        missing_items.push("Device MLS identity authorization (kind 450/490)".to_string());
    }
    if !key_packages_ready {
        missing_items.push("Published KeyPackages (kind 30443)".to_string());
    }

    let needs_setup_action = !missing_items.is_empty();
    let state = MarmotReadinessState {
        checked: true,
        enabled: true,
        has_signer,
        has_nip65_relays,
        has_dm_inbox_relays,
        has_blossom_servers,
        vault_initialized,
        key_packages_ready,
        needs_setup_action,
        missing_items,
        last_error,
    };
    set_marmot_readiness_state(state.clone());
    state
}

/// User-initiated setup completion for an opted-in Marmot account: publishes
/// missing required defaults (`kind 10002`, `kind 10050`, `kind 10063`) when
/// absent, initializes the local MDK vault (signing `kind 450`/`490` if needed),
/// publishes valid PQ+classical `kind 30443` KeyPackages, and refreshes
/// `MARMOT_READINESS_STATE`.
pub async fn finish_marmot_setup() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    if !auth_store::is_authenticated() || !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with a signing key or signer before enabling Marmot".to_string());
    }
    if let Some(client) = nostr_client::get_client() {
        let has_nip65 = relay::nip65::USER_RELAY_METADATA
            .peek()
            .as_ref()
            .is_some_and(|m| !m.relays.is_empty());
        if !has_nip65 {
            let _ = relay::publish_relay_list(relay::default_relays(), client.clone()).await;
        }
        if relay::nip65::get_dm_relays_10050_only().is_empty() {
            let _ = relay::publish_dm_relay_list(relay::default_dm_relays(), client).await;
        }
    }
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if crate::stores::blossom_store::get_servers().is_empty()
        || !*crate::stores::blossom_store::BLOSSOM_SERVERS_REMOTE_FOUND.peek()
    {
        if crate::stores::blossom_store::get_servers().is_empty() {
            crate::stores::blossom_store::set_servers(
                crate::stores::blossom_store::RECOMMENDED_DEFAULT_SERVERS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
            );
        }
        let _ = crate::stores::blossom_store::publish_user_servers().await;
    }
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    ensure_initialized_async().await?;
    ensure_key_package_published().await?;
    let _ = check_marmot_startup_readiness(true).await;
    let _ = sync_welcomes_and_messages().await;
    Ok(())
}

/// Explicitly opt the active account into Marmot encrypted chats, persist the
/// preference, and run full prerequisite + KeyPackage initialization.
pub async fn enable_marmot_and_setup() -> Result<(), String> {
    dms::set_feed_enabled(nostrblue_protocol::messaging_types::ChatFeedType::Marmot, true);
    finish_marmot_setup().await
}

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
    let (loaded, restored_messages, has_older_map) =
        load_account_partitions_and_messages(&pubkey_hex, INITIAL_MESSAGES_PER_GROUP).await?;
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
    refresh_pending_welcomes_signal(init_res.pending_welcomes).await;
    if let Ok(mut handled) = handled_welcomes_lock().lock() {
        handled.clear();
        for id in init_res.handled_welcome_ids {
            handled.insert(id);
        }
    }
    if !init_res.owned_key_packages.is_empty() {
        let slots: Vec<String> = init_res
            .owned_key_packages
            .iter()
            .map(|p| p.slot_id.clone())
            .collect();
        record_owned_kp_slots_cache(&pubkey_hex, &slots);
    }
    *MARMOT_KEY_PACKAGE_REF.write() = init_res
        .active_kp_ref_hex
        .or_else(|| secure_storage::get_secret(&kp_ref_storage_key(&pubkey_hex)));
    if let Ok(mut loaded_pk) = loaded_pubkey_lock().lock() {
        *loaded_pk = Some(pubkey_hex.clone());
    }

    // Hydrate non-expired restored recent history window into MARMOT_MESSAGES
    // and track whether each group has older pages in encrypted local storage.
    let has_older_store = MARMOT_GROUP_HAS_OLDER.resolve();
    for (gid, has_older) in has_older_map {
        has_older_store.insert_entry(gid, has_older);
    }
    if !restored_messages.is_empty() {
        let store = MARMOT_MESSAGES.resolve();
        let mut seen_guard = seen_events_lock().lock().ok();
        for (gid, msgs) in restored_messages {
            let mut entry = store.peek_entry(&gid).unwrap_or_default();
            for mut msg in msgs {
                if let Some(ref mut seen) = seen_guard {
                    seen.insert(msg.event_id.clone());
                    if !msg.outer_event_id.is_empty() {
                        seen.insert(msg.outer_event_id.clone());
                    }
                }
                if msg.expires_at.is_some_and(|exp| exp <= now) {
                    msg.scrub_expired_in_place();
                }
                if !entry.iter().any(|existing| existing.event_id == msg.event_id) {
                    entry.push(msg);
                }
            }
            entry.sort_compact_by_key(|m| (m.created_at, m.event_id.clone()));
            if entry.len() > INITIAL_MESSAGES_PER_GROUP {
                let excess = entry.len() - INITIAL_MESSAGES_PER_GROUP;
                entry.drain(0..excess);
                has_older_store.insert_entry(gid.clone(), true);
            }
            store.insert_entry(gid, entry);
        }
        bump_marmot_messages_revision();
    }
    // W2-P1-14: Always run a cold-storage expiry scrub on startup so expired
    // rows that already rolled out of the hot window into SQLite or Web
    // IndexedDB archive chunks are scrubbed promptly.
    spawn_persist_messages_change(pubkey_hex.clone(), Vec::new(), None, None, Some(now));

    drop(_init_guard);
    apply_drained_effects(&pubkey_hex, init_res.effects, false, session_gen).await;
    spawn_refresh_peer_pq_key_alerts(session_gen);
    Ok(())
}

