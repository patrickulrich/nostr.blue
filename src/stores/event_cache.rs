//! Central local-first reactive event entity cache (`EventIngestor`).
//!
//! Incoming relay events (from `NotificationDispatcher`) and locally confirmed
//! publishes (from `publish_queue`) pass through one canonical ingestion funnel
//! into bounded O(1) per-key `GlobalEntityStore` tables:
//!
//! - [`NOTES`]: keyed by [`EventId`], holding `Rc<NoteEntity>` with O(1)
//!   `PartialEq` by event ID.
//! - [`ADDRESSABLES`]: keyed by canonical `kind:pubkey:d` coordinate string for
//!   replaceable and parameterized replaceable events, enforcing NIP-01
//!   newest-wins (`created_at` descending, lowest `event.id` tie-break).
//! - Side-effect fan-out into [`crate::stores::profiles::upsert_profile_from_event`]
//!   for kind-0 metadata and [`crate::stores::social::wot_store::ingest_live_report`]
//!   for kind-1984 follow reports.
//!
//! Because `NotificationDispatcher` runs on a background thread on native
//! platforms (without a Dioxus runtime), off-runtime callers push into a
//! bounded lock-protected queue via [`enqueue_ingested_event`], which wakes the
//! single app-shell drainer task via [`INGEST_NOTIFY`] to apply updates on the
//! Dioxus runtime thread.

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;
use nostr::event::{Event, EventId, Kind};
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};

const NOTES_CAP: usize = 5_000;
const ADDRESSABLES_CAP: usize = 2_000;
const INGEST_QUEUE_CAP: usize = 2_048;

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

/// Canonical reactive table for replaceable and parameterized replaceable
/// events, keyed by `"{kind}:{pubkey_hex}:{d_tag}"`.
pub static ADDRESSABLES: GlobalEntityStore<String, Rc<NoteEntity>> =
    Global::new(|| EntityMap::new(ADDRESSABLES_CAP));

type IngestQueue = Mutex<VecDeque<(Event, Option<String>)>>;

static INGEST_QUEUE: LazyLock<IngestQueue> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(256)));

/// Wakes the single Dioxus-runtime drainer task whenever off-runtime events
/// are queued via [`enqueue_ingested_event`].
pub static INGEST_NOTIFY: LazyLock<tokio::sync::Notify> =
    LazyLock::new(tokio::sync::Notify::new);

/// Canonical coordinate key `"{kind}:{pubkey_hex}:{d_tag}"` for replaceable
/// and addressable (NIP-01 / NIP-33) events. Returns `None` for regular or
/// ephemeral events.
pub fn addressable_key(event: &Event) -> Option<String> {
    if event.kind.is_addressable() {
        let d_tag = event.tags.identifier().unwrap_or_default();
        Some(format!(
            "{}:{}:{}",
            event.kind.as_u16(),
            event.pubkey.to_hex(),
            d_tag
        ))
    } else if event.kind.is_replaceable() {
        Some(format!(
            "{}:{}:",
            event.kind.as_u16(),
            event.pubkey.to_hex()
        ))
    } else {
        None
    }
}

/// NIP-01 replaceable ordering: strictly newer `created_at` wins; on equal
/// `created_at`, lexicographically lowest `event.id` wins.
pub fn is_newer_replaceable(candidate: &Event, existing: &Event) -> bool {
    match candidate.created_at.cmp(&existing.created_at) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => candidate.id < existing.id,
    }
}

/// Thread-safe entry point callable from background dispatcher threads as well
/// as the Dioxus runtime. Bounded to [`INGEST_QUEUE_CAP`] (drops oldest on
/// overflow) so memory stays flat during backfill floods.
pub fn enqueue_ingested_event(event: Event) {
    enqueue_ingested_event_from_relay(event, None);
}

/// Same as [`enqueue_ingested_event`], carrying the originating relay URL so
/// [`drain_ingested_events`] also records event provenance, p-tag relay hints,
/// and eager kind-10002 coverage on the Dioxus runtime without running a
/// separate `client.notifications()` subscriber.
pub fn enqueue_ingested_event_from_relay(event: Event, relay_url: Option<String>) {
    {
        let mut q = INGEST_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= INGEST_QUEUE_CAP {
            q.pop_front();
        }
        q.push_back((event, relay_url));
    }
    INGEST_NOTIFY.notify_one();
}

