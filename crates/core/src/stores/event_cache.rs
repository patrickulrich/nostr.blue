//! Central local-first reactive event entity cache (`EventIngestor`).
//!
//! Incoming relay events (from `NotificationDispatcher`) and locally confirmed
//! publishes (from `publish_queue`) pass through one canonical ingestion funnel
//! into bounded O(1) per-key `GlobalEntityStore` tables:
//!
//! - [`NOTES`]: keyed by [`EventId`], holding `Rc<NoteEntity>` with O(1)
//!   `PartialEq` by event ID.
//! - [`DELETED_EVENTS`]: author-verified live NIP-09 tombstones keyed by target
//!   [`EventId`], mapping to the bounded set of `PublicKey`s that issued a
//!   `kind: 5` deletion referencing that ID so forged cross-author deletions
//!   never hide another author's event.
//! - [`VANISHED_AUTHORS`]: live NIP-62 global (`ALL_RELAYS`) vanish watermarks
//!   keyed by author [`PublicKey`], storing the highest `created_at` timestamp
//!   observed.
//! - Side-effect fan-out into [`crate::stores::profiles::upsert_profile_from_event`]
//!   for kind-0 metadata and [`crate::stores::social::wot_store::ingest_live_report`]
//!   for kind-1984 follow reports.
//!
//! Because `NotificationDispatcher` runs on a background thread on native
//! platforms (without a Dioxus runtime), off-runtime callers push into a
//! bounded lock-protected queue via [`enqueue_ingested_event`], which wakes the
//! single app-shell drainer task via [`INGEST_NOTIFY`] to apply updates on the
//! Dioxus runtime thread in time-sliced batches.

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;
use nostr::event::{Event, EventId, Kind};
use nostr::key::PublicKey;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};

const NOTES_CAP: usize = 5_000;
const ADDRESSABLES_CAP: usize = 2_048;
const DELETED_EVENTS_CAP: usize = 4_096;
const VANISHED_AUTHORS_CAP: usize = 1_024;
const MAX_DELETERS_PER_EVENT: usize = 16;
const INGEST_QUEUE_CAP: usize = 2_048;
const CONTROL_INGEST_QUEUE_CAP: usize = 2_048;

/// Canonical coordinate key for replaceable (kind 0, 3, 10000..20000) and
/// parameterized replaceable / addressable (kind 30000..40000) events.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CoordinateKey {
    pub kind: u16,
    pub pubkey: PublicKey,
    pub identifier: String,
}

impl CoordinateKey {
    pub fn new(kind: u16, pubkey: PublicKey, identifier: impl Into<String>) -> Self {
        Self {
            kind,
            pubkey,
            identifier: identifier.into(),
        }
    }

    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind.is_addressable() {
            let identifier = event.tags.identifier().unwrap_or_default().to_string();
            Some(Self::new(event.kind.as_u16(), event.pubkey, identifier))
        } else if event.kind.is_replaceable() {
            Some(Self::new(event.kind.as_u16(), event.pubkey, String::new()))
        } else {
            None
        }
    }
}

/// Immutable cached event entity with O(1) identity equality by event ID.
#[derive(Clone, Debug)]
pub struct NoteEntity {
    pub event: Rc<Event>,
}

impl NoteEntity {
    pub fn new(event: Event) -> Self {
        Self {
            event: Rc::new(event),
        }
    }
}

impl PartialEq for NoteEntity {
    fn eq(&self, other: &Self) -> bool {
        self.event.id == other.event.id
    }
}

impl Eq for NoteEntity {}

/// Canonical reactive entity table keyed by [`EventId`].
pub static NOTES: GlobalEntityStore<EventId, Rc<NoteEntity>> =
    Global::new(|| EntityMap::new(NOTES_CAP));

/// Canonical reactive entity table for replaceable and addressable events
/// keyed by [`CoordinateKey`], preserving newest-wins NIP-01 tie-breaking.
pub static ADDRESSABLES: GlobalEntityStore<CoordinateKey, Rc<NoteEntity>> =
    Global::new(|| EntityMap::new(ADDRESSABLES_CAP));

