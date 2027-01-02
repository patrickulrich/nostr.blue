//! Nostr client module
//!
//! This module provides centralized Nostr client state management.
//! It is organized into submodules for different concerns:
//!
//! - `error` - Error types for client operations
//! - `types` - Shared types (PublishResult, tag conversion)
//! - `signals` - Reactive state signals (GlobalSignal definitions)
//! - `fetching` - Event fetching strategies
//! - `streaming` - Progressive event streaming
//! - `notes` - Text notes (kind 1)
//! - `reactions` - Reactions (kind 7)
//! - `contacts` - Follow/unfollow (kind 3)
//! - `muting` - Mute/block/report (kind 10000, 1984)
//! - `reposts` - Reposts (kind 6)
//! - `profile` - Metadata (kind 0)
//! - `articles` - Long-form (kind 30023)
//! - `media` - Picture/video/voice
//! - `polls` - Polls (kind 1068)
//! - `custom_nips` - Custom NIPs (kind 30817)
//! - `relay_publishing` - Relay-specific publishing
//!
//! # Design Principles
//!
//! **IMPORTANT**: Functions that need client access take `client: &Client` as
//! a parameter rather than calling `get_client()` internally. This avoids
//! circular dependencies and makes the code more testable.
//!
//! ```rust,ignore
//! // WRONG - creates circular dependency
//! pub async fn add_relay(url: &str) {
//!     let client = nostr_client::get_client().unwrap();  // DON'T DO THIS
//! }
//!
//! // CORRECT - parameterized, no circular dependency
//! pub async fn add_relay(client: &Client, url: &str) {
//!     // Works correctly
//! }
//! ```
use crate::services::admission_policy::NostrBlueAdmissionPolicy;
use crate::stores::relay;
use crate::stores::signer::SignerType;
use dioxus::prelude::*;
use dioxus::core::spawn_forever;
use futures::future::join_all;
use nostr::types::url::Url;
#[cfg(feature = "native")]
use nostr_ndb::NdbDatabase;
use nostr_sdk::prelude::*;
use nostr_sdk::client::Client;
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
mod articles;
mod contacts;
mod custom_nips;
pub mod compat;
pub mod edits;
mod error;
mod expiration_db;
mod throttled_gossip;
pub mod eose;
pub mod ephemeral;
pub mod facade;
pub mod fetching;
pub mod observe;
mod media;
mod muting;
mod notes;
mod polls;
mod profile;
pub mod publish_options;
mod reactions;
mod relay_publishing;
mod reposts;
mod signals;
pub mod streaming;
mod types;
mod workouts;
pub use notes::extract_quote_tags;
pub use types::detect_mime_type;
pub use crate::stores::relay::display::RelayDisplayInfo;
pub use crate::stores::relay::pool::DEFAULT_RELAYS;
pub use crate::stores::relay::{
    wait_for_user_relays, RelayInfo, RelayPoolStoreStoreExt, RELAY_CONNECTED, RELAY_POOL,
};
pub use crate::stores::relay::USER_RELAYS_APPLIED;
pub use nostr_sdk::relay::RelayStatus;
pub use articles::{
    fetch_articles, fetch_articles_by_author, fetch_event_by_coordinate_with_relays,
    publish_article_with_options_and_published_at,
};
pub use contacts::{
    fetch_contacts, fetch_followed_pubkeys, follow_user, follow_users_batch,
    follow_users_batch_with_hints, get_cached_contact_pubkeys, is_following,
    is_following_cached, unfollow_user, warm_contacts_cache,
    FollowedAuthors,
};
pub use custom_nips::{
    fetch_custom_nip_by_naddr, fetch_custom_nips, fetch_live_spec_event_by_naddr,
    generate_custom_nip_naddr, publish_custom_nip_with_event, search_custom_nips, KIND_CUSTOM_NIP,
};
pub use facade::{
    fetch, fetch_event_by_id, fetch_with_client, FetchProfile, FetchTarget,
};
pub use fetching::{
    connected_read_relay_urls, fetch_events_aggregated, fetch_events_aggregated_outbox,
    fetch_events_db_merge, fetch_events_db_merge_from_connected,
    fetch_events_from_author_coverage_relays_with_client, fetch_events_from_connected_relays,
    fetch_events_from_connected_relays_background,
    fetch_events_from_connected_relays_background_with_client, fetch_events_from_relays,
    fetch_events_per_relay_report, fetch_events_quorum, fetch_events_quorum_targeted,
    fetch_metadata_from_indexers, fetch_metadata_targeted, fetch_newest_with_quorum,
    fetch_page_per_relay, fetch_private_outbox_events_verified, fetch_profile_events_db,
    fetch_profile_events_from_relays, fetch_profile_events_targeted,
    fetch_profile_events_targeted_for, fetch_radio_events, fetch_radio_events_multi,
    fetch_radio_events_split, fetch_radio_events_targeted_only, fetch_radio_search_events,
    fetch_nest_events,
    fetch_topic_events, filter_uploadable_negentropy_items, parse_metadata_content, query_db,
    query_db_multi, query_db_with_client, send_presigned_events_to_pool_relay,
    sync_filter_with_relays_deduped, sync_filter_with_relays_provenance,
    sync_filter_with_relays_with_direction, DedupedSyncReport, RelayPageOutcome,
    RelaySyncProvenance,
};
#[cfg(feature = "nests")]
pub use fetching::query_nest_db_cache;
pub use media::{
    publish_nip22_comment_tracked, publish_picture_moment, publish_story_with_options,
    publish_video_with_d_tag, publish_video_with_options, publish_voice_message_reply,
    publish_voice_message_with_options, PicturePublishParams,
};
pub use muting::{
    block_user, get_blocked_users, get_mute_list_data, get_muted_posts, get_muted_words,
    is_post_muted, is_post_muted_cached, is_user_blocked, is_user_blocked_cached, mute_post,
    mute_word, report_post_with_extra_tags, report_user, set_blossom_servers_provider,
    unblock_user, unmute_post, unmute_word,
};
#[cfg(feature = "code_hosting")]
pub use muting::report_post;
pub use notes::publish_note_tracked;
pub use polls::{
    get_cached_pubkey, publish_poll, publish_poll_vote, publish_poll_with_options,
    publish_zap_poll, publish_zap_poll_with_options,
};
pub use publish_options::{promote_event_to_feed, PublishOptions};
pub use profile::{publish_metadata, publish_metadata_tracked, publish_metadata_with_extra_tags};
pub use reactions::{
    delete_reaction_for_event_tracked, delete_reaction_for_target_tracked, publish_reaction,
    publish_reaction_for_event_tracked, publish_reaction_tracked,
    publish_reaction_with_target_tracked,
};
pub use relay_publishing::{
    broadcast_presigned_event, publish_vanish_request_scoped, resolve_effective_relay_urls,
    send_presigned_event_confirmed, send_presigned_event_confirmed_classified,
    send_presigned_event_confirmed_with_timeout, send_presigned_event_until_acks,
    ClassifiedPublishResult, RelayDeliveryOutcome, WavePublishResult,
};
pub use reposts::{
    delete_repost, delete_repost_with_fallback_kind, publish_repost,
    publish_repost_for_event_tracked,
};
pub use signals::{
    ensure_mute_list_hydrated, get_client, get_client_with_generation, invalidate_contacts_cache,
    invalidate_mute_block_cache, CLIENT_INITIALIZED, CONTACTS_VERSION, CURRENT_SIGNER, HAS_SIGNER,
    MUTE_BLOCK_INVALIDATE, MUTE_LIST_CACHE, NOSTR_CLIENT,
};
pub(crate) use signals::mute_list_hydration_ready;
#[cfg(test)]
pub(crate) use signals::CLIENT_STATE_TEST_LOCK;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use signals::set_nostr_client;
#[cfg(any(test, feature = "test-support"))]
pub use signals::get_contacts_cache;
pub use streaming::{
    stream_events_from, stream_events_immediate, stream_events_immediate_with_origin,
    stream_profile_events_from_relays, stream_video_events_from_connected_relays_batched,
};
pub use types::PublishResult;
pub use workouts::publish_workout;
/// Cross-platform async sleep helper (Dioxus pattern: compile-time cfg)
/// Client generation: bumped inside `rebuild_client`'s client-swap critical
/// section. App-lifetime consumer loops (dispatcher, EOSE tracker, coverage
/// provenance, health) capture it when they attach to a client and compare
/// it after their stream ends, so a loop that ended because of a rebuild it
/// already observed re-attaches immediately instead of sleeping first.
pub static CLIENT_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static CLIENT_REBUILT: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);
/// Broadcast notifier waking readiness gates (`wait_for_signer`,
/// `wait_for_user_relays`, `wait_for_readiness_gate`) immediately whenever
/// `HAS_SIGNER`, `USER_RELAYS_APPLIED`, `AUTH_RESTORING`, or
/// `CLIENT_INITIALIZED` changes — replacing 50ms busy-poll loops.
static READINESS_NOTIFY: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);

/// Wake all waiters blocked on readiness gates (`HAS_SIGNER`,
/// `USER_RELAYS_APPLIED`, `AUTH_RESTORING`, `CLIENT_INITIALIZED`).
pub fn notify_readiness_gates() {
    READINESS_NOTIFY.notify_waiters();
}

/// Access the shared readiness `Notify` for custom readiness-gate loops.
pub fn readiness_notify() -> &'static tokio::sync::Notify {
    &READINESS_NOTIFY
}

/// Subscribe to the shared `nostr_sdk::monitor::Monitor` broadcast stream for
/// real-time relay status transitions (`Connected`, `Disconnected`, etc.).
pub fn subscribe_monitor() -> Option<tokio::sync::broadcast::Receiver<nostr_sdk::monitor::MonitorNotification>> {
    SHARED.get().map(|s| s.monitor.subscribe())
}
/// Re-attach watchdog: a consumer that missed its notification (it was not
/// yet waiting when the rebuild happened, and the generation check raced)
/// still re-attaches after this long instead of hanging.
const CLIENT_REBUILD_WATCHDOG_MS: u64 = 30_000;