/// Drain all queued events into the reactive entity stores and coverage
/// provenance map. Must be called on the Dioxus runtime thread (driven by
/// `LayoutBackgroundWatchers`).
pub fn drain_ingested_events() -> usize {
    let drained: Vec<(Event, Option<String>)> = {
        let mut q = INGEST_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    };
    let count = drained.len();
    for (event, relay_url) in &drained {
        if let Some(url) = relay_url {
            crate::stores::relay::coverage::ingest_event_provenance(event, url);
        }
        ingest_event(event);
    }
    count
}

/// Ingest a verified event directly into [`NOTES`], [`ADDRESSABLES`], and
/// specialized entity projections (`profiles`, `wot_store`, `feed_cache`),
/// enforcing NIP-40 expiration, NIP-09 author-verified deletions, and NIP-62
/// global (`ALL_RELAYS`) vanish purges. No-op if called outside a Dioxus runtime.
pub fn ingest_event(event: &Event) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }

    // NIP-40: never admit expired events into the reactive cache.
    let now = nostr::types::Timestamp::from(crate::platform::timestamp::now_secs());
    if event.is_expired_at(now) {
        return;
    }

    // NIP-09: propagate author-verified deletions across NOTES, ADDRESSABLES,
    // and feed_cache so deleted posts disappear without waiting for a reload.
    if event.kind == Kind::EventDeletion {
        let notes_store = NOTES.resolve();
        let addr_store = ADDRESSABLES.resolve();
        let mut deleted_ids: Vec<EventId> = Vec::new();
        for tag in event.tags.iter() {
            match tag.kind() {
                "e" => {
                    if let Some(target_id) = tag.content().and_then(|s| EventId::from_hex(s).ok()) {
                        deleted_ids.push(target_id);
                        if let Some(existing) = notes_store.peek_entry(&target_id)
                            && existing.event.pubkey == event.pubkey
                        {
                            notes_store.remove_entry(&target_id);
                        }
                    }
                }
                "a" => {
                    if let Some(coord) = tag
                        .content()
                        .and_then(|s| nostr::nips::nip01::Coordinate::from_kpi_format(s).ok())
                        && coord.public_key == event.pubkey
                    {
                        let coord_key = format!(
                            "{}:{}:{}",
                            coord.kind.as_u16(),
                            coord.public_key.to_hex(),
                            coord.identifier
                        );
                        if let Some(existing) = addr_store.peek_entry(&coord_key)
                            && existing.event.created_at <= event.created_at
                        {
                            let old_id = existing.event.id;
                            addr_store.remove_entry(&coord_key);
                            if notes_store
                                .peek_entry(&old_id)
                                .is_some_and(|e| e.event.pubkey == event.pubkey)
                            {
                                notes_store.remove_entry(&old_id);
                            }
                            deleted_ids.push(old_id);
                        }
                    }
                }
                _ => {}
            }
        }
        if !deleted_ids.is_empty() {
            crate::stores::feed_cache::purge_deleted_optimistic(&deleted_ids, &event.pubkey);
            #[cfg(feature = "web")]
            {
                let author = event.pubkey;
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "feed_cache_purge_deleted",
                    async move {
                        crate::stores::feed_cache::purge_deleted_events_for_author_db(
                            deleted_ids,
                            author,
                        )
                        .await;
                    },
                );
            }
        }
        return;
    }

    // NIP-62: global Request to Vanish (`["relay", "ALL_RELAYS"]`) purges the
    // author's cached notes, addressables, profile, and feed cache entries.
    if event.kind.as_u16() == 62 {
        if nostr::nips::nip62::is_valid_vanish_request_for_relay(event.tags.as_slice(), None) {
            let author = event.pubkey;
            let vanished_at = event.created_at;
            NOTES.resolve().retain_entries(|_, v| {
                !(v.event.pubkey == author
                    && v.event.kind.as_u16() != 62
                    && v.event.created_at <= vanished_at)
            });
            ADDRESSABLES.resolve().retain_entries(|_, v| {
                !(v.event.pubkey == author
                    && v.event.kind.as_u16() != 62
                    && v.event.created_at <= vanished_at)
            });
            crate::stores::profiles::evict_profile(&author.to_hex());
            crate::stores::feed_cache::purge_author_optimistic(&author, vanished_at.as_secs());
            #[cfg(feature = "web")]
            {
                let vanished_secs = vanished_at.as_secs();
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "feed_cache_purge_vanished",
                    async move {
                        crate::stores::feed_cache::purge_author_db(author, vanished_secs).await;
                    },
                );
            }
        }
        return;
    }

    let entity = Rc::new(NoteEntity::new(event.clone()));
    NOTES.resolve().insert_entry(event.id, Rc::clone(&entity));

    if let Some(coord_key) = addressable_key(event) {
        let addr_store = ADDRESSABLES.resolve();
        let should_replace = match addr_store.peek_entry(&coord_key) {
            Some(existing) => is_newer_replaceable(event, &existing.event),
            None => true,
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
    dioxus_core::Runtime::try_current()?;
    NOTES.resolve().get_tracked(id)
}

/// Untracked O(1) lookup of a note by [`EventId`].
#[allow(dead_code)]
pub fn peek_note(id: &EventId) -> Option<Rc<NoteEntity>> {
    dioxus_core::Runtime::try_current()?;
    NOTES.resolve().peek_entry(id)
}

/// O(1) reactive tracked lookup of a replaceable/addressable event by canonical
/// `"{kind}:{pubkey_hex}:{d_tag}"` key.
#[allow(dead_code)]
pub fn get_addressable(coord_key: &str) -> Option<Rc<NoteEntity>> {
    dioxus_core::Runtime::try_current()?;
    ADDRESSABLES.resolve().get_tracked(coord_key)
}

/// Clear all cached event entities and pending ingestion queue (called on
/// account logout/reset).
pub fn clear_event_cache() {
    INGEST_QUEUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if dioxus_core::Runtime::try_current().is_some() {
        NOTES.resolve().clear_entries();
        ADDRESSABLES.resolve().clear_entries();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    #[test]
    fn addressable_key_matches_replaceable_and_parameterized_kinds() {
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();

        let regular = EventBuilder::new(Kind::TextNote, "hi")
            .finalize(&keys)
            .unwrap();
        assert_eq!(addressable_key(&regular), None);

        let replaceable = EventBuilder::new(Kind::Metadata, "{}")
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            addressable_key(&replaceable),
            Some(format!("0:{pk_hex}:"))
        );

        let parameterized = EventBuilder::new(Kind::LongFormTextNote, "body")
            .tags(vec![Tag::identifier("my-slug")])
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            addressable_key(&parameterized),
            Some(format!("30023:{pk_hex}:my-slug"))
        );
    }

    #[test]
    fn is_newer_replaceable_enforces_nip01_tiebreak() {
        let keys = Keys::generate();
        let older = EventBuilder::new(Kind::Metadata, r#"{"name":"old"}"#)
            .custom_created_at(Timestamp::from(100))
            .finalize(&keys)
            .unwrap();
        let newer = EventBuilder::new(Kind::Metadata, r#"{"name":"new"}"#)
            .custom_created_at(Timestamp::from(101))
            .finalize(&keys)
            .unwrap();
        assert!(is_newer_replaceable(&newer, &older));
        assert!(!is_newer_replaceable(&older, &newer));

        let same_ts_a = EventBuilder::new(Kind::Metadata, r#"{"name":"a"}"#)
            .custom_created_at(Timestamp::from(200))
            .finalize(&keys)
            .unwrap();
        let same_ts_b = EventBuilder::new(Kind::Metadata, r#"{"name":"b"}"#)
            .custom_created_at(Timestamp::from(200))
            .finalize(&keys)
            .unwrap();
        let (low, high) = if same_ts_a.id < same_ts_b.id {
            (same_ts_a, same_ts_b)
        } else {
            (same_ts_b, same_ts_a)
        };
        assert!(is_newer_replaceable(&low, &high));
        assert!(!is_newer_replaceable(&high, &low));
    }

    #[test]
    fn enqueue_ingested_event_caps_queue_length() {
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
    fn ingest_enforces_nip09_nip40_and_nip62_purges() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus_core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus_core::ScopeId::ROOT, || {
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

            // Forged cross-author NIP-09 deletion must NOT purge Alice's note.
            let forged_del = EventBuilder::new(Kind::EventDeletion, "")
                .tag(Tag::event(note.id))
                .finalize(&mallory)
                .unwrap();
            ingest_event(&forged_del);
            assert!(peek_note(&note.id).is_some());

            // Author-verified NIP-09 deletion purges Alice's note.
            let real_del = EventBuilder::new(Kind::EventDeletion, "")
                .tag(Tag::event(note.id))
                .finalize(&alice)
                .unwrap();
            ingest_event(&real_del);
            assert!(peek_note(&note.id).is_none());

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

            // Global NIP-62 ALL_RELAYS vanish purges Alice's notes AND profile.
            let global_vanish = EventBuilder::new(Kind::Custom(62), "")
                .tag(Tag::custom("relay", ["ALL_RELAYS"]))
                .finalize(&alice)
                .unwrap();
            ingest_event(&global_vanish);
            assert!(peek_note(&note2.id).is_none());
            assert!(crate::stores::profiles::get_profile(&alice.public_key().to_hex()).is_none());
            clear_event_cache();
        });
    }
}