/// Author-verified live NIP-09 deletion tombstones: maps target [`EventId`] to
/// the set of authors who published a `kind: 5` referencing it. Readers check
/// whether the target event's own `pubkey` is in this set so a third party can
/// never forge a deletion of someone else's note.
pub static DELETED_EVENTS: GlobalEntityStore<EventId, HashSet<PublicKey>> =
    Global::new(|| EntityMap::new(DELETED_EVENTS_CAP));

/// Author-verified live NIP-09 coordinate deletion tombstones (`E11`): maps
/// deleted addressable/replaceable [`CoordinateKey`] to the highest deletion
/// `created_at` (seconds) so out-of-order replays of a deleted coordinate are
/// suppressed immediately upon ingestion.
pub static DELETED_COORDINATES: GlobalEntityStore<CoordinateKey, u64> =
    Global::new(|| EntityMap::new(DELETED_EVENTS_CAP));

/// Live NIP-62 global (`ALL_RELAYS`) vanish watermarks: maps author
/// [`PublicKey`] to the highest vanish `created_at` (seconds).
pub static VANISHED_AUTHORS: GlobalEntityStore<PublicKey, u64> =
    Global::new(|| EntityMap::new(VANISHED_AUTHORS_CAP));

type IngestQueue = Mutex<VecDeque<(Event, Option<String>)>>;

/// High-priority control queue for deletions (kind 5), vanish requests
/// (kind 62), metadata (kind 0), and NIP-65 relay lists (kind 10002) so bulk
/// backfill bursts can never evict safety/metadata updates.
static CONTROL_INGEST_QUEUE: LazyLock<IngestQueue> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(64)));

static INGEST_QUEUE: LazyLock<IngestQueue> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(256)));

fn is_control_event_kind(kind: Kind) -> bool {
    kind == Kind::EventDeletion
        || kind.as_u16() == 62
        || kind == Kind::Metadata
        || kind == Kind::RelayList
}

/// Wakes the single Dioxus-runtime drainer task whenever off-runtime events
/// are queued via [`enqueue_ingested_event`].
pub static INGEST_NOTIFY: LazyLock<tokio::sync::Notify> =
    LazyLock::new(tokio::sync::Notify::new);

/// Thread-safe entry point callable from background dispatcher threads as well
/// as the Dioxus runtime. Bounded to [`INGEST_QUEUE_CAP`] (drops oldest on
/// overflow) so memory stays flat during backfill floods.
pub fn enqueue_ingested_event(event: Event) {
    enqueue_ingested_event_from_relay(event, None);
}

/// Same as [`enqueue_ingested_event`], carrying the originating relay URL so
/// [`drain_ingested_events_budgeted`] also records event provenance, p-tag
/// relay hints, and eager kind-10002 coverage on the Dioxus runtime without
/// running a separate `client.notifications()` subscriber.
pub fn enqueue_ingested_event_from_relay(event: Event, relay_url: Option<String>) {
    if is_control_event_kind(event.kind) {
        let mut q = CONTROL_INGEST_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if q.len() >= CONTROL_INGEST_QUEUE_CAP {
            q.pop_front();
        }
        q.push_back((event, relay_url));
    } else {
        let mut q = INGEST_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= INGEST_QUEUE_CAP {
            q.pop_front();
        }
        q.push_back((event, relay_url));
    }
    INGEST_NOTIFY.notify_one();
}

/// Drain queued events into the reactive entity stores and coverage provenance
/// map up to a time/count slice budget so large backfill bursts yield back to
/// the UI frame loop instead of blocking input/painting. Control events
/// (deletions, vanishes, metadata, relay lists) always drain ahead of bulk.
///
/// Returns `(drained_count, has_more_remaining)`.
pub fn drain_ingested_events_budgeted(max_events: usize, max_ms: u64) -> (usize, bool) {
    let started = universal_time::Instant::now();
    let cap = max_events.max(1);
    let mut drained = 0usize;
    loop {
        let next_item = {
            let mut cq = CONTROL_INGEST_QUEUE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cq.pop_front()
        }
        .or_else(|| {
            let mut q = INGEST_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            q.pop_front()
        });
        let Some((event, relay_url)) = next_item else {
            return (drained, false);
        };
        if let Some(url) = relay_url.as_deref() {
            crate::stores::relay::coverage::ingest_event_provenance(&event, url);
        }
        ingest_event(&event);
        drained += 1;
        if drained >= cap || (max_ms > 0 && started.elapsed().as_millis() as u64 >= max_ms) {
            let has_more = !CONTROL_INGEST_QUEUE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
                || !INGEST_QUEUE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty();
            return (drained, has_more);
        }
    }
}