/// Type alias for the SDK's boxed notification stream handed off from
/// `initialize_client` / `rebuild_client` to `NotificationDispatcher`.
pub type ClientNotificationStream =
    std::pin::Pin<Box<dyn futures::Stream<Item = nostr_sdk::client::ClientNotification> + Send>>;

static PENDING_NOTIFICATION_STREAM: LazyLock<
    std::sync::Mutex<Option<(u64, usize, ClientNotificationStream)>>,
> = LazyLock::new(|| std::sync::Mutex::new(None));

fn stash_initial_notification_stream(
    generation: u64,
    client: &Arc<Client>,
    stream: ClientNotificationStream,
) {
    let ptr = Arc::as_ptr(client) as usize;
    *PENDING_NOTIFICATION_STREAM
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((generation, ptr, stream));
}

/// Take the pre-connect notification stream captured for `(generation, client)`
/// before `connect().await` ran, avoiding missed early relay frames during
/// boot and login/logout client rebuilds.
pub fn take_initial_notification_stream(
    generation: u64,
    client: &Arc<Client>,
) -> Option<ClientNotificationStream> {
    let ptr = Arc::as_ptr(client) as usize;
    let mut slot = PENDING_NOTIFICATION_STREAM
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match slot.as_ref() {
        Some((g, p, _)) if *g == generation && *p == ptr => slot.take().map(|(_, _, s)| s),
        _ => None,
    }
}

/// The current client generation.
pub fn client_generation() -> u64 {
    CLIENT_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

/// Wait strictly until [`client_generation`] advances past `seen` (no watchdog
/// timeout). Safe to race inside active stream `select!` loops: quiet relay
/// periods never falsely tear down live subscriptions, and no timer is
/// allocated per select iteration.
pub async fn wait_for_client_rebuild_signal(seen: u64) {
    loop {
        let notified = CLIENT_REBUILT.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if client_generation() != seen {
            return;
        }
        notified.await;
    }
}

/// Wait until the client has been rebuilt since `seen`, or the watchdog
/// fires. Returns immediately when a rebuild already happened. Use only
/// *after* an old client's notification stream has already ended.
pub async fn wait_for_client_rebuild(seen: u64) {
    use futures::FutureExt;
    if client_generation() != seen {
        return;
    }
    let rebuild = wait_for_client_rebuild_signal(seen).fuse();
    let watchdog = crate::platform::timer::sleep_ms(CLIENT_REBUILD_WATCHDOG_MS as u32).fuse();
    futures::pin_mut!(rebuild, watchdog);
    futures::select! {
        _ = rebuild => {}
        _ = watchdog => {
            log::debug!("client rebuild wait hit the watchdog; re-attaching anyway");
        }
    }
}

/// Wait for `HAS_SIGNER` to flip true (event-driven via `READINESS_NOTIFY`).
/// Returns true if a signer attached within the timeout.
pub async fn wait_for_signer(timeout: Duration, context: &str) -> bool {
    use dioxus::signals::ReadableExt;
    wait_for_readiness_gate(|| *HAS_SIGNER.peek(), timeout, context).await
}

/// Event-driven bounded wait for a readiness-gate predicate backed by
/// [`READINESS_NOTIFY`], with a 1-second safety net for any test or direct
/// signal write that bypasses [`notify_readiness_gates`].
pub async fn wait_for_readiness_gate(
    mut gate: impl FnMut() -> bool,
    timeout: Duration,
    context: &str,
) -> bool {
    use futures::FutureExt;
    if gate() {
        return true;
    }
    log::debug!("{context}: waiting on readiness gate (bounded by {timeout:?})...");
    let start = universal_time::Instant::now();
    loop {
        let notified = READINESS_NOTIFY.notified();
        tokio::pin!(notified);
        // Arm before re-checking `gate()` to eliminate lost-wakeup races.
        notified.as_mut().enable();
        if gate() {
            log::debug!(
                "{context}: gate ready after {}ms",
                start.elapsed().as_millis()
            );
            return true;
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            log::debug!("{context}: gate not ready after {:?}", elapsed);
            return false;
        }
        let remaining = timeout.saturating_sub(elapsed);
        let step_ms = remaining
            .min(Duration::from_millis(1000))
            .as_millis()
            .max(1)
            .min(u32::MAX as u128) as u32;
        let wait_fut = notified.fuse();
        let timer_fut = crate::platform::timer::sleep_ms(step_ms).fuse();
        futures::pin_mut!(wait_fut, timer_fut);
        futures::select! {
            _ = wait_fut => {}
            _ = timer_fut => {}
        }
    }
}

/// Bounded wait for a boolean readiness gate (event-driven on `READINESS_NOTIFY`
/// with `poll_ms` fallback cadence for predicates not tied to readiness signals).
#[cfg_attr(not(any(feature = "cashu", feature = "mostro", test)), allow(dead_code))]
pub async fn wait_for_gate(
    mut gate: impl FnMut() -> bool,
    timeout: Duration,
    poll_ms: u64,
    context: &str,
) -> bool {
    use futures::FutureExt;
    if gate() {
        return true;
    }
    log::debug!("{context}: waiting (bounded by {timeout:?})...");
    let start = universal_time::Instant::now();
    let step_cap = Duration::from_millis(poll_ms.max(50));
    loop {
        let notified = READINESS_NOTIFY.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if gate() {
            log::debug!(
                "{context}: gate ready after {}ms",
                start.elapsed().as_millis()
            );
            return true;
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            log::debug!("{context}: gate not ready after {:?}", elapsed);
            return false;
        }
        let remaining = timeout.saturating_sub(elapsed);
        let step_ms = remaining
            .min(step_cap)
            .as_millis()
            .max(1)
            .min(u32::MAX as u128) as u32;
        let wait_fut = notified.fuse();
        let timer_fut = crate::platform::timer::sleep_ms(step_ms).fuse();
        futures::pin_mut!(wait_fut, timer_fut);
        futures::select! {
            _ = wait_fut => {}
            _ = timer_fut => {}
        }
    }
}


use nostr_database::NostrDatabase;
use nostr_sdk::monitor::Monitor;
use std::sync::OnceLock;

/// Shared client resources that survive login/logout client rebuilds.
struct SharedResources {
    database: Arc<dyn NostrDatabase>,
    gossip: Arc<dyn NostrGossip>,
    monitor: Monitor,
}

static SHARED: OnceLock<SharedResources> = OnceLock::new();

/// SQLite cache file names (VFS pool names, not paths). Both files live in
/// whichever VFS pool `register_sqlite_vfs` installed and are pure
/// relay-rehydratable caches — deleting them only costs a re-fetch.
#[cfg(target_arch = "wasm32")]
const EVENT_DB_FILENAME: &str = "nostr-blue-db.sqlite3";
#[cfg(target_arch = "wasm32")]
const GOSSIP_DB_FILENAME: &str = "nostr-blue-gossip.sqlite3";

#[cfg(target_arch = "wasm32")]
const SQLITE_OPFS_VFS: &str = "opfs-sahpool";
#[cfg(target_arch = "wasm32")]
const SQLITE_OPFS_DIRECTORY: &str = ".nostr-blue-opfs";
#[cfg(target_arch = "wasm32")]
const SQLITE_IDB_VFS: &str = "relaxed-idb";

/// Delete a SQLite cache file (and its WAL/SHM sidecars) from whichever VFS
/// pool holds it. The pool utils' `delete_db` requires the database to be
/// CLOSED — only call this at boot before anything opens the file, or after
/// dropping the last store handle.
///
/// Returns whether the MAIN file deletion reported success from at least
/// one pool (R4 review — the recovery circuit breaker resets its reload
/// counter only when both cache files were demonstrably removed; a
/// `false` here means the next open will see the same bytes again).
///
/// The management utils are re-acquired on demand: `install` with an
/// already-registered VFS name just returns the util (documented behavior),
/// and the util types are not `Sync`, so they cannot live in a `static`.
/// Deleting a name that a pool doesn't hold is a no-op (`Ok(false)` /
/// absent-from-map), so attempting both pools is safe.
#[cfg(target_arch = "wasm32")]
async fn vfs_delete_db(filename: &str, context: &str) -> bool {
    use sqlite_wasm_rs::WasmOsCallback;
    use sqlite_wasm_vfs::relaxed_idb::{install as install_relaxed_idb_vfs, RelaxedIdbCfgBuilder};
    use sqlite_wasm_vfs::sahpool::{install as install_opfs_sahpool_vfs, OpfsSAHPoolCfgBuilder};

    let opfs_cfg = OpfsSAHPoolCfgBuilder::new()
        .vfs_name(SQLITE_OPFS_VFS)
        .directory(SQLITE_OPFS_DIRECTORY)
        .build();
    let idb_cfg = RelaxedIdbCfgBuilder::new().vfs_name(SQLITE_IDB_VFS).build();

    let opfs_util = install_opfs_sahpool_vfs::<WasmOsCallback>(&opfs_cfg, false).await.ok();
    let idb_util = install_relaxed_idb_vfs::<WasmOsCallback>(&idb_cfg, false).await.ok();

    let mut deleted_main = false;
    if let Some(util) = opfs_util.as_ref() {
        match util.delete_db(filename) {
            Ok(true) => {
                log::warn!("[db-recovery] deleted {filename} ({context}) from OPFS SAHPool");
                deleted_main = true;
            }
            Ok(false) => {} // not in this pool
            Err(e) => log::warn!("[db-recovery] OPFS delete of {filename} failed: {e}"),
        }
    }
    if !deleted_main
        && let Some(util) = idb_util.as_ref() {
            match util.delete_db(filename) {
                Ok(wait) => match wait.await {
                    Ok(()) => {
                        log::warn!("[db-recovery] deleted {filename} ({context}) from relaxed-IDB VFS");
                        deleted_main = true;
                    }
                    Err(e) => {
                        log::warn!("[db-recovery] relaxed-IDB commit for {filename} failed: {e}")
                    }
                },
                Err(e) => log::warn!("[db-recovery] relaxed-IDB delete of {filename} failed: {e}"),
            }
        }
    // Best-effort WAL/SHM sidecar cleanup: SAHPool's `delete_file` removes
    // only the exact name, so a stale `-wal` left behind after the main
    // file is recreated could resurrect the corruption on reopen.
    for suffix in ["-wal", "-shm"] {
        let sidecar = format!("{filename}{suffix}");
        if let Some(util) = opfs_util.as_ref() {
            let _ = util.delete_db(&sidecar);
        }
        if let Some(util) = idb_util.as_ref()
            && let Ok(wait) = util.delete_db(&sidecar) {
                let _ = wait.await;
            }
    }
    deleted_main
}

/// Consume a recovery request queued by the publish queue's corruption
/// escalation: delete both SQLite cache files before anything opens them.
/// Call AFTER `register_sqlite_vfs` (the pool utils do the deleting) and
/// BEFORE the first `open_*` — deletion requires a closed database.
///
/// R4 review circuit breaker bookkeeping: the persisted reload-attempt
/// counter only resets when both cache files were demonstrably removed
/// (the next reload then boots clean); otherwise the counter keeps
/// climbing toward the degrade cap so a deletion-blocked recovery cannot
/// reload-loop forever. A boot with no pending flag clears any stale
/// counter left by an interrupted escalation.
#[cfg(target_arch = "wasm32")]
async fn consume_recovery_request() {
    use crate::utils::db_corruption::DB_RECOVERY_FLAG_KEY;
    if crate::platform::storage::get_string(DB_RECOVERY_FLAG_KEY).is_some() {
        let _ = crate::platform::storage::delete(DB_RECOVERY_FLAG_KEY);
        log::warn!("[db-recovery] recovery flag set — dropping SQLite caches before open");
        let event_ok = vfs_delete_db(EVENT_DB_FILENAME, "recovery flag").await;
        let gossip_ok = vfs_delete_db(GOSSIP_DB_FILENAME, "recovery flag").await;
        if event_ok && gossip_ok {
            crate::utils::db_corruption::reset_recovery_attempts();
        } else {
            log::warn!(
                "[db-recovery] cache-file deletion incomplete (event={event_ok}, \
                 gossip={gossip_ok}) — keeping the reload-attempt counter"
            );
        }
    } else {
        crate::utils::db_corruption::reset_recovery_attempts();
    }
}

/// WASM: register OPFS SAHPool VFS, then relaxed-IDB VFS. Returns the VFS
/// name to use, or None when neither is available (caller falls back to
/// in-memory). Mirrors the nostr-sqlite README pattern.
///
/// NOTE: SAHPool SyncAccessHandles are exclusive per directory — a second
/// tab of the app cannot install the same pool and will fall through to the
/// IDB VFS, meaning each tab keeps an independent (relay-rehydratable)
/// cache. That is accepted behavior for a cache.
#[cfg(target_arch = "wasm32")]
async fn register_sqlite_vfs() -> Option<&'static str> {
    use sqlite_wasm_rs::WasmOsCallback;
    use sqlite_wasm_vfs::relaxed_idb::{install as install_relaxed_idb_vfs, RelaxedIdbCfgBuilder};
    use sqlite_wasm_vfs::sahpool::{install as install_opfs_sahpool_vfs, OpfsSAHPoolCfgBuilder};

    let opfs = OpfsSAHPoolCfgBuilder::new()
        .vfs_name(SQLITE_OPFS_VFS)
        .directory(SQLITE_OPFS_DIRECTORY)
        .build();
    match install_opfs_sahpool_vfs::<WasmOsCallback>(&opfs, false).await {
        Ok(_) => {
            log::info!("SQLite VFS: OPFS SAHPool registered");
            return Some(SQLITE_OPFS_VFS);
        }
        Err(e) => log::warn!("SQLite VFS: OPFS SAHPool install failed: {e}"),
    }
    let idb = RelaxedIdbCfgBuilder::new().vfs_name(SQLITE_IDB_VFS).build();
    match install_relaxed_idb_vfs::<WasmOsCallback>(&idb, false).await {
        Ok(_) => {
            log::info!("SQLite VFS: relaxed IndexedDB registered (OPFS unavailable — possibly another tab holds the SAH pool)");
            return Some(SQLITE_IDB_VFS);
        }
        Err(e) => log::warn!("SQLite VFS: relaxed IndexedDB install failed: {e}"),
    }
    log::warn!("SQLite VFS: neither OPFS nor IDB available — database will be in-memory only (data lost on refresh)");
    None
}

