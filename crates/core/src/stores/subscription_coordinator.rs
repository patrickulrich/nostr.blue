//! Screen-scoped coalesced subscription coordinator, holder-scoped per-relay
//! EOSE cursors, and lifecycle-aware backgrounding.
//!
//! Provides:
//! - [`EventRefFinder`]: refcounted quoted/referenced `EventId`s → 150ms
//!   coalesce → local DB check → single batched relay REQ →
//!   `event_cache::ingest_event`.
//! - Holder-scoped [`RelayCursors`]: monotonic per-(holder, relay) EOSE
//!   watermarks fed by `NotificationDispatcher` and pruned against `.all()`
//!   connected relays so re-entering a screen requests `since = cursor(holder, relay)`.
//! - Lifecycle-aware backgrounding (`wait_until_coalescers_active`) that pauses
//!   non-essential screen coalescers (`PROFILE_REQUEST_QUEUE`, `INTERACTION_QUEUE`,
//!   `EVENT_REF_FINDER`) after a 30-second background grace period without
//!   double-debouncing, while keeping real-time DMs, MLS, Mostro, and
//!   notifications running.

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::event_cache::CoordinateKey;
use dioxus::prelude::*;
use nostr::event::{Event, EventId, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::types::url::RelayUrl;
use nostr::types::Timestamp;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

/// Window visibility state (true when tab/app is hidden in background).
pub static APP_IN_BACKGROUND: GlobalSignal<bool> = Signal::global(|| false);

/// Background grace period before pausing non-essential screen coalescers.
pub const BACKGROUND_PAUSE_GRACE_MS: u32 = 30_000;

static SCREEN_COALESCERS_PAUSED: AtomicBool = AtomicBool::new(false);
static VISIBILITY_GEN: AtomicU64 = AtomicU64::new(0);
static COALESCER_RESUME_NOTIFY: LazyLock<tokio::sync::Notify> =
    LazyLock::new(tokio::sync::Notify::new);

/// Returns `true` when non-essential screen coalescers are paused because the
/// app has remained hidden past [`BACKGROUND_PAUSE_GRACE_MS`].
#[cfg(test)]
pub fn screen_coalescers_paused() -> bool {
    SCREEN_COALESCERS_PAUSED.load(Ordering::Acquire)
}

/// Wait until screen coalescers are active (returns immediately if foregrounded
/// or still within the 30-second grace period). Arms `notified()` BEFORE
/// checking `SCREEN_COALESCERS_PAUSED` to eliminate lost-wakeup races.
pub async fn wait_until_coalescers_active() {
    loop {
        let notified = COALESCER_RESUME_NOTIFY.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !SCREEN_COALESCERS_PAUSED.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

/// Apply an OS/browser visibility transition (`hidden = true` on background,
/// `hidden = false` on foreground). When backgrounded, non-essential screen
/// coalescers pause after [`BACKGROUND_PAUSE_GRACE_MS`]; returning to
/// foreground cancels any pending pause and resumes coalescers immediately.
pub fn set_app_visibility(hidden: bool) {
    let generation = VISIBILITY_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if dioxus::core::Runtime::try_current().is_some() && *APP_IN_BACKGROUND.peek() != hidden {
        *APP_IN_BACKGROUND.write() = hidden;
    }
    if !hidden {
        if SCREEN_COALESCERS_PAUSED.swap(false, Ordering::SeqCst) {
            log::info!("subscription_coordinator: foregrounded, resuming screen coalescers");
        }
        COALESCER_RESUME_NOTIFY.notify_waiters();
        return;
    }
    if dioxus::core::Runtime::try_current().is_some() {
        dioxus::core::spawn_forever(async move {
            crate::platform::timer::sleep_ms(BACKGROUND_PAUSE_GRACE_MS).await;
            if VISIBILITY_GEN.load(Ordering::SeqCst) == generation {
                SCREEN_COALESCERS_PAUSED.store(true, Ordering::SeqCst);
                log::info!(
                    "subscription_coordinator: backgrounded >30s, pausing non-essential screen coalescers"
                );
            }
        });
    }
}

/// Generic refcounted coalescing set: multiple components acquiring the same
/// key share one refcount entry and trigger a single coalesced drain.
pub struct RefCountedCoalescer<K: Eq + Hash + Clone> {
    refs: Mutex<HashMap<K, usize>>,
    pending: Mutex<HashSet<K>>,
    notify: tokio::sync::Notify,
    max_batch: usize,
}

impl<K: Eq + Hash + Clone> RefCountedCoalescer<K> {
    pub fn new(max_batch: usize) -> Self {
        Self {
            refs: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashSet::new()),
            notify: tokio::sync::Notify::new(),
            max_batch: max_batch.max(1),
        }
    }

    /// Increment refcount for `key`. If newly active (0 → 1), queues `key` for
    /// the next coalesced batch and wakes the runner.
    pub fn acquire(&self, key: K) -> bool {
        let newly_active = {
            let mut refs = self.refs.lock().unwrap_or_else(|e| e.into_inner());
            let count = refs.entry(key.clone()).or_insert(0);
            *count += 1;
            *count == 1
        };
        if newly_active {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.insert(key) {
                drop(pending);
                self.notify.notify_one();
            }
        }
        newly_active
    }

    /// Decrement refcount for `key`; drops from active & pending sets at 0.
    pub fn release(&self, key: &K) -> bool {
        let removed = {
            let mut refs = self.refs.lock().unwrap_or_else(|e| e.into_inner());
            match refs.get_mut(key) {
                Some(count) if *count > 1 => {
                    *count -= 1;
                    false
                }
                Some(_) => {
                    refs.remove(key);
                    true
                }
                None => false,
            }
        };
        if removed {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(key);
        }
        removed
    }

    /// Drain up to `max_batch` pending keys (re-notifying if more remain).
    pub fn drain_batch(&self) -> Vec<K> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.is_empty() {
            return Vec::new();
        }
        let batch: Vec<K> = pending.iter().take(self.max_batch).cloned().collect();
        for k in &batch {
            pending.remove(k);
        }
        let has_more = !pending.is_empty();
        drop(pending);
        if has_more {
            self.notify.notify_one();
        }
        batch
    }

    /// Await the next pending batch notification.
    pub async fn notified(&self) {
        self.notify.notified().await;
    }

    /// Snapshot all currently active refcounted keys.
    pub fn active_keys(&self) -> Vec<K> {
        self.refs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// Number of currently active refcounted keys.
    #[cfg(test)]
    pub fn active_count(&self) -> usize {
        self.refs.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Clear all active and pending keys (called on account logout/reset).
    pub fn clear(&self) {
        self.refs.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

const MAX_REF_HINT_ENTRIES: usize = 512;

/// Shared refcounted coalescer for quoted/referenced events (`EventId`),
/// chunked at 100 sorted IDs per relay REQ.
pub static EVENT_REF_FINDER: LazyLock<RefCountedCoalescer<EventId>> =
    LazyLock::new(|| RefCountedCoalescer::new(100));

type EventRefHint = (Option<PublicKey>, Vec<String>);

static EVENT_REF_HINTS: LazyLock<Mutex<HashMap<EventId, EventRefHint>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Shared refcounted coalescer for referenced coordinates (`naddr1` /
/// [`CoordinateKey`]), grouped by `(kind, pubkey)` and chunked at 100 `#d`
/// identifiers per relay REQ into `event_cache::ADDRESSABLES`.
pub static COORD_REF_FINDER: LazyLock<RefCountedCoalescer<CoordinateKey>> =
    LazyLock::new(|| RefCountedCoalescer::new(100));

static COORD_REF_HINTS: LazyLock<Mutex<HashMap<CoordinateKey, Vec<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Acquire a referenced event ID with optional author and relay hints from
/// `nevent1` or NIP-10/NIP-18 tags.
pub fn acquire_event_ref_with_hints(
    event_id: EventId,
    author_hint: Option<PublicKey>,
    relay_hints: Vec<String>,
) {
    if !relay_hints.is_empty() {
        crate::stores::relay::hint_index::record_event_hints(&event_id, &relay_hints);
    }
    if author_hint.is_some() || !relay_hints.is_empty() {
        let mut map = EVENT_REF_HINTS.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_REF_HINT_ENTRIES
            && !map.contains_key(&event_id)
            && let Some(evict) = map.keys().next().copied()
        {
            map.remove(&evict);
        }
        let entry = map.entry(event_id).or_insert((None, Vec::new()));
        if entry.0.is_none() {
            entry.0 = author_hint;
        }
        for url in relay_hints {
            if entry.1.len() < 5 && !entry.1.contains(&url) {
                entry.1.push(url);
            }
        }
    }
    EVENT_REF_FINDER.acquire(event_id);
}

/// Release a referenced event ID.
pub fn release_event_ref(event_id: &EventId) {
    if EVENT_REF_FINDER.release(event_id) {
        EVENT_REF_HINTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(event_id);
    }
}

/// Acquire a referenced addressable coordinate (`naddr1`) for coalesced lookup
/// into `event_cache::ADDRESSABLES`.
pub fn acquire_coord_ref(key: CoordinateKey, relay_hints: Vec<String>) {
    if !relay_hints.is_empty() {
        let coord_str = format!("{}:{}:{}", key.kind, key.pubkey.to_hex(), key.identifier);
        crate::stores::relay::hint_index::record_coordinate_hints(&coord_str, &relay_hints);
        let mut map = COORD_REF_HINTS.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_REF_HINT_ENTRIES
            && !map.contains_key(&key)
            && let Some(evict) = map.keys().next().cloned()
        {
            map.remove(&evict);
        }
        let entry = map.entry(key.clone()).or_default();
        for url in relay_hints {
            if entry.len() < 5 && !entry.contains(&url) {
                entry.push(url);
            }
        }
    }
    COORD_REF_FINDER.acquire(key);
}

/// Release a referenced addressable coordinate.
pub fn release_coord_ref(key: &CoordinateKey) {
    if COORD_REF_FINDER.release(key) {
        COORD_REF_HINTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

/// Run the coalescer loop for [`EVENT_REF_FINDER`] (150ms coalesce window).
/// Checks `event_cache::NOTES` first, then the local SDK database, and finally
/// issues ONE batched relay REQ (routed via `hint_index`, explicit `nevent`
/// relay hints, author outbox, and connected pool) for any remaining missing IDs.
pub async fn run_event_ref_finder_loop() {
    loop {
        EVENT_REF_FINDER.notified().await;
        wait_until_coalescers_active().await;
        crate::platform::timer::sleep_ms(150).await;
        let batch = EVENT_REF_FINDER.drain_batch();
        if batch.is_empty() {
            continue;
        }
        let mut missing: Vec<EventId> = batch
            .into_iter()
            .filter(|id| crate::stores::event_cache::peek_note(id).is_none())
            .collect();
        if missing.is_empty() {
            continue;
        }
        missing.sort();
        missing.dedup();
        // Local-DB-first: resolve already-persisted quoted notes instantaneously
        // without touching the network.
        let Some(client) = crate::stores::nostr_client::get_client() else {
            continue;
        };
        let db_filter = Filter::new().ids(missing.clone());
        if let Ok(db_events) = client.database().query(db_filter).await {
            let mut found_in_db: HashSet<EventId> = HashSet::with_capacity(db_events.len());
            for event in &db_events {
                crate::stores::event_cache::ingest_event(event);
                found_in_db.insert(event.id);
            }
            if !found_in_db.is_empty() {
                missing.retain(|id| !found_in_db.contains(id));
            }
        }
        if missing.is_empty() {
            continue;
        }

        // Gather relay hints + author outbox targets for this missing batch.
        let mut hint_urls: Vec<String> = Vec::new();
        let mut author_hints: Vec<PublicKey> = Vec::new();
        {
            let hints_map = EVENT_REF_HINTS.lock().unwrap_or_else(|e| e.into_inner());
            for id in &missing {
                if let Some((author, relays)) = hints_map.get(id) {
                    if let Some(pk) = author
                        && !author_hints.contains(pk)
                    {
                        author_hints.push(*pk);
                    }
                    for url in relays {
                        let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(url);
                        if crate::stores::relay::coverage::is_connectable_relay_url(&upgraded)
                            && !hint_urls.contains(&upgraded)
                            && hint_urls.len() < 8
                        {
                            hint_urls.push(upgraded);
                        }
                    }
                }
                for url in crate::stores::relay::hint_index::hints_for_event(id) {
                    let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(&url);
                    if crate::stores::relay::coverage::is_connectable_relay_url(&upgraded)
                        && !hint_urls.contains(&upgraded)
                        && hint_urls.len() < 8
                    {
                        hint_urls.push(upgraded);
                    }
                }
            }
        }

        let filter = Filter::new().ids(missing.clone());
        let mut target_urls: HashSet<RelayUrl> =
            crate::stores::nostr_client::connected_read_relay_urls(&client, "event_ref_finder")
                .await
                .into_iter()
                .collect();

        if !author_hints.is_empty() {
            let outbox = crate::stores::relay::coverage::plan_and_connect_outbox_relays(
                &client,
                &author_hints,
                false,
            )
            .await;
            for (url, _) in outbox.relay_authors {
                target_urls.insert(url);
            }
        }

        let ephemeral = if !hint_urls.is_empty() {
            let guard = crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
                &client, &hint_urls,
            )
            .await;
            for url_str in &guard.connected {
                if let Ok(url) = RelayUrl::parse(url_str) {
                    target_urls.insert(url);
                }
            }
            Some(guard)
        } else {
            None
        };

        let fetch_target = if !target_urls.is_empty() {
            let targets: Vec<_> = target_urls
                .into_iter()
                .map(|url| (url, vec![filter.clone()]))
                .collect();
            crate::stores::nostr_client::FetchTarget::Targeted(targets)
        } else {
            crate::stores::nostr_client::FetchTarget::Auto(vec![filter])
        };

        if let Ok(events) = crate::stores::nostr_client::fetch_with_client(
            &client,
            fetch_target,
            crate::stores::nostr_client::FetchProfile::Ui,
        )
        .await
        {
            for event in &events {
                crate::stores::event_cache::ingest_event(event);
            }
        }
        drop(ephemeral);
    }
}

/// Group missing coordinates by `(kind, pubkey)` into chunked NIP-01 filters
/// (at most 100 `#d` identifiers per filter).
pub fn build_coord_batch_filters(coords: &[CoordinateKey]) -> Vec<Filter> {
    let mut grouped: BTreeMap<(u16, PublicKey), Vec<String>> = BTreeMap::new();
    for key in coords {
        let entry = grouped.entry((key.kind, key.pubkey)).or_default();
        if !entry.contains(&key.identifier) {
            entry.push(key.identifier.clone());
        }
    }
    let mut filters = Vec::new();
    for ((kind, pubkey), mut identifiers) in grouped {
        identifiers.sort();
        let k = Kind::from(kind);
        if k.is_replaceable() {
            filters.push(Filter::new().kind(k).author(pubkey).limit(1));
        } else {
            for chunk in identifiers.chunks(100) {
                filters.push(
                    Filter::new()
                        .kind(k)
                        .author(pubkey)
                        .identifiers(chunk.iter().cloned()),
                );
            }
        }
    }
    filters
}

/// Run the coalescer loop for [`COORD_REF_FINDER`] (150ms coalesce window).
/// Checks `event_cache::ADDRESSABLES`, queries local SDK DB first, then issues
/// ONE batched relay REQ across connected + hinted + author-outbox relays.
pub async fn run_coord_ref_finder_loop() {
    loop {
        COORD_REF_FINDER.notified().await;
        wait_until_coalescers_active().await;
        crate::platform::timer::sleep_ms(150).await;
        let batch = COORD_REF_FINDER.drain_batch();
        if batch.is_empty() {
            continue;
        }
        let mut missing: Vec<CoordinateKey> = batch
            .into_iter()
            .filter(|k| crate::stores::event_cache::peek_addressable(k).is_none())
            .collect();
        if missing.is_empty() {
            continue;
        }
        let Some(client) = crate::stores::nostr_client::get_client() else {
            continue;
        };

        // Local-DB-first check.
        let db_filters = build_coord_batch_filters(&missing);
        let mut found_in_db: HashSet<CoordinateKey> = HashSet::new();
        for f in db_filters {
            if let Ok(db_events) = client.database().query(f).await {
                for ev in &db_events {
                    crate::stores::event_cache::ingest_event(ev);
                    if let Some(ck) = CoordinateKey::from_event(ev) {
                        found_in_db.insert(ck);
                    }
                }
            }
        }
        if !found_in_db.is_empty() {
            missing.retain(|k| !found_in_db.contains(k));
        }
        if missing.is_empty() {
            continue;
        }

        let mut hint_urls: Vec<String> = Vec::new();
        let mut authors: Vec<PublicKey> = Vec::new();
        {
            let hints_map = COORD_REF_HINTS.lock().unwrap_or_else(|e| e.into_inner());
            for key in &missing {
                if !authors.contains(&key.pubkey) {
                    authors.push(key.pubkey);
                }
                if let Some(relays) = hints_map.get(key) {
                    for url in relays {
                        let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(url);
                        if crate::stores::relay::coverage::is_connectable_relay_url(&upgraded)
                            && !hint_urls.contains(&upgraded)
                            && hint_urls.len() < 8
                        {
                            hint_urls.push(upgraded);
                        }
                    }
                }
                let coord_str = format!("{}:{}:{}", key.kind, key.pubkey.to_hex(), key.identifier);
                for url in crate::stores::relay::hint_index::hints_for_coordinate(&coord_str) {
                    let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(&url);
                    if crate::stores::relay::coverage::is_connectable_relay_url(&upgraded)
                        && !hint_urls.contains(&upgraded)
                        && hint_urls.len() < 8
                    {
                        hint_urls.push(upgraded);
                    }
                }
            }
        }

        let filters = build_coord_batch_filters(&missing);
        if filters.is_empty() {
            continue;
        }
        let mut target_urls: HashSet<RelayUrl> =
            crate::stores::nostr_client::connected_read_relay_urls(&client, "coord_ref_finder")
                .await
                .into_iter()
                .collect();
        if missing.iter().any(|k| k.kind == 30311)
            && let Some(livelier_url) =
                crate::stores::relay::specialty::ensure_livestream_relays_connected(&client).await
            && let Ok(parsed) = RelayUrl::parse(&livelier_url)
        {
            target_urls.insert(parsed);
        }
        if !authors.is_empty() {
            let outbox = crate::stores::relay::coverage::plan_and_connect_outbox_relays(
                &client, &authors, false,
            )
            .await;
            for (url, _) in outbox.relay_authors {
                target_urls.insert(url);
            }
        }
        let ephemeral = if !hint_urls.is_empty() {
            let guard = crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
                &client, &hint_urls,
            )
            .await;
            for url_str in &guard.connected {
                if let Ok(url) = RelayUrl::parse(url_str) {
                    target_urls.insert(url);
                }
            }
            Some(guard)
        } else {
            None
        };

        let fetch_target = if !target_urls.is_empty() {
            let targets: Vec<_> = target_urls
                .into_iter()
                .map(|url| (url, filters.clone()))
                .collect();
            crate::stores::nostr_client::FetchTarget::Targeted(targets)
        } else {
            crate::stores::nostr_client::FetchTarget::Auto(filters)
        };

        if let Ok(events) = crate::stores::nostr_client::fetch_with_client(
            &client,
            fetch_target,
            crate::stores::nostr_client::FetchProfile::Ui,
        )
        .await
        {
            for ev in &events {
                crate::stores::event_cache::ingest_event(ev);
            }
        }
        drop(ephemeral);
    }
}

// ─── Coalesced NIP-88 Poll Votes Registry & Live Stream ─────────────────────

const POLL_VOTES_CAP: usize = 512;

/// O(1) per-poll reactive table of deduplicated NIP-88 (`kind: 1018`) vote events.
pub static POLL_VOTES_REGISTRY: GlobalEntityStore<EventId, Vec<Event>> =
    Global::new(|| EntityMap::new(POLL_VOTES_CAP));

/// Tracks whether the initial coalesced fetch has settled for each poll ID so
/// 0-vote polls transition out of their loading skeleton cleanly.
pub static POLL_VOTES_LOADED: GlobalEntityStore<EventId, bool> =
    Global::new(|| EntityMap::new(POLL_VOTES_CAP));

/// Refcounted coalescer for mounted `PollCard` vote lookups.
pub static POLL_VOTES_COALESCER: LazyLock<RefCountedCoalescer<EventId>> =
    LazyLock::new(|| RefCountedCoalescer::new(50));

#[derive(Clone, Debug, Default)]
struct PollVoteMeta {
    ends_at: Option<Timestamp>,
    relays: Vec<String>,
}

static POLL_VOTES_META: LazyLock<Mutex<HashMap<EventId, PollVoteMeta>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static POLL_LIVE_NOTIFY: LazyLock<tokio::sync::Notify> =
    LazyLock::new(tokio::sync::Notify::new);

/// NIP-88 vote deduplication: one winning vote per voter pubkey (newest
/// `created_at` wins; lowest `EventId` breaks exact-second ties).
pub fn deduplicate_poll_votes(events: Vec<Event>) -> Vec<Event> {
    let mut map: HashMap<PublicKey, Event> = HashMap::new();
    for event in events {
        match map.entry(event.pubkey) {
            Entry::Vacant(v) => {
                v.insert(event);
            }
            Entry::Occupied(mut o) => {
                if event.created_at > o.get().created_at
                    || (event.created_at == o.get().created_at && event.id < o.get().id)
                {
                    o.insert(event);
                }
            }
        }
    }
    map.into_values().collect()
}

/// Extract referenced poll event IDs (`#e` tags) from a NIP-88 vote event.
fn poll_vote_target_ids(event: &Event) -> Vec<EventId> {
    let mut ids = Vec::new();
    for tag in event.tags.iter() {
        if tag.kind() == "e"
            && let Some(raw) = tag.content()
            && let Ok(eid) = EventId::from_hex(raw)
            && !ids.contains(&eid)
        {
            ids.push(eid);
        }
    }
    ids
}

/// Register a mounted poll for coalesced initial vote loading and shared live
/// `kind: 1018` vote streaming.
pub fn acquire_poll_votes(poll_id: EventId, ends_at: Option<Timestamp>, relays: Vec<String>) {
    let bounded_relays: Vec<String> = relays
        .into_iter()
        .map(|r| crate::utils::relay::upgrade_to_secure_relay_url(&r))
        .filter(|u| crate::stores::relay::coverage::is_connectable_relay_url(u))
        .take(5)
        .collect();
    {
        let mut meta = POLL_VOTES_META.lock().unwrap_or_else(|e| e.into_inner());
        meta.insert(
            poll_id,
            PollVoteMeta {
                ends_at,
                relays: bounded_relays,
            },
        );
    }
    if POLL_VOTES_COALESCER.acquire(poll_id) {
        POLL_LIVE_NOTIFY.notify_one();
    }
}

/// Release a mounted poll from the coalesced vote registry.
pub fn release_poll_votes(poll_id: &EventId) {
    if POLL_VOTES_COALESCER.release(poll_id) {
        POLL_VOTES_META
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(poll_id);
        POLL_LIVE_NOTIFY.notify_one();
    }
}

/// Force a re-fetch of votes for `poll_id` (e.g. immediately after publishing a
/// vote when the local event isn't already constructed).
pub fn refresh_poll_votes(poll_id: EventId) {
    let mut pending = POLL_VOTES_COALESCER
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if pending.insert(poll_id) {
        drop(pending);
        POLL_VOTES_COALESCER.notify.notify_one();
    }
}

/// O(1) reactive lookup of deduplicated NIP-88 votes for `poll_id`.
pub fn get_poll_votes_tracked(poll_id: &EventId) -> Option<Vec<Event>> {
    POLL_VOTES_REGISTRY.resolve().get_tracked(poll_id)
}

/// O(1) reactive lookup of whether `poll_id`'s initial coalesced vote fetch has
/// completed.
pub fn is_poll_votes_loaded_tracked(poll_id: &EventId) -> bool {
    POLL_VOTES_LOADED
        .resolve()
        .get_tracked(poll_id)
        .unwrap_or(false)
}

/// Merge a single newly arrived or optimistically published NIP-88 vote event
/// into [`POLL_VOTES_REGISTRY`], enforcing `ends_at` and per-voter dedup.
pub fn ingest_poll_vote_event(poll_id: EventId, event: Event) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let ends_at = POLL_VOTES_META
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&poll_id)
        .and_then(|m| m.ends_at);
    if let Some(until) = ends_at
        && event.created_at > until
    {
        return;
    }
    let store = POLL_VOTES_REGISTRY.resolve();
    let mut current = store.peek_entry(&poll_id).unwrap_or_default();
    if current.iter().any(|e| e.id == event.id) {
        return;
    }
    current.push(event);
    let deduped = deduplicate_poll_votes(current);
    store.insert_entry(poll_id, deduped);
}

fn merge_poll_votes_batch(
    batch: &[EventId],
    events: Vec<Event>,
    mark_loaded: bool,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let batch_set: HashSet<EventId> = batch.iter().copied().collect();
    let ends_map: HashMap<EventId, Option<Timestamp>> = {
        let meta = POLL_VOTES_META.lock().unwrap_or_else(|e| e.into_inner());
        batch
            .iter()
            .map(|id| (*id, meta.get(id).and_then(|m| m.ends_at)))
            .collect()
    };
    let mut grouped: HashMap<EventId, Vec<Event>> = HashMap::new();
    for ev in events {
        if ev.kind != Kind::PollResponse {
            continue;
        }
        for target_id in poll_vote_target_ids(&ev) {
            if !batch_set.contains(&target_id) {
                continue;
            }
            if let Some(Some(until)) = ends_map.get(&target_id)
                && ev.created_at > *until
            {
                continue;
            }
            grouped.entry(target_id).or_default().push(ev.clone());
        }
    }

    let votes_store = POLL_VOTES_REGISTRY.resolve();
    let loaded_store = POLL_VOTES_LOADED.resolve();
    for poll_id in batch {
        if let Some(new_votes) = grouped.remove(poll_id) {
            let mut merged = votes_store.peek_entry(poll_id).unwrap_or_default();
            merged.extend(new_votes);
            let deduped = deduplicate_poll_votes(merged);
            votes_store.insert_entry(*poll_id, deduped);
        }
        if mark_loaded {
            loaded_store.insert_entry(*poll_id, true);
        }
    }
}

/// Coalescer loop for [`POLL_VOTES_COALESCER`] (150ms debounce).
/// Resolves DB votes immediately, then issues ONE batched `#e` Kind 1018 REQ
/// via `sub_assembler::coalesce_event_tag_filters` across connected READ and
/// poll-declared relays (bounded & guarded).
pub async fn run_poll_votes_coalescer_loop() {
    loop {
        POLL_VOTES_COALESCER.notified().await;
        wait_until_coalescers_active().await;
        crate::platform::timer::sleep_ms(150).await;
        let batch = POLL_VOTES_COALESCER.drain_batch();
        if batch.is_empty() {
            continue;
        }
        let Some(client) = crate::stores::nostr_client::get_client() else {
            continue;
        };

        // 1. Instant local SDK DB paint for all polls in the batch.
        let db_filter = Filter::new().kind(Kind::PollResponse).events(batch.clone());
        if let Ok(db_events) = client.database().query(db_filter).await {
            let db_vec: Vec<Event> = db_events.into_iter().collect();
            if !db_vec.is_empty() {
                merge_poll_votes_batch(&batch, db_vec, false);
            }
        }

        // 2. Collect bounded poll relays + connected READ relays for ONE batched REQ.
        let mut poll_relay_urls: Vec<String> = Vec::new();
        let mut per_poll_relays: HashMap<EventId, Vec<RelayUrl>> = HashMap::new();
        {
            let meta = POLL_VOTES_META.lock().unwrap_or_else(|e| e.into_inner());
            for poll_id in &batch {
                if let Some(m) = meta.get(poll_id) {
                    let mut urls = Vec::new();
                    for u in &m.relays {
                        if let Ok(parsed) = RelayUrl::parse(u) {
                            urls.push(parsed);
                        }
                        if poll_relay_urls.len() < 8 && !poll_relay_urls.contains(u) {
                            poll_relay_urls.push(u.clone());
                        }
                    }
                    if !urls.is_empty() {
                        per_poll_relays.insert(*poll_id, urls);
                    }
                }
            }
        }

        let read_relays =
            crate::stores::nostr_client::connected_read_relay_urls(&client, "poll_votes").await;
        let ephemeral = if !poll_relay_urls.is_empty() {
            Some(
                crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
                    &client,
                    &poll_relay_urls,
                )
                .await,
            )
        } else {
            None
        };
        let connected_ephemeral: HashSet<RelayUrl> = ephemeral
            .as_ref()
            .map(|g| {
                g.connected
                    .iter()
                    .filter_map(|u| RelayUrl::parse(u).ok())
                    .collect()
            })
            .unwrap_or_default();

        let shape = crate::stores::sub_assembler::CoalesceShape::from_kinds(
            vec![Kind::PollResponse.as_u16()],
            Some(500),
        );
        let mut requests: Vec<(RelayUrl, crate::stores::sub_assembler::CoalesceShape, EventId)> =
            Vec::new();
        for poll_id in &batch {
            let mut targets_for_poll: Vec<RelayUrl> = Vec::new();
            if let Some(declared) = per_poll_relays.get(poll_id) {
                for url in declared {
                    if connected_ephemeral.contains(url) || read_relays.contains(url) {
                        targets_for_poll.push(url.clone());
                    }
                }
            }
            if targets_for_poll.is_empty() {
                targets_for_poll.extend(read_relays.iter().cloned());
            }
            for url in targets_for_poll {
                requests.push((url, shape.clone(), *poll_id));
            }
        }

        let mut targeted_relays: Vec<RelayUrl> = Vec::new();
        let fetch_target = if !requests.is_empty() {
            let targets = crate::stores::sub_assembler::coalesce_event_tag_filters(
                "polls:votes",
                requests,
                None,
            );
            if !targets.is_empty() {
                targeted_relays = targets.iter().map(|(u, _)| u.clone()).collect();
                crate::stores::nostr_client::FetchTarget::Targeted(targets)
            } else {
                crate::stores::nostr_client::FetchTarget::Auto(vec![
                    Filter::new().kind(Kind::PollResponse).events(batch.clone()),
                ])
            }
        } else {
            crate::stores::nostr_client::FetchTarget::Auto(vec![
                Filter::new().kind(Kind::PollResponse).events(batch.clone()),
            ])
        };

        let fetch_started_at = crate::platform::timestamp::now_secs();
        let fetched = match crate::stores::nostr_client::fetch_with_client(
            &client,
            fetch_target,
            crate::stores::nostr_client::FetchProfile::Std,
        )
        .await
        {
            Ok(events) => {
                if !targeted_relays.is_empty() {
                    let all_relays = client.relays().all().await;
                    for relay_url in &targeted_relays {
                        if all_relays
                            .get(relay_url)
                            .is_some_and(|r| r.status().is_connected())
                        {
                            record_holder_eose("polls:votes", relay_url.clone(), fetch_started_at);
                        } else {
                            crate::stores::sub_assembler::discard_pending_backfill(
                                "polls:votes",
                                relay_url,
                            );
                        }
                    }
                }
                events
            }
            Err(_) => {
                for relay_url in &targeted_relays {
                    crate::stores::sub_assembler::discard_pending_backfill(
                        "polls:votes",
                        relay_url,
                    );
                }
                Vec::new()
            }
        };
        drop(ephemeral);

        merge_poll_votes_batch(&batch, fetched, true);
    }
}

/// Shared single-REQ live vote subscription loop for all mounted `PollCard`s.
/// Replaces N per-card live `use_relay_subscription` REQs with ONE coalesced
/// `NotificationDispatcher`-routed `Kind::PollResponse` subscription.
pub async fn run_poll_votes_live_loop() {
    let mut active_guard: Option<crate::stores::subscription_manager::SpawnedSubscription> = None;
    let mut retained_relays: Vec<String> = Vec::new();
    let mut last_signature: (Vec<EventId>, Vec<String>, u64) = (Vec::new(), Vec::new(), 0);
    let mut observed_client_gen = crate::stores::nostr_client::client_generation();

    loop {
        {
            let poll_notify = POLL_LIVE_NOTIFY.notified();
            let client_rebuilt =
                crate::stores::nostr_client::wait_for_client_rebuild_signal(observed_client_gen);
            tokio::select! {
                _ = poll_notify => {}
                _ = client_rebuilt => {
                    log::debug!("polls:live waking on CLIENT_REBUILT");
                }
            }
        }
        wait_until_coalescers_active().await;
        crate::platform::timer::sleep_ms(200).await;

        let mut active_ids = POLL_VOTES_COALESCER.active_keys();
        active_ids.sort();
        let mut poll_relays: Vec<String> = {
            let meta = POLL_VOTES_META.lock().unwrap_or_else(|e| e.into_inner());
            let mut set = HashSet::new();
            for id in &active_ids {
                if let Some(m) = meta.get(id) {
                    for u in &m.relays {
                        if set.len() < 8 {
                            set.insert(u.clone());
                        }
                    }
                }
            }
            set.into_iter().collect()
        };
        poll_relays.sort();

        // E11: Include `client_gen` + `session_gen` in the dedup signature so
        // client rebuilds always re-arm `polls:live` on the new pool.
        let (client_gen, maybe_client) = crate::stores::nostr_client::get_client_with_generation();
        observed_client_gen = client_gen;
        let session_gen = crate::stores::auth_store::session_generation();
        let sig_gen = client_gen.wrapping_mul(31).wrapping_add(session_gen);
        let signature = (active_ids.clone(), poll_relays.clone(), sig_gen);
        if signature == last_signature {
            continue;
        }

        // Tear down prior live subscription and release prior poll relays.
        if let Some(prev) = active_guard.take() {
            prev.shutdown().await;
        }
        if !retained_relays.is_empty() {
            let to_release = std::mem::take(&mut retained_relays);
            crate::stores::relay::room_relays::release_view_relays(&to_release);
            if let Some(client) = crate::stores::nostr_client::get_client() {
                crate::stores::relay::room_relays::cleanup_room_relays(&client, &to_release).await;
            }
        }
        last_signature = signature;

        if active_ids.is_empty() {
            continue;
        }
        let Some(client) = maybe_client else {
            last_signature = (Vec::new(), Vec::new(), 0);
            continue;
        };

        // Retain any declared poll relays via refcounted room_relays.
        let mut target_urls: HashSet<RelayUrl> =
            crate::stores::nostr_client::connected_read_relay_urls(&client, "polls_live")
                .await
                .into_iter()
                .collect();
        if !poll_relays.is_empty() {
            let membership =
                crate::stores::relay::room_relays::ensure_room_relays(&client, &poll_relays).await;
            crate::stores::relay::room_relays::retain_view_relays(&membership.newly_added);
            retained_relays = membership.newly_added;
            for u in &poll_relays {
                if let Ok(url) = RelayUrl::parse(u) {
                    target_urls.insert(url);
                }
            }
        }

        let live_filter = Filter::new()
            .kind(Kind::PollResponse)
            .events(active_ids.clone())
            .since(Timestamp::from_secs(
                crate::platform::timestamp::now_secs().saturating_sub(60),
            ));
        let sub_target = if !target_urls.is_empty() {
            let targets: Vec<_> = target_urls
                .into_iter()
                .map(|u| (u, vec![live_filter.clone()]))
                .collect();
            crate::stores::subscription_manager::SubTarget::Targeted(targets)
        } else {
            crate::stores::subscription_manager::SubTarget::Auto(live_filter)
        };

        let active_set: HashSet<EventId> = active_ids.into_iter().collect();
        match crate::stores::subscription_manager::spawn_subscription_with_holder(
            client,
            sub_target,
            None,
            "polls:live".to_string(),
            crate::stores::subscription_manager::stale_check(|| false),
            crate::stores::subscription_manager::on_event(move |ev: &Event| {
                if ev.kind != Kind::PollResponse {
                    return;
                }
                for target_id in poll_vote_target_ids(ev) {
                    if active_set.contains(&target_id) {
                        ingest_poll_vote_event(target_id, ev.clone());
                    }
                }
            }),
        )
        .await
        {
            Ok(guard) => {
                active_guard = Some(guard);
            }
            Err(e) => {
                log::debug!("polls:live coalesced subscription failed: {e}");
                last_signature = (Vec::new(), Vec::new(), 0);
            }
        }
    }
}

const MAX_CURSOR_HOLDERS: usize = 64;
const MAX_RELAYS_PER_HOLDER: usize = 64;

/// Holder-scoped per-relay EOSE cursors (`holder_id -> relay_url -> eose_secs`).
///
/// Tracks monotonic timestamps per screen holder (e.g. `"home:following"`,
/// `"dm:<partner>"`, `"group:<id>"`) so re-entering a screen asks each relay
/// only for `since = cursor(holder, relay)`. Disconnected relays are pruned so
/// dead relays never pin `since` to an old timestamp.
#[derive(Clone, Debug, Default)]
pub struct RelayCursors {
    holders: HashMap<String, HashMap<RelayUrl, u64>>,
}

impl RelayCursors {
    /// Record a monotonic EOSE timestamp for `(holder_id, relay_url)`.
    pub fn record_eose(&mut self, holder_id: &str, relay_url: RelayUrl, ts_secs: u64) {
        if !self.holders.contains_key(holder_id)
            && self.holders.len() >= MAX_CURSOR_HOLDERS
            && let Some(evict_key) = self
                .holders
                .iter()
                .min_by_key(|(_, relays)| relays.values().copied().max().unwrap_or(0))
                .map(|(k, _)| k.clone())
        {
            self.holders.remove(&evict_key);
        }
        let relays = self.holders.entry(holder_id.to_string()).or_default();
        if !relays.contains_key(&relay_url) && relays.len() >= MAX_RELAYS_PER_HOLDER
            && let Some(oldest_url) = relays
                .iter()
                .min_by_key(|(_, ts)| **ts)
                .map(|(u, _)| u.clone())
            {
                relays.remove(&oldest_url);
            }
        let entry = relays.entry(relay_url).or_insert(0);
        if ts_secs > *entry {
            *entry = ts_secs;
        }
    }

    /// Return the last recorded EOSE timestamp for `(holder_id, relay_url)`.
    pub fn cursor_for(&self, holder_id: &str, relay_url: &RelayUrl) -> Option<u64> {
        self.holders
            .get(holder_id)
            .and_then(|m| m.get(relay_url).copied())
    }

    /// Return the minimum EOSE timestamp across `target_relays` for `holder_id`
    /// (useful for a shared `since` filter). Returns `None` if `target_relays`
    /// is empty OR if ANY target relay does not yet have a recorded EOSE cursor
    /// for `holder_id` — preventing a newly added/reconnected relay from being
    /// starved of backlog by other relays' newer cursors.
    pub fn min_since_for_connected(
        &self,
        holder_id: &str,
        target_relays: &HashSet<RelayUrl>,
    ) -> Option<u64> {
        if target_relays.is_empty() {
            return None;
        }
        let relays = self.holders.get(holder_id)?;
        let mut min_ts: Option<u64> = None;
        for url in target_relays {
            let ts = *relays.get(url)?;
            min_ts = Some(match min_ts {
                Some(cur) => cur.min(ts),
                None => ts,
            });
        }
        min_ts
    }

    /// Remove cursors for any relay not present in `connected`.
    pub fn prune_disconnected(&mut self, connected: &HashSet<RelayUrl>) {
        self.holders.retain(|_, relays| {
            relays.retain(|url, _| connected.contains(url));
            !relays.is_empty()
        });
    }

    /// Clear every holder's cursors.
    pub fn clear_all(&mut self) {
        self.holders.clear();
    }
}

static RELAY_CURSORS: LazyLock<Mutex<RelayCursors>> =
    LazyLock::new(|| Mutex::new(RelayCursors::default()));

/// Maps active `SubscriptionId`s to logical holder IDs (e.g. `"home:following"`,
/// `"dms"`, `"notifications"`) so `EoseTracker::record_eose` (fed by the single
/// `NotificationDispatcher` funnel) automatically advances holder-scoped
/// [`RelayCursors`] without duplicate listeners.
static SUB_ID_TO_HOLDER: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Associate an active `SubscriptionId` with a logical cursor `holder_id`.
pub fn register_subscription_holder(
    sub_id: &nostr::message::SubscriptionId,
    holder_id: impl Into<String>,
) {
    let mut map = SUB_ID_TO_HOLDER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() >= 256
        && let Some(evict) = map.keys().next().cloned()
    {
        map.remove(&evict);
    }
    map.insert(sub_id.as_str().to_string(), holder_id.into());
}

/// Remove the `SubscriptionId` -> holder association when a subscription closes.
pub fn unregister_subscription_holder(sub_id: &nostr::message::SubscriptionId) {
    SUB_ID_TO_HOLDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(sub_id.as_str());
}

/// Called by `EoseTracker::record_eose` whenever `NotificationDispatcher`
/// observes a `RelayMessage::EndOfStoredEvents(sub_id)` frame. If `sub_id` was
/// registered to a logical holder, advances that holder's monotonic cursor for
/// `relay_url`.
pub fn record_subscription_eose(
    sub_id: &nostr::message::SubscriptionId,
    relay_url: RelayUrl,
    ts_secs: u64,
) {
    let holder = SUB_ID_TO_HOLDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(sub_id.as_str())
        .cloned();
    if let Some(holder_id) = holder {
        record_holder_eose(&holder_id, relay_url, ts_secs);
    }
}

/// Record a monotonic EOSE timestamp for `(holder_id, relay_url)` and confirm
/// any pending un-cursored backfill keys for that `(holder_id, relay_url)`.
#[allow(dead_code)]
pub fn record_holder_eose(holder_id: &str, relay_url: RelayUrl, ts_secs: u64) {
    crate::stores::sub_assembler::confirm_eose_backfill(holder_id, &relay_url);
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_eose(holder_id, relay_url, ts_secs);
}

/// Query the EOSE cursor for `(holder_id, relay_url)`.
#[allow(dead_code)]
pub fn holder_cursor(holder_id: &str, relay_url: &RelayUrl) -> Option<u64> {
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cursor_for(holder_id, relay_url)
}

/// Query the minimum EOSE cursor for `holder_id` across `connected_read_relays`.
#[allow(dead_code)]
pub fn holder_min_since(
    holder_id: &str,
    connected_read_relays: &HashSet<RelayUrl>,
) -> Option<u64> {
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .min_since_for_connected(holder_id, connected_read_relays)
}

/// Query the minimum EOSE cursor for `holder_id` across an explicit set of
/// `target_relays`. Returns `None` when `target_relays` is empty or any target
/// relay lacks a recorded EOSE cursor for `holder_id`.
pub fn holder_since_for_relays(
    holder_id: &str,
    target_relays: &HashSet<RelayUrl>,
) -> Option<u64> {
    holder_min_since(holder_id, target_relays)
}

/// Query the minimum EOSE cursor for `holder_id` across all currently connected
/// `READ`-capable pool relays of `client`. Uses `with_capabilities(READ)` so
/// unrelated `GOSSIP` / `DISCOVERY` / DM relays never poison `home` or
/// `notifications` cursors.
pub async fn holder_since_for_read_relays(
    holder_id: &str,
    client: &nostr_sdk::client::Client,
) -> Option<u64> {
    let connected: HashSet<RelayUrl> = client
        .relays()
        .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
        .await
        .into_iter()
        .filter(|(_, r)| r.status().is_connected())
        .map(|(url, _)| url)
        .collect();
    holder_min_since(holder_id, &connected)
}

/// Prune disconnected relays from all holder cursor maps.
pub fn prune_disconnected_cursors(connected: &HashSet<RelayUrl>) {
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .prune_disconnected(connected);
}

/// Reset all per-account coordinator queues and cursors (called on logout).
pub fn clear_coordinator_state() {
    EVENT_REF_FINDER.clear();
    EVENT_REF_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    COORD_REF_FINDER.clear();
    COORD_REF_HINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    POLL_VOTES_COALESCER.clear();
    POLL_VOTES_META
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    POLL_LIVE_NOTIFY.notify_one();
    if dioxus::core::Runtime::try_current().is_some() {
        POLL_VOTES_REGISTRY.resolve().clear_entries();
        POLL_VOTES_LOADED.resolve().clear_entries();
    }
    SUB_ID_TO_HOLDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refcounted_coalescer_dedups_and_releases_cleanly() {
        let c = RefCountedCoalescer::<String>::new(2);
        // Acquiring same key twice counts as one pending entry.
        assert!(c.acquire("pk1".to_string()));
        assert!(!c.acquire("pk1".to_string()));
        assert!(c.acquire("pk2".to_string()));
        assert!(c.acquire("pk3".to_string()));
        assert_eq!(c.active_count(), 3);

        // Release one of pk1's two holders: still active.
        assert!(!c.release(&"pk1".to_string()));
        assert_eq!(c.active_count(), 3);

        // Drain respects max_batch = 2, then remaining 1.
        let batch1 = c.drain_batch();
        assert_eq!(batch1.len(), 2);
        let batch2 = c.drain_batch();
        assert_eq!(batch2.len(), 1);
        assert!(c.drain_batch().is_empty());

        // Second release drops pk1 completely.
        assert!(c.release(&"pk1".to_string()));
        assert_eq!(c.active_count(), 2);
    }

    #[test]
    fn relay_cursors_are_monotonic_holder_scoped_and_prune_disconnected() {
        let mut cursors = RelayCursors::default();
        let r1 = RelayUrl::parse("wss://relay1.example").unwrap();
        let r2 = RelayUrl::parse("wss://relay2.example").unwrap();

        cursors.record_eose("home:following", r1.clone(), 1_000);
        // Older timestamp must not move cursor backward.
        cursors.record_eose("home:following", r1.clone(), 900);
        assert_eq!(cursors.cursor_for("home:following", &r1), Some(1_000));

        cursors.record_eose("home:following", r2.clone(), 1_200);
        cursors.record_eose("dm:alice", r1.clone(), 500);

        // Different holders stay isolated.
        assert_eq!(cursors.cursor_for("dm:alice", &r1), Some(500));

        // Scoped min_since considers only connected relays.
        let only_r2: HashSet<RelayUrl> = HashSet::from([r2.clone()]);
        assert_eq!(
            cursors.min_since_for_connected("home:following", &only_r2),
            Some(1_200)
        );
        let both: HashSet<RelayUrl> = HashSet::from([r1.clone(), r2.clone()]);
        assert_eq!(
            cursors.min_since_for_connected("home:following", &both),
            Some(1_000)
        );
        // Any newly connected target relay without a cursor forces `None` so
        // it is never starved of backlog by other relays' newer cursors.
        let r3 = RelayUrl::parse("wss://relay3.example").unwrap();
        let with_new: HashSet<RelayUrl> = HashSet::from([r1.clone(), r2.clone(), r3]);
        assert_eq!(
            cursors.min_since_for_connected("home:following", &with_new),
            None
        );

        // Disconnecting r1 prunes it from every holder (and drops empty holder "dm:alice").
        cursors.prune_disconnected(&only_r2);
        assert_eq!(cursors.cursor_for("home:following", &r1), None);
        assert_eq!(cursors.cursor_for("home:following", &r2), Some(1_200));
        assert_eq!(cursors.cursor_for("dm:alice", &r1), None);
    }

    #[test]
    fn foreground_visibility_clears_paused_flag() {
        SCREEN_COALESCERS_PAUSED.store(true, Ordering::SeqCst);
        assert!(screen_coalescers_paused());
        set_app_visibility(false);
        assert!(!screen_coalescers_paused());
    }

    #[test]
    fn coord_batch_filters_group_by_kind_and_author() {
        let k1 = nostr::key::Keys::generate().public_key();
        let k2 = nostr::key::Keys::generate().public_key();
        let coords = vec![
            CoordinateKey::new(30023, k1, "b-post"),
            CoordinateKey::new(30023, k1, "a-post"),
            CoordinateKey::new(30023, k1, "a-post"), // dup
            CoordinateKey::new(30023, k2, "other"),
        ];
        let filters = build_coord_batch_filters(&coords);
        assert_eq!(filters.len(), 2);
    }

    #[test]
    fn poll_votes_dedup_keeps_newest_and_tiebreaks_lowest_id() {
        use nostr::event::{EventBuilder, FinalizeEvent, Tag};
        let voter = nostr::key::Keys::generate();
        let ts = Timestamp::from(1_700_000_000);
        let v1 = EventBuilder::new(Kind::PollResponse, "")
            .custom_created_at(ts)
            .tag(Tag::custom("response", ["a"]))
            .finalize(&voter)
            .unwrap();
        let v2 = EventBuilder::new(Kind::PollResponse, "")
            .custom_created_at(ts)
            .tag(Tag::custom("response", ["b"]))
            .finalize(&voter)
            .unwrap();
        let expected = v1.id.min(v2.id);
        let d = deduplicate_poll_votes(vec![v1, v2]);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].id, expected);
    }
}