fn record_deletion_tombstone(target_id: EventId, deleter: PublicKey) {
    let deleted_store = DELETED_EVENTS.resolve();
    let mut deleters = deleted_store.peek_entry(&target_id).unwrap_or_default();
    if deleters.contains(&deleter) || deleters.len() >= MAX_DELETERS_PER_EVENT {
        return;
    }
    deleters.insert(deleter);
    deleted_store.insert_entry(target_id, deleters);
}

/// Ingest a verified event directly into [`NOTES`], live tombstone tables
/// ([`DELETED_EVENTS`], [`VANISHED_AUTHORS`]), and specialized entity
/// projections (`profiles`, `wot_store`, `feed_cache`), enforcing NIP-40
/// expiration, NIP-09 author-verified deletions, and NIP-62 global
/// (`ALL_RELAYS`) vanish purges. No-op if called outside a Dioxus runtime.
pub fn ingest_event(event: &Event) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }

    // NIP-40: never admit expired events into the reactive cache (inclusive `exp <= now`).
    if nostrblue_protocol::event::is_event_expired_at(event, crate::platform::timestamp::now_secs())
    {
        return;
    }

    // NIP-09: propagate author-verified deletions across NOTES, ADDRESSABLES,
    // DELETED_EVENTS, and optimistic feed inserts so deleted posts disappear
    // without waiting for a reload.
    if event.kind == Kind::EventDeletion {
        let notes_store = NOTES.resolve();
        let addr_store = ADDRESSABLES.resolve();
        let mut deleted_ids: Vec<EventId> = Vec::new();
        for tag in event.tags.iter() {
            match tag.kind() {
                "e" => {
                    if let Some(target_id) = tag.content().and_then(|s| EventId::from_hex(s).ok()) {
                        // NIP-09 forbids deleting another `kind: 5` deletion request.
                        let existing = notes_store.peek_entry(&target_id);
                        if existing
                            .as_ref()
                            .is_some_and(|e| e.event.kind == Kind::EventDeletion)
                        {
                            continue;
                        }
                        record_deletion_tombstone(target_id, event.pubkey);
                        deleted_ids.push(target_id);
                        if let Some(ref existing_entity) = existing
                            && existing_entity.event.pubkey == event.pubkey
                        {
                            notes_store.remove_entry(&target_id);
                            if let Some(coord_key) = CoordinateKey::from_event(&existing_entity.event)
                                && addr_store
                                    .peek_entry(&coord_key)
                                    .is_some_and(|e| e.event.id == target_id)
                            {
                                addr_store.remove_entry(&coord_key);
                            }
                        }
                    }
                }
                "a" => {
                    if let Some(coord) = tag
                        .content()
                        .and_then(|s| nostr::nips::nip01::Coordinate::from_kpi_format(s).ok())
                        && coord.public_key == event.pubkey
                        && coord.kind != Kind::EventDeletion
                    {
                        let mut matched_ids = Vec::new();
                        notes_store.retain_entries(|id, v| {
                            let is_match = v.event.pubkey == coord.public_key
                                && v.event.kind == coord.kind
                                && v.event.tags.identifier().unwrap_or_default()
                                    == coord.identifier
                                && v.event.created_at <= event.created_at;
                            if is_match {
                                matched_ids.push(*id);
                            }
                            !is_match
                        });
                        let coord_key = CoordinateKey::new(
                            coord.kind.as_u16(),
                            coord.public_key,
                            coord.identifier.clone(),
                        );
                        let coord_del_store = DELETED_COORDINATES.resolve();
                        let prev_ts = coord_del_store.peek_entry(&coord_key).unwrap_or(0);
                        let del_ts = event.created_at.as_secs().max(prev_ts);
                        coord_del_store.insert_entry(coord_key.clone(), del_ts);
                        if let Some(existing_addr) = addr_store.peek_entry(&coord_key)
                            && existing_addr.event.created_at <= event.created_at
                        {
                            matched_ids.push(existing_addr.event.id);
                            addr_store.remove_entry(&coord_key);
                        }
                        for old_id in matched_ids {
                            record_deletion_tombstone(old_id, event.pubkey);
                            deleted_ids.push(old_id);
                        }
                    }
                }
                _ => {}
            }
        }
        if !deleted_ids.is_empty() {
            crate::lifecycle::notify_deleted_events(&deleted_ids, &event.pubkey);
        }
        return;
    }

    // NIP-62: global Request to Vanish (`["relay", "ALL_RELAYS"]`) records an
    // O(1) reactive watermark and purges the author's cached notes,
    // addressables, profile, and optimistic inserts.
    if event.kind.as_u16() == 62 {
        if nostr::nips::nip62::is_valid_vanish_request_for_relay(event.tags.as_slice(), None) {
            let author = event.pubkey;
            let vanished_at = event.created_at;
            let vanished_secs = vanished_at.as_secs();
            let vanished_store = VANISHED_AUTHORS.resolve();
            let merged = vanished_store
                .peek_entry(&author)
                .unwrap_or(0)
                .max(vanished_secs);
            vanished_store.insert_entry(author, merged);

            NOTES.resolve().retain_entries(|_, v| {
                !(v.event.pubkey == author
                    && v.event.kind.as_u16() != 62
                    && v.event.created_at <= vanished_at)
            });
            ADDRESSABLES.resolve().retain_entries(|k, v| {
                !(k.pubkey == author
                    && v.event.kind.as_u16() != 62
                    && v.event.created_at <= vanished_at)
            });
            crate::stores::profiles::evict_profile(&author.to_hex());
            crate::lifecycle::notify_vanished_author(&author, vanished_secs);
        }
        return;
    }

    // Out-of-order tombstone check: do not admit events already deleted by
    // their own author (by ID or by addressable coordinate) or covered by a
    // prior NIP-62 global vanish.
    if is_event_deleted_peek(&event.id, &event.pubkey)
        || is_author_vanished_peek(&event.pubkey, event.created_at.as_secs())
        || CoordinateKey::from_event(event).is_some_and(|ck| {
            is_coordinate_deleted_peek(&ck, event.created_at.as_secs())
        })
    {
        return;
    }

    let entity = Rc::new(NoteEntity::new(event.clone()));
    NOTES.resolve().insert_entry(event.id, Rc::clone(&entity));

    if let Some(coord_key) = CoordinateKey::from_event(event) {
        let addr_store = ADDRESSABLES.resolve();
        let should_replace = match addr_store.peek_entry(&coord_key) {
            None => true,
            Some(existing) => {
                event.created_at > existing.event.created_at
                    || (event.created_at == existing.event.created_at
                        && event.id < existing.event.id)
            }
        };
        if should_replace {
            addr_store.insert_entry(coord_key, entity);
        }
    }

    if event.kind == Kind::Metadata {
        crate::stores::profiles::upsert_profile_from_event(event);
    } else if event.kind == Kind::Reporting {
        crate::stores::social::wot_store::ingest_live_report(event);
    }
}