/// Probe the event database with reads: a point lookup plus a full-table
/// COUNT sweep. Latent page corruption that survived open-time migrations
/// surfaces here as a corruption-class error; anything else is not
/// actionable at boot.
#[cfg(target_arch = "wasm32")]
async fn event_db_probe_error(db: &nostr_sqlite::store::NostrSqlite) -> Option<String> {
    let corruption = |msg: String| {
        if crate::utils::db_corruption::is_corruption_error(&msg) {
            Some(msg)
        } else {
            None
        }
    };

    // Point lookup (`EventId::all_zeros()` is pub(crate) upstream — inline
    // the 64 zeros).
    const ZERO_EVENT_ID: &str =
        "0000000000000000000000000000000000000000000000000000000000000000";
    let probe_id = match EventId::from_hex(ZERO_EVENT_ID) {
        Ok(id) => id,
        Err(_) => return None, // constant is valid hex; unreachable
    };
    if let Err(e) = db.event_by_id(&probe_id).await {
        let msg = e.to_string();
        if let Some(err) = corruption(msg.clone()) {
            return Some(err);
        }
        log::debug!("Event DB boot probe failed (non-corruption): {msg}");
    }

    // Full-table sweep: an empty filter makes `count` run
    // `SELECT COUNT(*) FROM events` (nostr-sqlite build_filter's
    // empty-filter Count clause — the LIMIT `count()` applies caps result
    // rows, not the scan), traversing every `events` b-tree page so rotten
    // pages anywhere in the table surface, not just the point-lookup page.
    match db.count(Filter::new()).await {
        Ok(events_total) => {
            log::info!("[db-recovery] event DB full sweep ok ({events_total} events)");
            None
        }
        Err(e) => {
            let msg = e.to_string();
            if let Some(err) = corruption(msg.clone()) {
                return Some(err);
            }
            log::debug!("Event DB count sweep failed (non-corruption): {msg}");
            None
        }
    }
}

/// Write round-trip probe that mirrors real relay ingestion: sign a
/// throwaway kind-20 (NIP-68 picture) event shaped like the photo traffic
/// `/photos` ingests, run the exact per-event call sequence the SDK's
/// relay task runs — `check_id` (reads `deleted_ids` + the events PK),
/// `save_event` (INSERT into `events` + all six of its indexes + the
/// single-letter tag ranges in `event_tags`) — then clean up with
/// `delete`.
///
/// The tag set matters: `event_tags` is keyed `(tag_name, tag_value,
/// event_id)` and nostr-sqlite only indexes **single-letter** tags
/// (`extract_tags` filters on `single_letter_tag()`), so inserts land in
/// b-tree pages by tag-name range. A lone `t` tag (this probe's earlier
/// shape) never touches the `x`/`m` ranges every photo event writes —
/// torn-page corruption there kills each photo save while the probe
/// sails through. The probe therefore carries `x` (64-hex media hash),
/// `m` (image/jpeg) and `t` (hashtag). `imeta` itself is NOT indexed
/// (multi-letter — stored only in the `events.tags` JSONB column), but is
/// included so the probe event is a spec-valid picture and exercises the
/// JSONB write path too.
///
/// A failed `save_event` makes nostr-sdk drop every relay EVENT before
/// any subscription sees it (`relay/inner.rs` saves *before* notifying),
/// so read probes alone can't guarantee feeds work.
///
/// The probe event is signed by fresh throwaway keys, never published,
/// and deleted immediately; should the cleanup be skipped by a crash, one
/// picture-less probe note from an unfollowed random key is invisible to
/// every feed.
#[cfg(target_arch = "wasm32")]
async fn event_db_write_probe_error(db: &nostr_sqlite::store::NostrSqlite) -> Option<String> {
    use nostr::event::FinalizeEvent;

    let classify = |msg: String| {
        if crate::utils::db_corruption::is_corruption_error(&msg) {
            Some(msg)
        } else {
            log::debug!("Event DB write probe failed (non-corruption): {msg}");
            None
        }
    };

    let keys = Keys::generate();
    // Realistic media-hash shape: 64 hex chars, exactly what photo events
    // index under the single-letter `x` range.
    let probe_hash = keys.public_key().to_hex();
    let event = match EventBuilder::new(
        Kind::from(20u16), // NIP-68 picture — the shape /photos ingests
        "nostr.blue local cache probe",
    )
    .tag(Tag::custom(
        "imeta",
        vec![
            "url https://probe.nostr.blue/local-cache-probe.jpg".to_string(),
            "m image/jpeg".to_string(),
            format!("x {probe_hash}"),
            "alt nostr.blue local cache probe".to_string(),
        ],
    ))
    .tag(Tag::custom("x", vec![probe_hash.clone()]))
    .tag(Tag::custom("m", vec!["image/jpeg".to_string()]))
    .tag(Tag::hashtag("db-probe"))
    .finalize(&keys)
    {
        Ok(event) => event,
        Err(e) => {
            // Fresh local keys make a signing failure all but impossible —
            // and it would not indicate corruption. Skip the probe.
            log::debug!("Event DB write probe couldn't sign probe event: {e}");
            return None;
        }
    };

    // Mirror the relay ingestion order exactly: check_id runs before
    // save_event for every ingested event (relay handle_event), reading
    // `deleted_ids` + the events PK.
    if let Err(e) = db.check_id(&event.id).await {
        return classify(e.to_string());
    }

    if let Err(e) = db.save_event(&event).await {
        return classify(e.to_string());
    }

    // Cleanup pass: a corruption-class failure here indicts the write path
    // just the same. Non-corruption failures only leave the (invisible)
    // probe note behind.
    match db.delete(Filter::new().id(event.id)).await {
        Ok(()) => None,
        Err(e) => classify(e.to_string()),
    }
}

/// Probe the gossip store with a trivial read (same rationale as
/// [`event_db_probe_error`]).
#[cfg(target_arch = "wasm32")]
async fn gossip_store_probe_error(
    store: &nostr_gossip_sqlite::store::NostrGossipSqlite,
) -> Option<String> {
    let limit = NonZeroUsize::new(1).expect("1 is non-zero");
    match store
        .outdated_public_keys(GossipListKind::Nip65, limit)
        .await
    {
        Ok(_) => None,
        Err(e) => {
            let msg = e.to_string();
            if crate::utils::db_corruption::is_corruption_error(&msg) {
                Some(msg)
            } else {
                log::debug!("Gossip store boot probe failed (non-corruption): {msg}");
                None
            }
        }
    }
}

/// Open the platform event database. The result is shared across client
/// rebuilds so event history survives login/logout.
async fn open_shared_database() -> Result<Arc<dyn NostrDatabase>, String> {
    #[cfg(target_arch = "wasm32")]
    {
        use nostr_sqlite::store::NostrSqlite;

        async fn open(vfs: Option<&'static str>) -> Result<NostrSqlite, nostr_database::error::Error>
        {
            match vfs {
                Some(v) => {
                    NostrSqlite::builder()
                        .persistent_with_vfs(EVENT_DB_FILENAME, v)
                        .process_nip09(false)
                        .process_nip62(false)
                        .build()
                        .await
                }
                None => {
                    NostrSqlite::builder()
                        .in_memory()
                        .process_nip09(false)
                        .process_nip62(false)
                        .build()
                        .await
                }
            }
        }

        // Install the VFS first (the pool utils perform deletions), then
        // honor any recovery request queued by the publish queue BEFORE the
        // first open — deletion requires a closed database.
        let vfs = register_sqlite_vfs().await;
        consume_recovery_request().await;

        // Open-time corruption: `build()` runs migrations inside a
        // transaction, so gross corruption fails here already.
        let mut db = match open(vfs).await {
            Ok(db) => db,
            Err(e) => {
                let msg = e.to_string();
                if !crate::utils::db_corruption::is_corruption_error(&msg) {
                    return Err(format!("Failed to open nostr-sqlite: {msg}"));
                }
                log::warn!("[db-recovery] event DB corrupt at open ({msg}); deleting and rebuilding");
                vfs_delete_db(EVENT_DB_FILENAME, "event DB open failure").await;
                open(vfs)
                    .await
                    .map_err(|e| format!("Failed to open nostr-sqlite after reset: {e}"))?
            }
        };

        // Latent page corruption that survived open-time migrations
        // surfaces on the first real read OR the first real write — a point
        // read can pass while write-path pages are rotten, and a failed
        // save makes nostr-sdk drop every relay EVENT before any
        // subscription sees it. Probe both BEFORE the store is shared
        // with the client (SHARED is a OnceLock — after that, a reset would
        // require a full reload). Dropping the probe-failed store closes
        // the connection, releasing the OPFS SyncAccessHandle for deletion.
        let mut probe_error = event_db_probe_error(&db).await;
        if probe_error.is_none() {
            probe_error = event_db_write_probe_error(&db).await;
        }
        if let Some(err) = probe_error {
            log::warn!("[db-recovery] event DB corrupt ({err}); deleting and rebuilding");
            drop(db);
            vfs_delete_db(EVENT_DB_FILENAME, "event DB probe").await;
            db = open(vfs)
                .await
                .map_err(|e| format!("Failed to open nostr-sqlite after reset: {e}"))?;
        } else {
            // Observability contract: this line proves the probes RAN and
            // PASSED in this build. Absent from the console after a reload
            // → the running wasm predates the probes (stale build —
            // restart dx serve / hard-reload); present alongside a rebuild
            // warn above → corruption was detected and self-healed;
            // present with no warn → DB healthy.
            log::info!("[db-recovery] boot probes passed (read + write + full sweep)");
        }

        let policy_db = expiration_db::PolicySqliteDatabase::new(db);
        policy_db.hydrate_from_inner().await;
        Ok(Arc::new(policy_db))
    }
    #[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
    {
        let data_dir = crate::platform::storage::data_dir();
        let db_path = data_dir.join("nostr-blue-ndb");
        let policy_path = data_dir.join("nostr-blue-ndb-policy.sqlite3");

        let (policy_db, raw_db, wake_rx) = tokio::task::spawn_blocking(move || -> Result<_, String> {
            crate::stores::ndb::policy_db::PolicyNdbDatabase::<NdbDatabase>::apply_pending_wipe_before_open(
                &db_path,
                &policy_path,
            );
            std::fs::create_dir_all(&db_path)
                .map_err(|e| format!("Failed to create NDB dir: {}", e))?;
            let db_path_str = db_path.to_string_lossy().to_string();

            let (wake_tx, wake_rx) = std::sync::mpsc::channel::<()>();
            let wake_tx = std::sync::Mutex::new(wake_tx);

            // Mapsize is a virtual-address reservation, not committed RAM.
            // On Android the full 1 TiB reservation can fail (the
            // "mdb_env_open failed, error 12" lines) — nostrdb's Ndb::new
            // then halves the mapsize and retries down to a 512 MiB floor
            // (nostrdb-0.9.0 src/ndb.rs), so a smaller-but-workable map is
            // expected there. Do not gate ndb off mobile for this.
            let config = nostrdb::Config::new()
                .set_ingester_threads(2)
                .set_mapsize(1024usize * 1024 * 1024 * 1024)
                .set_sub_callback(move |_sub_id: u64| {
                    let _ = wake_tx.lock().unwrap_or_else(|e| e.into_inner()).send(());
                });

            let ndb = nostrdb::Ndb::new(&db_path_str, &config)
                .map_err(|e| format!("Failed to open NDB: {}", e))?;
            let database = NdbDatabase::from(ndb);
            let raw_db = database.clone();
            let policy_db =
                crate::stores::ndb::policy_db::PolicyNdbDatabase::open(database, &policy_path);
            Ok((policy_db, raw_db, wake_rx))
        })
        .await
        .map_err(|e| format!("NDB open task panicked: {e}"))??;

        crate::stores::ndb::set_ndb(raw_db)
            .map_err(|_| "NDB already initialized".to_string())?;
        crate::stores::ndb::worker::set_wake_receiver(wake_rx);

        Ok(Arc::new(policy_db))
    }
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "native")))]
    {
        Ok(Arc::new(nostr_memory::MemoryDatabase::unbounded()))
    }
}