/// O(1) reactive tracked lookup of a note by [`EventId`].
#[allow(dead_code)]
pub fn get_note(id: &EventId) -> Option<Rc<NoteEntity>> {
    dioxus::core::Runtime::try_current()?;
    NOTES.resolve().get_tracked(id)
}

/// Untracked O(1) lookup of a note by [`EventId`].
#[allow(dead_code)]
pub fn peek_note(id: &EventId) -> Option<Rc<NoteEntity>> {
    dioxus::core::Runtime::try_current()?;
    NOTES.resolve().peek_entry(id)
}

/// O(1) reactive tracked lookup of a replaceable/addressable event by
/// [`CoordinateKey`].
#[allow(dead_code)]
pub fn get_addressable(key: &CoordinateKey) -> Option<Rc<NoteEntity>> {
    dioxus::core::Runtime::try_current()?;
    ADDRESSABLES.resolve().get_tracked(key)
}

/// Untracked O(1) lookup of a replaceable/addressable event by
/// [`CoordinateKey`].
#[allow(dead_code)]
pub fn peek_addressable(key: &CoordinateKey) -> Option<Rc<NoteEntity>> {
    dioxus::core::Runtime::try_current()?;
    ADDRESSABLES.resolve().peek_entry(key)
}

/// Warm [`NOTES`] and [`ADDRESSABLES`] from local SDK DB query results when
/// running on the Dioxus runtime thread (no-op off-runtime).
pub fn warm_events_from_db(events: &[Event]) {
    if events.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    for event in events {
        ingest_event(event);
    }
}

/// Untracked O(1) check whether `author` has issued a verified `kind: 5`
/// deletion tombstone for `id`. Returns `false` outside a Dioxus runtime.
pub fn is_event_deleted_peek(id: &EventId, author: &PublicKey) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    DELETED_EVENTS
        .resolve()
        .peek_entry(id)
        .is_some_and(|deleters| deleters.contains(author))
}

/// Reactive O(1) per-key check whether `author` has issued a verified `kind: 5`
/// deletion tombstone for `id`. Subscribes ONLY to `id`'s hashed selector.
pub fn is_event_deleted_tracked(id: &EventId, author: &PublicKey) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    DELETED_EVENTS
        .resolve()
        .get_tracked(id)
        .is_some_and(|deleters| deleters.contains(author))
}

/// Untracked O(1) check whether a replaceable/addressable coordinate has a
/// verified `kind: 5` `"a"`-tag deletion watermark at or after `created_at_secs`.
pub fn is_coordinate_deleted_peek(key: &CoordinateKey, created_at_secs: u64) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    DELETED_COORDINATES
        .resolve()
        .peek_entry(key)
        .is_some_and(|deleted_at| created_at_secs <= deleted_at)
}

/// Reactive O(1) per-key check whether a replaceable/addressable coordinate has
/// a verified `kind: 5` `"a"`-tag deletion watermark at or after `created_at_secs`.
/// Subscribes ONLY to `key`'s hashed selector.
#[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
pub fn is_coordinate_deleted_tracked(key: &CoordinateKey, created_at_secs: u64) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    DELETED_COORDINATES
        .resolve()
        .get_tracked(key)
        .is_some_and(|deleted_at| created_at_secs <= deleted_at)
}

/// Untracked O(1) check whether `author` has vanished at or after
/// `created_at_secs`. Returns `false` outside a Dioxus runtime.
pub fn is_author_vanished_peek(author: &PublicKey, created_at_secs: u64) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    VANISHED_AUTHORS
        .resolve()
        .peek_entry(author)
        .is_some_and(|vanished_at| created_at_secs <= vanished_at)
}

/// Reactive O(1) per-key check whether `author` has vanished at or after
/// `created_at_secs`. Subscribes ONLY to `author`'s hashed selector.
#[allow(dead_code)]
pub fn is_author_vanished_tracked(author: &PublicKey, created_at_secs: u64) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    VANISHED_AUTHORS
        .resolve()
        .get_tracked(author)
        .is_some_and(|vanished_at| created_at_secs <= vanished_at)
}

/// Reactive O(1) per-key check for mounted cards that know `(event_id, author)`
/// without an explicit `created_at`. If the author vanished and the event is
/// still in `NOTES` with `created_at > vanished_at` (posted after vanishing),
/// it remains visible; otherwise the vanish hides the card immediately.
pub fn is_author_vanished_for_card_tracked(
    event_id: Option<&EventId>,
    author: &PublicKey,
) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    let Some(vanished_at) = VANISHED_AUTHORS.resolve().get_tracked(author) else {
        return false;
    };
    if let Some(eid) = event_id
        && let Some(note) = NOTES.resolve().peek_entry(eid)
    {
        return note.event.created_at.as_secs() <= vanished_at;
    }
    true
}

/// Evict least-recently-used entries from [`NOTES`] down to `keep_cap` under
/// memory pressure. Returns the number of evicted notes.
pub fn trim_notes_cache(keep_cap: usize) -> usize {
    if dioxus::core::Runtime::try_current().is_none() {
        return 0;
    }
    NOTES.resolve().trim_lru(keep_cap)
}