/// Open the shared gossip store. sqlite-backed where possible so NIP-65
/// relay lists survive sessions (faster DM/outbox cold starts); falls back
/// to the bounded in-memory store.
async fn open_shared_gossip() -> Arc<dyn NostrGossip> {
    #[cfg(feature = "native")]
    {
        let path = crate::platform::storage::data_dir().join("nostr-blue-gossip.sqlite3");
        match nostr_gossip_sqlite::store::NostrGossipSqlite::open(&path).await {
            Ok(store) => {
                log::info!("Gossip store: sqlite at {:?}", path);
                return Arc::new(throttled_gossip::ThrottledGossip::new(store));
            }
            Err(e) => log::warn!("Gossip sqlite open failed ({e}); falling back to memory"),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        use nostr_gossip_sqlite::store::NostrGossipSqlite;
        if let Some(vfs) = register_sqlite_vfs().await {
            let memory_fallback = || {
                Arc::new(throttled_gossip::ThrottledGossip::new(
                    nostr_gossip_memory::store::NostrGossipMemory::bounded(
                        NonZeroUsize::new(10_000).expect("10_000 is non-zero"),
                    ),
                )) as Arc<dyn NostrGossip>
            };
            // Same corruption ladder as the event DB in
            // `open_shared_database`: open-time migration failure, then a
            // trivial-read probe. A corrupt gossip store poisons every
            // publish (the SDK processes each sent event through it BEFORE
            // contacting relays), so reset rather than limp along.
            let mut store = match NostrGossipSqlite::open_with_vfs(GOSSIP_DB_FILENAME, vfs).await {
                Ok(store) => store,
                Err(e) => {
                    let msg = e.to_string();
                    if !crate::utils::db_corruption::is_corruption_error(&msg) {
                        log::warn!("Gossip sqlite open failed ({msg}); falling back to memory");
                        return memory_fallback();
                    }
                    log::warn!("[db-recovery] gossip store corrupt at open ({msg}); deleting and rebuilding");
                    vfs_delete_db(GOSSIP_DB_FILENAME, "gossip open failure").await;
                    match NostrGossipSqlite::open_with_vfs(GOSSIP_DB_FILENAME, vfs).await {
                        Ok(store) => store,
                        Err(e) => {
                            log::warn!("Gossip sqlite reopen failed after reset ({e}); falling back to memory");
                            return memory_fallback();
                        }
                    }
                }
            };
            if let Some(err) = gossip_store_probe_error(&store).await {
                log::warn!("[db-recovery] gossip store corrupt ({err}); deleting and rebuilding");
                drop(store); // close the connection before deleting
                vfs_delete_db(GOSSIP_DB_FILENAME, "gossip probe").await;
                store = match NostrGossipSqlite::open_with_vfs(GOSSIP_DB_FILENAME, vfs).await {
                    Ok(store) => store,
                    Err(e) => {
                        log::warn!("Gossip sqlite reopen failed after reset ({e}); falling back to memory");
                        return memory_fallback();
                    }
                };
            }
            log::info!("Gossip store: sqlite ({vfs})");
            return Arc::new(throttled_gossip::ThrottledGossip::new(store));
        }
    }
    Arc::new(throttled_gossip::ThrottledGossip::new(
        nostr_gossip_memory::store::NostrGossipMemory::bounded(
            NonZeroUsize::new(10_000).expect("10_000 is non-zero"),
        ),
    ))
}

// Note: bootstrap relays use granular `AddRelay` methods (never `.opts(...)`)
// so `base_client_builder`'s native SOCKS5/Tor proxy and idle-sleep config are
// preserved. Do NOT enable `ban_relay_on_mismatch`: the SDK's verification
// includes the filter's `since`, so legitimate stored-event replay on a
// `since`-bearing live subscription would permanently ban the relay.

/// Runtime-free mirror of `AppSettings.proxy_url` so `base_client_builder` and
/// `coverage::is_connectable_relay_url` can read the active SOCKS5/Tor proxy
/// without requiring a Dioxus runtime.
static PROXY_URL_MIRROR: LazyLock<std::sync::RwLock<Option<String>>> =
    LazyLock::new(|| std::sync::RwLock::new(None));

/// Parse a user-supplied SOCKS5/Tor proxy string into `(SocketAddr, onion_only)`.
///
/// Accepts `socks5h://127.0.0.1:9050`, `socks5://127.0.0.1:9050`,
/// `socks5h://localhost:9050`, `onion://127.0.0.1:9050` (Tor `.onion`-only),
/// or bare `127.0.0.1:9050` / `localhost:9050`.
#[cfg(not(target_arch = "wasm32"))]
pub fn parse_proxy_config(raw: &str) -> Option<(std::net::SocketAddr, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (onion_only, rest) = if let Some(s) = trimmed.strip_prefix("onion://") {
        (true, s)
    } else if let Some(s) = trimmed.strip_prefix("socks5h://") {
        (false, s)
    } else if let Some(s) = trimmed.strip_prefix("socks5://") {
        (false, s)
    } else {
        (false, trimmed)
    };
    let host_port = rest.trim_end_matches('/');
    if let Ok(addr) = host_port.parse::<std::net::SocketAddr>() {
        return Some((addr, onion_only));
    }
    // Support `localhost:<port>` without touching OS DNS.
    if let Some(port_str) = host_port
        .strip_prefix("localhost:")
        .or_else(|| host_port.strip_prefix("LOCALHOST:"))
        && let Ok(port) = port_str.parse::<u16>()
        && port > 0
    {
        return Some((
            std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            onion_only,
        ));
    }
    None
}

/// Returns `true` when `url` is explicitly allowlisted to bypass a full
/// SOCKS5/Tor proxy on the main relay pool: ONLY an active E2E loopback relay
/// or an entry explicitly configured by the user in `LOCAL_RELAYS` (read via
/// the runtime-free `LOCAL_RELAYS_MIRROR`). Arbitrary loopback or `*.localhost`
/// URLs are NEVER exempted.
#[cfg(not(target_arch = "wasm32"))]
fn should_bypass_proxy_for_main_pool(url: &nostr::types::url::RelayUrl) -> bool {
    let url_str = url.as_str();
    crate::stores::relay::e2e_override::is_active_e2e_relay_url(url_str)
        || crate::services::admission_policy::is_configured_local_relay(url_str)
}

/// Build the SDK [`nostr_sdk::proxy::Proxy`] for the active mirror state.
///
/// Fails **closed** when `PROXY_URL_MIRROR` holds an unparseable non-empty
/// specification by pointing at an unroutable closed loopback sentinel port
/// (`127.0.0.1:1`) so relays never silently connect direct.
///
/// When `allow_local_relay_bypass` is `true` (main pool), full-proxy specs
/// bypass ONLY explicitly user-configured `LOCAL_RELAYS` (and active E2E
/// override) via [`nostr_sdk::proxy::Proxy::custom`]. When `false`
/// (`ephemeral_client`), full-proxy specs strictly use [`nostr_sdk::proxy::Proxy::all`].
#[cfg(not(target_arch = "wasm32"))]
fn resolve_sdk_proxy_for_pool(allow_local_relay_bypass: bool) -> Option<nostr_sdk::proxy::Proxy> {
    let mirror = PROXY_URL_MIRROR
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let raw = mirror.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    match parse_proxy_config(raw) {
        Some((addr, true)) => Some(nostr_sdk::proxy::Proxy::onion(addr)),
        Some((addr, false)) => {
            if allow_local_relay_bypass {
                Some(nostr_sdk::proxy::Proxy::custom(move |url| {
                    if should_bypass_proxy_for_main_pool(url) {
                        None
                    } else {
                        Some(addr)
                    }
                }))
            } else {
                Some(nostr_sdk::proxy::Proxy::all(addr))
            }
        }
        None => {
            let safe_raw = crate::platform::http::redact_proxy_url(raw);
            log::error!(
                "Invalid configured relay proxy '{safe_raw}'; failing closed instead of connecting direct"
            );
            let dead = std::net::SocketAddr::from(([127, 0, 0, 1], 1));
            if raw.starts_with("onion://") {
                Some(nostr_sdk::proxy::Proxy::onion(dead))
            } else {
                Some(nostr_sdk::proxy::Proxy::all(dead))
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_sdk_proxy() -> Option<nostr_sdk::proxy::Proxy> {
    resolve_sdk_proxy_for_pool(true)
}

/// Update the runtime-free proxy URL mirror (called on boot and settings update).
pub fn set_proxy_mirror(proxy_url: Option<String>) {
    let cleaned = proxy_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    *PROXY_URL_MIRROR
        .write()
        .unwrap_or_else(|e| e.into_inner()) = cleaned;
}

/// Whether a native SOCKS5/Tor proxy is currently configured (returns `true`
/// for any non-empty configured proxy, including fail-closed invalid specs).
pub fn is_native_proxy_configured() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        PROXY_URL_MIRROR
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    }
}

/// Maximum average relay latency budget: disabled (`None`) while a native
/// SOCKS5/Tor proxy is active so `.onion` relays (commonly 2-8s over Tor
/// circuits) are never dropped by the 2s clearnet cap.
pub fn active_max_avg_latency() -> Option<Duration> {
    if is_native_proxy_configured() {
        None
    } else {
        Some(Duration::from_secs(2))
    }
}

/// Build [`nostr_sdk::relay::RelayOptions`] carrying the active native
/// SOCKS5/Tor proxy (when configured) and proxy-aware latency limits.
/// Used by standalone transports (`NostrConnect`, `NostrWalletConnect`).
pub fn active_relay_options_with_proxy() -> nostr_sdk::relay::RelayOptions {
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut opts = nostr_sdk::relay::RelayOptions::default();
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(proxy) = resolve_sdk_proxy() {
        opts = opts.proxy(proxy).max_avg_latency(None);
    }
    opts
}

/// Attach the active native SOCKS5/Tor proxy (if configured) to the main pool's
/// [`nostr_sdk::client::ClientBuilder`] (exempting only explicit `LOCAL_RELAYS`).
pub(crate) fn apply_proxy_to_client_builder(
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    mut builder: nostr_sdk::client::ClientBuilder,
) -> nostr_sdk::client::ClientBuilder {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(proxy) = resolve_sdk_proxy_for_pool(true) {
        builder = builder.proxy(proxy);
    }
    builder
}

/// Attach the active native SOCKS5/Tor proxy strictly (`Proxy::all` for full
/// proxies, with ZERO local/loopback exemption) to an ephemeral client builder.
pub(crate) fn apply_ephemeral_proxy_to_client_builder(
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    mut builder: nostr_sdk::client::ClientBuilder,
) -> nostr_sdk::client::ClientBuilder {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(proxy) = resolve_sdk_proxy_for_pool(false) {
        builder = builder.proxy(proxy);
    }
    builder
}

/// Compute `GossipAllowedRelays` for the main client pool.
///
/// When `allow_onion` is `true` (native SOCKS5/Tor proxy active), `without_tls`
/// MUST also be `true` because `nostr-gossip`'s `is_allowed()` rejects
/// `ws://*.onion` whenever `without_tls == false`. Clearnet `ws://` relays are
/// still strictly rejected by [`NostrBlueAdmissionPolicy::admit_relay`] via
/// [`crate::stores::relay::coverage::is_connectable_relay_url`].
fn gossip_allowed_relays(allow_onion: bool, has_e2e_relay: bool) -> GossipAllowedRelays {
    GossipAllowedRelays {
        onion: allow_onion,
        local: false,
        without_tls: allow_onion || has_e2e_relay,
    }
}

/// Rebuild the active Nostr client so a changed native SOCKS5/Tor proxy takes
/// effect immediately while preserving any attached signer.
pub async fn apply_proxy_change() -> std::result::Result<(), String> {
    if get_client().is_none() {
        return Ok(());
    }
    let cached_pk = crate::stores::auth_store::get_pubkey()
        .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok());
    let authenticator = get_signer()
        .map(|s| crate::stores::signer::BlueAuthenticator::new(s.as_nostr_signer(), cached_pk));
    let new_client = rebuild_client(authenticator).await?;
    crate::stores::relay::nip65::reapply_cached_relays_to_client(new_client).await;
    Ok(())
}

/// Fail-closed detach of the active in-memory signer before rebuilding a
/// remote signer transport (e.g. NIP-46) for a proxy change, without clearing
/// persisted `signer_info` credentials or rebuilding the client yet.
pub(crate) fn detach_signer_for_proxy_rebuild() {
    *HAS_SIGNER.write() = false;
    *CURRENT_SIGNER.write() = None;
    crate::stores::relay::auth_coordinator::set_auth_available(false);
    notify_readiness_gates();
    crate::services::admission_policy::refresh_relay_mirrors();
}

/// Stage a rebuilt signer into memory right before [`apply_proxy_change`] runs
/// so the proxy switch performs a single client rebuild that preserves all
/// cached NIP-65, DM, local, and indexer relays.
pub(crate) fn stage_signer_for_proxy_rebuild(signer: SignerType) {
    crate::stores::relay::auth_coordinator::set_auth_available(true);
    *CURRENT_SIGNER.write() = Some(signer);
    *HAS_SIGNER.write() = true;
    notify_readiness_gates();
    crate::services::admission_policy::refresh_relay_mirrors();
}

/// Base ClientBuilder carrying the shared configuration. Used at boot AND
/// on login/logout rebuilds.
fn base_client_builder(
    shared: &SharedResources,
    authenticator: Option<crate::stores::signer::BlueAuthenticator>,
) -> nostr_sdk::client::ClientBuilder {
    let gossip_limits = GossipRelayLimits {
        read_relays_per_user: 5,
        write_relays_per_user: 3,
        hint_relays_per_user: 2,
        ..Default::default()
    };
    #[cfg(not(target_arch = "wasm32"))]
    let native_proxy_cfg = PROXY_URL_MIRROR
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        .and_then(parse_proxy_config);
    #[cfg(not(target_arch = "wasm32"))]
    let allow_onion = native_proxy_cfg.is_some();
    #[cfg(target_arch = "wasm32")]
    let allow_onion = false;

    let mut builder = nostr_sdk::client::ClientBuilder::new()
        .database(shared.database.clone())
        .gossip(shared.gossip.clone())
        .gossip_config(
            GossipConfig::default()
                .limits(gossip_limits)
                .allowed(gossip_allowed_relays(
                    allow_onion,
                    crate::stores::relay::e2e_override::active_e2e_relay().is_some(),
                )),
        )
        .verify_subscriptions(true)
        // See relay_options_default(): banning on filter mismatch is a trap
        // (the SDK's match includes `since`, so stored-event delivery on
        // `since`-bearing live subs bans the relay terminally).
        .ban_relay_on_mismatch(false)
        // `tokio::sync::broadcast` retains each sent `ClientNotification`
        // (`Box<Event>` / `Box<RelayMessage>`) until overwritten on wraparound,
        // and every new relay EVENT consumes 2 slots (`Message(Event)` +
        // `Event`). Because `NotificationStream` silently skips `Lagged`,
        // WASM uses 16_384 (8,192 distinct queued events — safe above bounded
        // boot bursts while halving steady-state pinned ring RAM) and native
        // retains 32_768 for heavier archive/DM syncs.
        .notification_channel_size({
            #[cfg(target_arch = "wasm32")]
            const NOTIFICATION_CHANNEL_SIZE: usize = 16_384;
            #[cfg(not(target_arch = "wasm32"))]
            const NOTIFICATION_CHANNEL_SIZE: usize = 32_768;
            NonZeroUsize::new(NOTIFICATION_CHANNEL_SIZE).expect("non-zero")
        })
        .sleep_when_idle(SleepWhenIdle::Enabled {
            timeout: Duration::from_secs(90),
        })
        .monitor(shared.monitor.clone())
        .relay_limits(crate::services::admission_policy::relay_limits())
        .admit_policy(NostrBlueAdmissionPolicy);
    if let Some(max_latency) = active_max_avg_latency() {
        builder = builder.max_avg_latency(max_latency);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((addr, onion_only)) = native_proxy_cfg {
        log::info!(
            "Configuring native relay SOCKS5 proxy: {} (onion_only={})",
            addr,
            onion_only
        );
    }
    builder = apply_proxy_to_client_builder(builder);
    // Cap the pool at 100 relays on WASM. The browser WebSocket limit
    // is ~200/tab; 100 leaves headroom for other consumers (HLS audio,
    // nests, service worker). SleepWhenIdle(30s) closes idle relay
    // WebSockets, and cleanup_gossip_relays (5 min) evicts stale
    // GOSSIP-only relays, so the active WebSocket count stays well
    // under 100 in practice. Desktop stays uncapped.
    #[cfg(target_arch = "wasm32")]
    {
        builder = builder.max_relays(NonZeroUsize::new(100));
    }
    if let Some(auth) = authenticator {
        builder = builder.authenticator(auth);
    }
    builder
}

/// Add the bootstrap relays (defaults + DISCOVERY-only indexers) to a fresh
/// client. Uses granular `AddRelay` methods (never `.opts(...)`) so the
/// client-level native SOCKS5/Tor proxy and idle-sleep config are preserved.
///
/// When `use_default_relays_only` is `true` (used by [`set_read_only`] during
/// logout/account switch), always uses `DEFAULT_INDEXER_RELAYS` instead of
/// consulting the departing account's `INDEXER_RELAYS`.
async fn bootstrap_relay_pool(client: &Client, use_default_relays_only: bool) {
    // Synchronize the admission policy's AUTH-approved and blocked-relay
    // mirrors synchronously before adding/connecting any relay so early
    // NIP-42 AUTH challenges never race the background reactive mirror sync.
    crate::services::admission_policy::refresh_relay_mirrors();
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        log::info!("E2E mode active: routing all bootstrap + discovery traffic to {e2e_url}");
        let status = match client
            .add_relay(&e2e_url)
            .max_avg_latency(active_max_avg_latency())
            .verify_subscriptions(true)
            .ban_relay_on_mismatch(false)
            .adjust_retry_interval(true)
            .capabilities(
                nostr_sdk::relay::RelayCapabilities::READ
                    | nostr_sdk::relay::RelayCapabilities::WRITE
                    | nostr_sdk::relay::RelayCapabilities::DISCOVERY,
            )
            .await
        {
            Ok(_) => RelayStatus::Connecting,
            Err(e) => {
                log::error!("Failed to add E2E relay {e2e_url}: {e}");
                RelayStatus::Disconnected
            }
        };
        RELAY_POOL
            .resolve()
            .data()
            .write()
            .clone_from(&vec![RelayInfo::new(e2e_url, status)]);
        return;
    }
    let relay_futures: Vec<_> = DEFAULT_RELAYS
        .iter()
        .filter_map(|relay_url| {
            Url::parse(relay_url).ok().map(|_| {
                let url_str = relay_url.to_string();
                let url = *relay_url;
                async move {
                    match client
                        .add_relay(url)
                        .max_avg_latency(active_max_avg_latency())
                        .verify_subscriptions(true)
                        .ban_relay_on_mismatch(false)
                        .adjust_retry_interval(true)
                        .await
                    {
                        Ok(_) => {
                            log::debug!("Added relay with opts: {}", url_str);
                            RelayInfo::new(url_str, RelayStatus::Connecting)
                        }
                        Err(e) => {
                            log::error!("Failed to add relay {}: {}", url_str, e);
                            RelayInfo::new(url_str, RelayStatus::Disconnected)
                        }
                    }
                }
            })
        })
        .collect();
    let relay_infos: Vec<RelayInfo> = join_all(relay_futures).await;
    RELAY_POOL.resolve().data().write().clone_from(&relay_infos);

    // P2P/Mostro relays are NOT pre-added here — they're added lazily by
    // `ensure_p2p_relays_connected` when P2P routes mount (post-login,
    // when the user's actual Mostro node config is available). Pre-adding
    // hardcoded defaults wastes pool slots on relays the user may not need.

    log::info!("Adding discovery relays for gossip...");
    let discovery_urls = if use_default_relays_only {
        crate::stores::relay::nip65::DEFAULT_INDEXER_RELAYS
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    } else {
        let urls = crate::stores::relay::nip65::get_indexer_relay_urls();
        if urls.is_empty() {
            // Consolidated indexer defaults (single source: plan item #12 — the
            // legacy 3-relay DEFAULT_DISCOVERY_RELAYS set was merged into this
            // 6-relay taxonomy fallback).
            crate::stores::relay::nip65::DEFAULT_INDEXER_RELAYS
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        } else {
            urls
        }
    };
    for discovery_url in &discovery_urls {
        if let Err(e) = client
            .add_relay(discovery_url)
            .capabilities(nostr_sdk::relay::RelayCapabilities::DISCOVERY)
            .await
        {
            log::warn!("Failed to add discovery relay {}: {}", discovery_url, e);
        }
    }
}

/// Rebuild the client with (login) or without (logout) an authenticator.
///
/// 0.45 removed `Client::set_signer`; the only signer attachment point is
/// the build-time `ClientBuilder::authenticator`. Order matters: the new
/// client is written to `NOSTR_CLIENT` BEFORE the old one shuts down, so
/// the outer re-read loops (dispatcher, EOSE tracker, health poll,
/// provenance) pick up the new client immediately; the old client's
/// notification streams then terminate on `Shutdown`, letting stale
/// holders exit cleanly instead of keeping the old pool's sockets alive
/// (the pool shuts down on drop of the last Client handle).
/// Serializes client rebuilds: two interleaved rebuilds (login racing a
/// logout/npub-login on the multithreaded desktop runtime) would both
/// capture the same `old` client, and one old pool would never be shut
/// down — its sockets and per-relay retry tasks leak for the process
/// lifetime. `tokio::sync::Mutex` (not `std`) because the guard is held
/// across awaits: a std mutex re-locked from the same single-threaded wasm
/// task would deadlock.
static REBUILD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn rebuild_client(
    authenticator: Option<crate::stores::signer::BlueAuthenticator>,
) -> Result<Arc<Client>, String> {
    rebuild_client_inner(authenticator, false).await
}

async fn rebuild_client_inner(
    authenticator: Option<crate::stores::signer::BlueAuthenticator>,
    use_default_relays_only: bool,
) -> Result<Arc<Client>, String> {
    // Held across the whole swap (including the settle sleep) so the next
    // rebuild observes this rebuild's client as `old`.
    let _rebuild_serial = REBUILD_LOCK.lock().await;
    let shared = SHARED.get().ok_or("Shared resources not initialized")?;
    let new_client = Arc::new(base_client_builder(shared, authenticator).build());
    // Capture the notification stream BEFORE connecting so early frames
    // (AUTH challenges, initial EOSEs, fast backfill events) are buffered
    // for NotificationDispatcher rather than dropped before it re-attaches.
    let pre_rx = new_client.notifications();
    bootstrap_relay_pool(&new_client, use_default_relays_only).await;
    new_client.connect().await;
    let old = get_client();
    // Compute the next generation, stash the pre-connect notification stream
    // first, then publish `(new_gen, new_client)` atomically under `CLIENT_HANDLE`
    // so `get_client_with_generation()` and `CLIENT_GENERATION` never observe a
    // split generation/client pair.
    let new_gen = client_generation().saturating_add(1);
    stash_initial_notification_stream(new_gen, &new_client, pre_rx);
    signals::set_nostr_client_with_generation(new_gen, Some(new_client.clone()));
    CLIENT_REBUILT.notify_waiters();
    if let Some(old_client) = old {
        // Give re-readers a moment to observe the new signal, then stop the
        // old pool. Streams end, stale tasks wind down.
        crate::platform::timer::sleep_ms(150).await;
        old_client.shutdown().await;
        log::info!("Old client shut down after rebuild");
    }
    Ok(new_client)
}

/// Initialize the Nostr client and connect to relays
pub async fn initialize_client() -> std::result::Result<Arc<Client>, String> {
    log::info!("Initializing Nostr client...");
    let database = open_shared_database().await?;
    let gossip = open_shared_gossip().await;
    let monitor = Monitor::new(1024);
    let shared = SharedResources {
        database,
        gossip,
        monitor,
    };
    if SHARED.set(shared).is_err() {
        return Err("Client resources already initialized".to_string());
    }
    let shared = SHARED.get().expect("just set");
    let client = Arc::new(base_client_builder(shared, None).build());
    // Capture the notification stream before connecting so NotificationDispatcher
    // drains early boot frames instead of missing everything sent during boot.
    let pre_rx = client.notifications();
    bootstrap_relay_pool(&client, false).await;

    // Use fast connection with 2-second timeout for quick initial connection
    log::info!("Attempting fast relay connection...");
    let _connected = relay::try_connect_relays(&client, Duration::from_secs(2)).await;

    // Spawn PERSISTENT connection tasks for every pool member. `try_connect`
    // above is one-shot (no retry on failure); on a cold WASM start the TLS
    // handshakes often exceed its 2s window, leaving relays (including the
    // DISCOVERY-only indexers) unconnected until something else connects them.
    // `connect()` is non-blocking — it just spawns a retry task per relay
    // (with the relay's default `reconnect: true`) — so relays keep trying in
    // the background and become usable within a few seconds. This is what makes
    // the indexer metadata fetches (and logged-out global feed) work on a cold
    // first boot, instead of staying "No relays connected" until login.
    client.connect().await;

    // Always spawn background retry to ensure all relays get connection attempts
    // Even if some relays connected, others may have failed and need retries
    log::info!("Spawning background connection task for relay reliability...");
    #[cfg(target_arch = "wasm32")]
    {
        let client_for_connect = client.clone();
        wasm_bindgen_futures::spawn_local(async move {
            relay::connection::ensure_relays_ready(&client_for_connect).await;
            log::info!("Background relay connections completed");
        });
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let client_for_connect = client.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
        tokio::spawn(async move {
            let output = client_for_connect
                .try_connect()
                .timeout(Duration::from_secs(3))
                .await;
            let success = !output.success.is_empty();
            let _ = tx.send(success);
            log::info!("Background relay connections completed (success={})", success);
        });
        spawn_forever(async move {
            if let Some(true) = rx.recv().await {
                let already_connected = *RELAY_CONNECTED.peek();
                if !already_connected {
                    *RELAY_CONNECTED.write() = true;
                }
            }
        });
    }
    // Bump generation on initial client creation too so hooks/watchers keyed on
    // generation re-run once the initial client attaches, publishing
    // `(init_gen, client)` atomically after stashing the notification stream.
    let init_gen = client_generation().saturating_add(1);
    stash_initial_notification_stream(init_gen, &client, pre_rx);
    signals::set_nostr_client_with_generation(init_gen, Some(client.clone()));
    *CLIENT_INITIALIZED.write() = true;
    CLIENT_REBUILT.notify_waiters();
    notify_readiness_gates();
    #[cfg(feature = "native")]
    {
        if crate::stores::ndb::get_ndb().is_some()
            && let Err(e) = crate::stores::ndb::start_ndb_worker()
        {
            log::error!("Failed to start NdbWorker: {}", e);
        }
    }
    ensure_vdom_background_loops(client.clone());
    crate::stores::notification_dispatcher::NotificationDispatcher::init(client.clone());
    if let Some(dispatcher) = crate::stores::notification_dispatcher::NotificationDispatcher::instance() {
        dispatcher.start_listener();
    }
    crate::stores::eose_tracker::EoseTracker::init(client.clone());
    log::info!("Nostr client initialized with relays ready");
    Ok(client)
}

/// Start the native 3s `UNKNOWN_IDS` drain pump on the active Dioxus
/// `VirtualDom` runtime with a generation-checked `AtomicU64` RAII `Drop` latch.
///
/// NOTE: `UnknownIds::send_and_clear()` calls `profiles::queue_profile_request`
/// (`PROFILE_REQUEST_QUEUE: GlobalSignal`) and `nostr_client::fetch`
/// (`wait_for_user_relays`, reading `CLIENT_INITIALIZED` / `HAS_SIGNER` /
/// `USER_RELAYS_APPLIED` / `AUTH_RESTORING` `GlobalSignal`s), so it MUST execute
/// on the Dioxus `VirtualDom` runtime (not a raw `tokio::spawn` thread, where
/// `GlobalSignal` access panics). Its RAII `Drop` guard resets the latch when
/// `VirtualDom::drop` tears down on Android Activity recreation so
/// [`ensure_vdom_background_loops`] restarts it cleanly (`W3-P1-03`).
#[cfg(feature = "native")]
fn start_unknown_ids_pump() {
    use std::sync::atomic::{AtomicU64, Ordering};

    static UNKNOWN_IDS_NEXT_GEN: AtomicU64 = AtomicU64::new(1);
    static UNKNOWN_IDS_RUNNING_GEN: AtomicU64 = AtomicU64::new(0);

    struct UnknownIdsPumpGuard(u64);
    impl Drop for UnknownIdsPumpGuard {
        fn drop(&mut self) {
            let _ = UNKNOWN_IDS_RUNNING_GEN.compare_exchange(
                self.0,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
    }

    let mut my_gen = UNKNOWN_IDS_NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    if my_gen == 0 {
        my_gen = UNKNOWN_IDS_NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    }
    if UNKNOWN_IDS_RUNNING_GEN
        .compare_exchange(0, my_gen, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let guard = UnknownIdsPumpGuard(my_gen);
    crate::platform::spawn::spawn_forever_catch_unwind("ndb_unknown_ids_pump", async move {
        let _guard = guard;
        loop {
            crate::platform::timer::sleep(std::time::Duration::from_secs(3)).await;
            let mut ids = {
                let mut lock = crate::stores::ndb::unknown_ids::UNKNOWN_IDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *lock)
            };
            if !ids.is_empty() {
                let _ = ids.process_queued_events().await;
                if ids.ready_to_send()
                    && let Some(c) = crate::stores::nostr_client::get_client()
                {
                    let _ = ids.send_and_clear(&c).await;
                }
            }
            {
                let mut lock = crate::stores::ndb::unknown_ids::UNKNOWN_IDS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                std::mem::swap(&mut *lock, &mut ids);
            }
        }
    });
}

/// Idempotently ensure all `VirtualDom`-scoped background loops are running on
/// the current Dioxus runtime (`W3-P1-03`).
///
/// Called both at the end of [`initialize_client`] and on Android Activity /
/// `VirtualDom` recreation when `get_client()` already returns `Some(...)`
/// (re-hydration path). Each loop owns a generation-checked `AtomicU64` RAII
/// `Drop` latch so `VirtualDom::drop` cancels and releases the old instance and
/// the recreated `VirtualDom` restarts it cleanly without duplicating
/// process-lifetime OS threads (such as `NotificationDispatcher`).
pub fn ensure_vdom_background_loops(client: std::sync::Arc<Client>) {
    #[cfg(feature = "native")]
    if crate::stores::ndb::get_ndb().is_some() {
        crate::stores::ndb::start_ndb_event_processor();
        start_unknown_ids_pump();
    }
    relay::health::start_monitor_sync();
    relay::start_health_poll(client);
    // The admission policy runs on SDK relay threads: keep its relay mirrors
    // in sync with the reactive relay configuration.
    crate::services::admission_policy::spawn_relay_mirror_sync();
    if *HAS_SIGNER.peek() {
        crate::stores::publish_queue::processor::start_publish_queue_processor();
    }
}

/// Check if the client has a signer attached
pub fn has_signer() -> bool {
    *HAS_SIGNER.read()
}
/// Get the current signer
pub fn get_signer() -> Option<SignerType> {
    CURRENT_SIGNER.read().clone()
}
/// Initialize client with a signer (enables publishing)
///
/// 0.45 removed runtime signer attachment; this rebuilds the client with a
/// NIP-42 authenticator built from the signer (shared database + gossip
/// store survive the rebuild).
pub async fn set_signer(signer: SignerType) -> std::result::Result<(), String> {
    // A new session: relay refusals from the previous one do not apply, and
    // auth-required refusals must wait for the SDK's NIP-42 handshake.
    crate::stores::relay::refusal::reset_for_session(true);
    log::info!("Setting signer: {}", signer.backend_name());
    get_client().ok_or("Client not initialized")?;

    // Set signer signals, load persisted per-account AUTH decisions, and sync
    // the admission policy's AUTH mirror BEFORE rebuilding the client so early
    // NIP-42 AUTH challenges during `bootstrap_relay_pool` / `connect` never
    // race a stale logged-out mirror.
    let prev_has_signer = *HAS_SIGNER.peek();
    let prev_signer = CURRENT_SIGNER.peek().clone();
    // Prefer `SIGNER_INFO` (populated immediately beforehand by
    // `set_signer_with_pubkey`) over `AUTH_STATE` (which `auth_store` writes
    // right after `set_signer` returns) so fresh logins and account switches
    // always load the incoming account's NIP-42 AUTH decisions and give
    // `BlueAuthenticator` a cached pubkey immediately.
    let cached_pubkey_hex = crate::stores::signer::SIGNER_INFO
        .peek()
        .as_ref()
        .map(|info| info.public_key.clone())
        .or_else(crate::stores::auth_store::get_pubkey);
    let cached_pk = cached_pubkey_hex
        .as_deref()
        .and_then(|hex| nostr::key::PublicKey::from_hex(hex).ok());
    let nostr_signer = signer.as_nostr_signer();
    let cached_pk = match cached_pk {
        Some(pk) => Some(pk),
        None => nostr_signer.get_public_key().await.ok(),
    };
    if let Some(pk) = cached_pk {
        crate::stores::relay::auth_coordinator::load_for_account(&pk.to_hex());
    }
    crate::stores::relay::auth_coordinator::set_auth_available(true);
    crate::services::admission_policy::refresh_relay_mirrors();

    let session_gen = crate::stores::auth_store::session_generation();
    if let Err(e) = rebuild_client(Some(crate::stores::signer::BlueAuthenticator::new(
        nostr_signer,
        cached_pk,
    )))
    .await
    {
        crate::stores::relay::auth_coordinator::set_auth_available(prev_has_signer);
        *HAS_SIGNER.write() = prev_has_signer;
        *CURRENT_SIGNER.write() = prev_signer;
        notify_readiness_gates();
        crate::services::admission_policy::refresh_relay_mirrors();
        return Err(e);
    }
    // Flip signer readiness AFTER `rebuild_client` swaps `NOSTR_CLIENT` so no
    // consumer wakes on `HAS_SIGNER` while `get_client()` still returns the old
    // unsigned client.
    *HAS_SIGNER.write() = true;
    *CURRENT_SIGNER.write() = Some(signer.clone());
    notify_readiness_gates();
    crate::services::admission_policy::refresh_relay_mirrors();
    // Relay setup (connect, NIP-65 fetch, add user relays) and pinned-notes
    // loading are handled sequentially in `run_post_login_init` — NOT here.
    spawn_forever(async move {
        crate::stores::publish_queue::load_from_storage_for_session(session_gen).await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        crate::stores::publish_queue::start_processor();
        log::info!("Publish queue loaded and processor started");
    });
    log::info!("Signer updated successfully");
    Ok(())
}
/// Switch to read-only mode (removes signer)
pub async fn set_read_only() -> std::result::Result<(), String> {
    log::info!("Switching to read-only mode");
    get_client().ok_or("Client not initialized")?;
    // Deliver the publish queue while the signer's relay pool (and persisted
    // NIP-42 DenyAlways / AllowAlways decisions) still exists: the queued
    // events are already signed, and resetting auth_coordinator BEFORE draining
    // would wipe persisted DenyAlways policies while the outgoing client still
    // has its authenticator attached. The drain is bounded; whatever remains
    // stays queued (per account) and is retried at the next login.
    let undelivered =
        crate::stores::publish_queue::drain_before_shutdown(std::time::Duration::from_secs(8)).await;
    if undelivered > 0 {
        log::warn!("{undelivered} queued events could not be delivered before sign-out");
        crate::stores::publish_queue::push_notice(
            crate::stores::publish_queue::PublishNotice::Undelivered { count: undelivered },
        );
    }
    // What the drain left is persisted for the account; none of it stays in
    // memory for the next login to merge into and publish.
    crate::stores::publish_queue::forget_in_memory();
    // Clear signer readiness AND departing account's custom indexer/blocklist
    // state BEFORE rebuilding the read-only client so Account A's kind-10086
    // indexers and kind-10006 blocklist never leak into the logged-out or
    // incoming Account B pool during `bootstrap_relay_pool`.
    *HAS_SIGNER.write() = false;
    *CURRENT_SIGNER.write() = None;
    *relay::USER_RELAYS_APPLIED.write() = false;
    *relay::nip65::INDEXER_RELAYS.write() = Vec::new();
    *relay::nip65::BLOCKED_RELAYS.write() = Vec::new();
    crate::services::admission_policy::refresh_relay_mirrors();
    notify_readiness_gates();
    rebuild_client_inner(None, true).await?;
    // Now that the rebuilt client has no authenticator, disable NIP-42 AUTH
    // handling and clear the departing account's auth/refusal state.
    crate::stores::relay::auth_coordinator::set_auth_available(false);
    crate::stores::relay::auth_coordinator::reset_for_logout();
    crate::stores::relay::refusal::reset_for_session(false);
    notify_readiness_gates();
    if let Some(client) = get_client() {
        relay::pool::reset_pool_to_defaults(&client).await;
    }
    log::info!("Switched to read-only mode");
    Ok(())
}
/// Wait for at least one relay to be ready before fetching
/// Delegates to relay::connection::ensure_relays_ready for the actual implementation.
///
/// This is needed because connect() is non-blocking and spawns background tasks.
/// Call this before any direct client.fetch_events() calls.
pub async fn ensure_relays_ready(client: &Client) {
    relay::connection::ensure_relays_ready(client).await;
}
/// Create an naddr (NIP-19) with relay hints for an addressable event
/// This includes relay hints from the user's write relays for better discoverability.
/// Delegates to relay::hints::make_naddr_with_hints
pub async fn make_naddr_with_hints(
    kind: u16,
    pubkey: &nostr::key::PublicKey,
    identifier: &str,
) -> std::result::Result<String, String> {
    let client = get_client().ok_or("Client not initialized")?;
    relay::make_naddr_with_hints(&client, kind, pubkey, identifier).await
}
/// Get display info for all connected relays (for Connections tab in settings)
///
/// This is a convenience wrapper that calls get_client() internally.
/// See [`relay::get_relay_display_info`] for the implementation.
pub async fn get_relay_display_info() -> Vec<RelayDisplayInfo> {
    let Some(client) = get_client() else {
        return vec![];
    };
    relay::get_relay_display_info(&client).await
}

/// A place or guide can open by its address immediately after signing. The
/// queue's normal pre-broadcast DB write can happen after that first lookup.
#[cfg(feature = "places")]
pub async fn cache_queued_place_event(event: &nostr::event::Event) {
    if let Some(client) = get_client()
        && let Err(err) = client.database().save_event(event).await
    {
        log::warn!("Could not cache queued place event: {err}");
    }
}

/// Process-wide test mutex serializing tests that mutate `PROXY_URL_MIRROR` or
/// `LOCAL_RELAYS_MIRROR` so parallel test threads cannot interleave proxy state.
#[cfg(test)]
pub(crate) fn proxy_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod proxy_and_gossip_tests {
    use super::*;
    use nostr::types::url::RelayUrl;

    #[test]
    fn gossip_allowed_relays_permits_ws_onion_when_onion_enabled() {
        let onion_ws =
            RelayUrl::parse("ws://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion")
                .unwrap();
        let onion_wss =
            RelayUrl::parse("wss://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion")
                .unwrap();

        let without_onion = gossip_allowed_relays(false, false);
        assert!(!without_onion.onion);
        assert!(!without_onion.local);
        assert!(!without_onion.without_tls);
        assert!(!without_onion.is_allowed(&onion_ws));
        assert!(!without_onion.is_allowed(&onion_wss));

        let with_onion = gossip_allowed_relays(true, false);
        assert!(with_onion.onion);
        assert!(!with_onion.local);
        assert!(with_onion.without_tls);
        assert!(
            with_onion.is_allowed(&onion_ws),
            "ws://*.onion must be allowed by GossipAllowedRelays when allow_onion is true"
        );
        assert!(with_onion.is_allowed(&onion_wss));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn main_pool_proxy_bypass_only_exempts_explicit_local_relays() {
        let _lock = proxy_test_lock();
        crate::services::admission_policy::seed_local_relays_for_tests(&[]);

        // Arbitrary loopback / *.localhost URLs must NOT bypass SOCKS5/Tor.
        for unconfigured in [
            "wss://127.0.0.1:8443",
            "ws://127.0.0.1:7777",
            "wss://[::1]:8443",
            "wss://localhost:8443",
            "wss://foo.localhost:8443",
            "wss://192.168.1.1:8443",
        ] {
            let parsed = RelayUrl::parse(unconfigured).unwrap();
            assert!(
                !should_bypass_proxy_for_main_pool(&parsed),
                "unconfigured {unconfigured} must not bypass proxy"
            );
        }

        // Only explicitly user-configured LOCAL_RELAYS bypass the main-pool proxy.
        crate::services::admission_policy::seed_local_relays_for_tests(&["ws://127.0.0.1:7777"]);
        assert!(should_bypass_proxy_for_main_pool(
            &RelayUrl::parse("ws://127.0.0.1:7777").unwrap()
        ));
        assert!(should_bypass_proxy_for_main_pool(
            &RelayUrl::parse("ws://127.0.0.1:7777/").unwrap()
        ));
        assert!(!should_bypass_proxy_for_main_pool(
            &RelayUrl::parse("wss://127.0.0.1:8443").unwrap()
        ));
        assert!(!should_bypass_proxy_for_main_pool(
            &RelayUrl::parse("wss://foo.localhost:7777").unwrap()
        ));

        crate::services::admission_policy::seed_local_relays_for_tests(&[]);
    }
}