/// Clear all cached event entities, tombstones, and pending ingestion queues
/// (called on account logout/reset).
pub fn clear_event_cache() {
    CONTROL_INGEST_QUEUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    INGEST_QUEUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if dioxus::core::Runtime::try_current().is_some() {
        NOTES.resolve().clear_entries();
        ADDRESSABLES.resolve().clear_entries();
        DELETED_EVENTS.resolve().clear_entries();
        DELETED_COORDINATES.resolve().clear_entries();
        VANISHED_AUTHORS.resolve().clear_entries();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    #[test]
    fn enqueue_ingested_event_caps_queue_length() {
        let _lock = crate::stores::profiles::PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        clear_event_cache();
        let keys = Keys::generate();
        for i in 0..(INGEST_QUEUE_CAP + 25) {
            let ev = EventBuilder::new(Kind::TextNote, format!("msg {i}"))
                .finalize(&keys)
                .unwrap();
            enqueue_ingested_event(ev);
        }
        let len = INGEST_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).len();
        assert_eq!(len, INGEST_QUEUE_CAP);
        clear_event_cache();
    }

    #[test]
    fn ingest_enforces_nip09_tombstones_nip40_and_nip62_purges() {
        let _profile_lock = crate::stores::profiles::PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            clear_event_cache();
            let alice = Keys::generate();
            let mallory = Keys::generate();
            let now = crate::platform::timestamp::now_secs();

            // NIP-40 expired event is dropped on ingest.
            let expired = EventBuilder::new(Kind::TextNote, "expired")
                .tag(Tag::expiration(Timestamp::from(1_000)))
                .finalize(&alice)
                .unwrap();
            ingest_event(&expired);
            assert!(peek_note(&expired.id).is_none());

            // Valid note + profile inserted.
            let note = EventBuilder::new(Kind::TextNote, "hello")
                .custom_created_at(Timestamp::from(now.saturating_sub(20)))
                .finalize(&alice)
                .unwrap();
            let profile = EventBuilder::new(Kind::Metadata, r#"{"name":"Alice"}"#)
                .custom_created_at(Timestamp::from(now.saturating_sub(20)))
                .finalize(&alice)
                .unwrap();
            ingest_event(&note);
            ingest_event(&profile);
            assert!(peek_note(&note.id).is_some());
            assert!(crate::stores::profiles::get_profile(&alice.public_key().to_hex()).is_some());

            // Forged cross-author NIP-09 deletion must NOT purge Alice's note
            // or mark Alice's note deleted in DELETED_EVENTS.
            let forged_del = EventBuilder::new(Kind::EventDeletion, "")
                .tag(Tag::event(note.id))
                .finalize(&mallory)
                .unwrap();
            ingest_event(&forged_del);
            assert!(peek_note(&note.id).is_some());
            assert!(!is_event_deleted_peek(&note.id, &alice.public_key()));
            assert!(!is_event_deleted_tracked(&note.id, &alice.public_key()));

            // Author-verified NIP-09 deletion purges Alice's note AND records
            // a live tombstone blocking out-of-order re-ingestion.
            let real_del = EventBuilder::new(Kind::EventDeletion, "")
                .tag(Tag::event(note.id))
                .finalize(&alice)
                .unwrap();
            ingest_event(&real_del);
            assert!(peek_note(&note.id).is_none());
            assert!(is_event_deleted_peek(&note.id, &alice.public_key()));
            assert!(is_event_deleted_tracked(&note.id, &alice.public_key()));
            ingest_event(&note);
            assert!(
                peek_note(&note.id).is_none(),
                "deleted event must not re-enter NOTES out of order"
            );

            // Single-relay NIP-62 vanish must NOT purge Alice's profile/events.
            let note2 = EventBuilder::new(Kind::TextNote, "stay")
                .custom_created_at(Timestamp::from(now.saturating_sub(10)))
                .finalize(&alice)
                .unwrap();
            ingest_event(&note2);
            let single_vanish = EventBuilder::new(Kind::Custom(62), "")
                .tag(Tag::custom("relay", ["wss://one.example.com"]))
                .finalize(&alice)
                .unwrap();
            ingest_event(&single_vanish);
            assert!(peek_note(&note2.id).is_some());
            assert!(!is_author_vanished_peek(
                &alice.public_key(),
                note2.created_at.as_secs()
            ));

            // Global NIP-62 ALL_RELAYS vanish purges Alice's notes, profile,
            // and records VANISHED_AUTHORS watermark.
            let global_vanish = EventBuilder::new(Kind::Custom(62), "")
                .custom_created_at(Timestamp::from(now.saturating_sub(5)))
                .tag(Tag::custom("relay", ["ALL_RELAYS"]))
                .finalize(&alice)
                .unwrap();
            ingest_event(&global_vanish);
            assert!(peek_note(&note2.id).is_none());
            assert!(crate::stores::profiles::get_profile(&alice.public_key().to_hex()).is_none());
            assert!(is_author_vanished_peek(
                &alice.public_key(),
                note2.created_at.as_secs()
            ));
            // A brand-new note posted strictly after the vanish timestamp is allowed.
            let post_vanish = EventBuilder::new(Kind::TextNote, "fresh start")
                .custom_created_at(Timestamp::from(now))
                .finalize(&alice)
                .unwrap();
            ingest_event(&post_vanish);
            assert!(peek_note(&post_vanish.id).is_some());
            assert!(!is_author_vanished_for_card_tracked(
                Some(&post_vanish.id),
                &alice.public_key()
            ));

            // LRU memory-pressure trim evicts oldest notes down to keep_cap.
            let mut ids = Vec::new();
            for i in 0..5 {
                let ev = EventBuilder::new(Kind::TextNote, format!("trim-{i}"))
                    .custom_created_at(Timestamp::from(now + 1 + i))
                    .finalize(&alice)
                    .unwrap();
                ids.push(ev.id);
                ingest_event(&ev);
            }
            let evicted = trim_notes_cache(2);
            assert!(evicted >= 3);
            assert!(peek_note(&ids[0]).is_none());
            assert!(peek_note(&ids[4]).is_some());

            clear_event_cache();
        });
    }

    #[test]
    fn control_queue_survives_bulk_flood_and_drains_first() {
        let _profile_lock = crate::stores::profiles::PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            clear_event_cache();
            let keys = Keys::generate();
            let meta = EventBuilder::new(Kind::Metadata, r#"{"name":"Priority"}"#)
                .finalize(&keys)
                .unwrap();
            enqueue_ingested_event(meta.clone());
            // Flood bulk queue beyond its cap — control event must survive and drain first.
            for i in 0..(INGEST_QUEUE_CAP + 50) {
                let note = EventBuilder::new(Kind::TextNote, format!("bulk-{i}"))
                    .finalize(&keys)
                    .unwrap();
                enqueue_ingested_event(note);
            }
            let (drained, has_more) = drain_ingested_events_budgeted(1, 0);
            assert_eq!(drained, 1);
            assert!(has_more);
            assert!(
                peek_note(&meta.id).is_some(),
                "control event must drain ahead of bulk queue"
            );
            clear_event_cache();
        });
    }

    #[test]
    fn addressables_keep_newest_and_honor_deletions() {
        let _profile_lock = crate::stores::profiles::PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            clear_event_cache();
            let alice = Keys::generate();
            let now = crate::platform::timestamp::now_secs();
            let v1 = EventBuilder::new(Kind::LongFormTextNote, "v1")
                .tag(Tag::identifier("post-1"))
                .custom_created_at(Timestamp::from(now.saturating_sub(20)))
                .finalize(&alice)
                .unwrap();
            let v2 = EventBuilder::new(Kind::LongFormTextNote, "v2")
                .tag(Tag::identifier("post-1"))
                .custom_created_at(Timestamp::from(now.saturating_sub(10)))
                .finalize(&alice)
                .unwrap();
            ingest_event(&v2);
            // Older edition arriving later must NOT overwrite newer edition.
            ingest_event(&v1);
            let key = CoordinateKey::new(30023, alice.public_key(), "post-1");
            assert_eq!(peek_addressable(&key).unwrap().event.id, v2.id);

            // Author-verified NIP-09 `a`-tag deletion purges ADDRESSABLES.
            let del = EventBuilder::new(Kind::EventDeletion, "")
                .tag(Tag::custom(
                    "a",
                    [format!("30023:{}:post-1", alice.public_key().to_hex())],
                ))
                .custom_created_at(Timestamp::from(now))
                .finalize(&alice)
                .unwrap();
            ingest_event(&del);
            assert!(peek_addressable(&key).is_none());
            clear_event_cache();
        });
    }
}
