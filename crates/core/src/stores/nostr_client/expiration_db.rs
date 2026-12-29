//! Policy-enforcing wrapper over any `NostrDatabase` (Web `NostrSqlite`).
//!
//! `nostr-sqlite 0.45` has three policy gaps on Web:
//! 1. `event_expiration: false` (NIP-40 expired rows remain queryable).
//! 2. Out-of-order NIP-09 `kind:5` deletions are dropped (no speculative
//!    tombstone) and a single mismatched-author `e` tag aborts the remaining
//!    valid tags in the same deletion event.
//! 3. NIP-62 `kind:62` vanish permanently bans the pubkey without storing
//!    `vanished_at`, rejecting valid future events (`created_at > vanished_at`).
//!
//! Configuring `NostrSqlite::builder().process_nip09(false).process_nip62(false)`
//! and wrapping it with [`PolicySqliteDatabase`] (aliased as
//! [`ExpirationFilterDatabase`]) brings Web into full NIP-09 / NIP-40 / NIP-62
//! parity with native `PolicyNdbDatabase`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Mutex, RwLock};

use lru::LruCache;
use nostr::event::{Event, EventId, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::nips::nip01::Coordinate;
use nostr::types::Timestamp;
use nostr_database::error::Error as DbError;
use nostr_database::{
    DatabaseEventStatus, Features, NostrDatabase, RejectedReason, SaveEventStatus,
};

const NON_EXPIRING_LRU_CAP: usize = 16_384;
const KIND_REQUEST_TO_VANISH: u16 = 62;
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
const HYDRATE_PAGE_SIZE: usize = 500;
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
const MAX_HYDRATE_PAGES: usize = 20;
const MAX_DELETED_IDS: usize = 50_000;
const MAX_DELETED_COORDS: usize = 10_000;
const MAX_VANISHED_AUTHORS: usize = 10_000;

type CoordKey = (u16, PublicKey, String);

#[derive(Debug, Default)]
struct SqlitePolicyState {
    /// Target event ID -> set of authors who issued a `kind:5` deletion referencing it.
    deleted_ids: HashMap<EventId, HashSet<PublicKey>>,
    /// Addressable/replaceable coordinate `(kind, author, d)` -> max deletion `created_at`.
    deleted_coords: HashMap<CoordKey, u64>,
    /// Global NIP-62 (`ALL_RELAYS`) vanish watermark per author (`created_at` secs).
    vanished_authors: HashMap<PublicKey, u64>,
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
impl SqlitePolicyState {
    fn record_deletion_event(&mut self, event: &Event) {
        let deleter = event.pubkey;
        let del_ts = event.created_at.as_secs();
        for tag in event.tags.iter() {
            let slice = tag.as_slice();
            match slice.first().map(String::as_str) {
                Some("e") => {
                    if let Some(id) = slice.get(1).and_then(|s| EventId::from_hex(s).ok())
                        && (self.deleted_ids.len() < MAX_DELETED_IDS
                            || self.deleted_ids.contains_key(&id))
                    {
                        self.deleted_ids.entry(id).or_default().insert(deleter);
                    }
                }
                Some("a") => {
                    if let Some(coord) = slice
                        .get(1)
                        .and_then(|s| Coordinate::from_kpi_format(s).ok())
                        && coord.public_key == deleter
                        && (coord.kind.is_replaceable() || coord.kind.is_addressable())
                    {
                        let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
                        if self.deleted_coords.len() < MAX_DELETED_COORDS
                            || self.deleted_coords.contains_key(&key)
                        {
                            self.deleted_coords
                                .entry(key)
                                .and_modify(|ts| *ts = (*ts).max(del_ts))
                                .or_insert(del_ts);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn record_vanish_event(&mut self, event: &Event) -> bool {
        let is_global = event.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("relay")
                && s.get(1)
                    .is_some_and(|v| v.eq_ignore_ascii_case("ALL_RELAYS"))
        });
        if !is_global {
            return false;
        }
        let ts = event.created_at.as_secs();
        if self.vanished_authors.len() < MAX_VANISHED_AUTHORS
            || self.vanished_authors.contains_key(&event.pubkey)
        {
            self.vanished_authors
                .entry(event.pubkey)
                .and_modify(|cur| *cur = (*cur).max(ts))
                .or_insert(ts);
        }
        true
    }

    fn is_suppressed(&self, event: &Event, now_secs: u64) -> Option<RejectedReason> {
        if nostrblue_protocol::event::is_event_expired_at(event, now_secs) {
            return Some(RejectedReason::Expired);
        }
        if event.kind.as_u16() != KIND_REQUEST_TO_VANISH
            && let Some(&vanished_at) = self.vanished_authors.get(&event.pubkey)
            && event.created_at.as_secs() <= vanished_at
        {
            return Some(RejectedReason::Vanished);
        }
        if event.kind != Kind::EventDeletion
            && self
                .deleted_ids
                .get(&event.id)
                .is_some_and(|deleters| deleters.contains(&event.pubkey))
        {
            return Some(RejectedReason::Deleted);
        }
        if event.kind != Kind::EventDeletion
            && let Some(coord) = event.coordinate()
        {
            let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
            if let Some(&deleted_at) = self.deleted_coords.get(&key)
                && event.created_at.as_secs() <= deleted_at
            {
                return Some(RejectedReason::Deleted);
            }
        }
        None
    }

    fn has_any_tombstone_for_id(&self, id: &EventId) -> bool {
        self.deleted_ids.contains_key(id)
    }

    fn clear(&mut self) {
        self.deleted_ids.clear();
        self.deleted_coords.clear();
        self.vanished_authors.clear();
    }
}

/// Backward-compatible type alias for [`PolicySqliteDatabase`].
#[allow(dead_code)]
pub type ExpirationFilterDatabase<D> = PolicySqliteDatabase<D>;

/// `NostrDatabase` decorator enforcing NIP-09 deletions (out-of-order +
/// per-tag author validation), NIP-40 inclusive `<=` expiration, and NIP-62
/// timestamp-bounded vanish on saves, reads, checks, counts, queries, and
/// negentropy items.
#[derive(Debug)]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub struct PolicySqliteDatabase<D: NostrDatabase> {
    inner: D,
    policy: RwLock<SqlitePolicyState>,
    /// Bounded set of event IDs verified to have NO NIP-40 `expiration` tag
    /// and not currently tombstoned, allowing fast-path `check_id()`.
    non_expiring_ids: Mutex<LruCache<EventId, ()>>,
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
impl<D: NostrDatabase> PolicySqliteDatabase<D> {
    pub fn new(inner: D) -> Self {
        Self {
            inner,
            policy: RwLock::new(SqlitePolicyState::default()),
            non_expiring_ids: Mutex::new(LruCache::new(
                NonZeroUsize::new(NON_EXPIRING_LRU_CAP).expect("non-zero LRU cap"),
            )),
        }
    }

    /// Hydrate NIP-09 `kind:5` and NIP-62 `kind:62` tombstones from the inner
    /// database in bounded `until`-cursor pages on boot.
    pub async fn hydrate_from_inner(&self) {
        for kind in [Kind::EventDeletion, Kind::Custom(KIND_REQUEST_TO_VANISH)] {
            let mut until: Option<Timestamp> = None;
            for _ in 0..MAX_HYDRATE_PAGES {
                let mut filter = Filter::new().kind(kind).limit(HYDRATE_PAGE_SIZE);
                if let Some(u) = until {
                    filter = filter.until(u);
                }
                let Ok(page) = self.inner.query(filter).await else {
                    break;
                };
                if page.is_empty() {
                    break;
                }
                let count = page.len();
                let mut oldest_ts = u64::MAX;
                {
                    let mut st = self.policy.write().unwrap_or_else(|e| e.into_inner());
                    for ev in &page {
                        oldest_ts = oldest_ts.min(ev.created_at.as_secs());
                        if ev.kind == Kind::EventDeletion {
                            st.record_deletion_event(ev);
                        } else if ev.kind.as_u16() == KIND_REQUEST_TO_VANISH {
                            st.record_vanish_event(ev);
                        }
                    }
                }
                if count < HYDRATE_PAGE_SIZE || oldest_ts == 0 || oldest_ts == u64::MAX {
                    break;
                }
                until = Some(Timestamp::from(oldest_ts.saturating_sub(1)));
            }
        }
    }

    #[inline]
    fn now_secs() -> u64 {
        crate::platform::timestamp::now_secs()
    }

    #[inline]
    fn is_cached_non_expiring(&self, event_id: &EventId) -> bool {
        let has_tombstone = self
            .policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .has_any_tombstone_for_id(event_id);
        if has_tombstone {
            return false;
        }
        self.non_expiring_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek(event_id)
            .is_some()
    }

    #[inline]
    fn remember_non_expiring(&self, event: &Event) {
        if event.tags.expiration().is_none() {
            let has_vanish = self
                .policy
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .vanished_authors
                .contains_key(&event.pubkey);
            if !has_vanish {
                self.non_expiring_ids
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(event.id, ());
            }
        }
    }

    #[inline]
    fn invalidate_non_expiring(&self, event_id: &EventId) {
        self.non_expiring_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop(event_id);
    }

    #[inline]
    fn clear_non_expiring_cache(&self) {
        self.non_expiring_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    async fn apply_deletion_to_inner(&self, event: &Event) {
        let deleter = event.pubkey;
        let del_ts = event.created_at.as_secs();
        for tag in event.tags.iter() {
            let slice = tag.as_slice();
            match slice.first().map(String::as_str) {
                Some("e") => {
                    // Per-tag author validation: never abort remaining tags if one target mismatches.
                    if let Some(target_id) = slice.get(1).and_then(|s| EventId::from_hex(s).ok()) {
                        self.invalidate_non_expiring(&target_id);
                        if let Ok(Some(target)) = self.inner.event_by_id(&target_id).await
                            && target.pubkey == deleter
                            && target.kind != Kind::EventDeletion
                        {
                            let _ = self.inner.delete(Filter::new().id(target_id)).await;
                        }
                    }
                }
                Some("a") => {
                    if let Some(coord) = slice
                        .get(1)
                        .and_then(|s| Coordinate::from_kpi_format(s).ok())
                        && coord.public_key == deleter
                        && (coord.kind.is_replaceable() || coord.kind.is_addressable())
                    {
                        let mut f = Filter::new()
                            .author(coord.public_key)
                            .kind(coord.kind)
                            .until(Timestamp::from(del_ts));
                        if !coord.identifier.is_empty() {
                            f = f.identifier(coord.identifier.clone());
                        }
                        if let Ok(existing) = self.inner.query(f).await {
                            for ev in existing {
                                // Post-filter by exact coordinate so an empty-`d`
                                // addressable deletion (`30023:<pk>:`) only removes
                                // events whose `d` tag is empty/absent rather than
                                // wiping every addressable event of that kind.
                                let coord_matches = ev.coordinate().is_some_and(|c| {
                                    c.kind == coord.kind
                                        && c.public_key == coord.public_key
                                        && c.identifier == coord.identifier
                                });
                                if ev.kind != Kind::EventDeletion && coord_matches {
                                    self.invalidate_non_expiring(&ev.id);
                                    let _ = self.inner.delete(Filter::new().id(ev.id)).await;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    async fn apply_vanish_to_inner(&self, event: &Event) {
        let f = Filter::new()
            .author(event.pubkey)
            .until(event.created_at);
        if let Ok(existing) = self.inner.query(f).await {
            for ev in existing {
                if ev.id != event.id && ev.kind.as_u16() != KIND_REQUEST_TO_VANISH {
                    self.invalidate_non_expiring(&ev.id);
                    let _ = self.inner.delete(Filter::new().id(ev.id)).await;
                }
            }
        }
    }
}

impl<D: NostrDatabase + 'static> NostrDatabase for PolicySqliteDatabase<D> {
    fn backend(&self) -> &'static str {
        self.inner.backend()
    }

    fn features(&self) -> Features {
        let mut f = self.inner.features();
        f.event_expiration = true;
        f.request_to_vanish = true;
        f
    }

    fn save_event<'a>(
        &'a self,
        event: &'a Event,
    ) -> Pin<Box<dyn Future<Output = Result<SaveEventStatus, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let now_secs = Self::now_secs();
            if let Some(reason) = self
                .policy
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_suppressed(event, now_secs)
            {
                return Ok(SaveEventStatus::Rejected(reason));
            }
            let status = self.inner.save_event(event).await?;
            if status.is_success() {
                if event.kind == Kind::EventDeletion {
                    self.policy
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .record_deletion_event(event);
                    self.apply_deletion_to_inner(event).await;
                } else if event.kind.as_u16() == KIND_REQUEST_TO_VANISH {
                    let is_global = self
                        .policy
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .record_vanish_event(event);
                    if is_global {
                        self.apply_vanish_to_inner(event).await;
                    }
                }
                self.remember_non_expiring(event);
            }
            Ok(status)
        })
    }

    fn check_id<'a>(
        &'a self,
        event_id: &'a EventId,
    ) -> Pin<Box<dyn Future<Output = Result<DatabaseEventStatus, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let status = self.inner.check_id(event_id).await?;
            if status != DatabaseEventStatus::Saved {
                return Ok(status);
            }
            if self.is_cached_non_expiring(event_id) {
                return Ok(DatabaseEventStatus::Saved);
            }
            if let Some(event) = self.inner.event_by_id(event_id).await? {
                let now_secs = Self::now_secs();
                if self
                    .policy
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_suppressed(&event, now_secs)
                    .is_some()
                {
                    let _ = self.inner.delete(Filter::new().id(*event_id)).await;
                    return Ok(DatabaseEventStatus::Deleted);
                }
                self.remember_non_expiring(&event);
                return Ok(DatabaseEventStatus::Saved);
            }
            Ok(DatabaseEventStatus::NotExistent)
        })
    }

    fn event_by_id<'a>(
        &'a self,
        event_id: &'a EventId,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Event>, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(event) = self.inner.event_by_id(event_id).await? else {
                return Ok(None);
            };
            let now_secs = Self::now_secs();
            if self
                .policy
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_suppressed(&event, now_secs)
                .is_some()
            {
                let _ = self.inner.delete(Filter::new().id(*event_id)).await;
                return Ok(None);
            }
            self.remember_non_expiring(&event);
            Ok(Some(event))
        })
    }

    fn negentropy_items(
        &self,
        filter: Filter,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(EventId, Timestamp)>, DbError>> + Send + '_>> {
        Box::pin(async move {
            let events = self.query(filter).await?;
            Ok(events
                .into_iter()
                .map(|ev| (ev.id, ev.created_at))
                .collect())
        })
    }

    fn count(
        &self,
        filter: Filter,
    ) -> Pin<Box<dyn Future<Output = Result<usize, DbError>> + Send + '_>> {
        Box::pin(async move { Ok(self.query(filter).await?.len()) })
    }

    fn query(
        &self,
        filter: Filter,
    ) -> Pin<Box<dyn Future<Output = Result<BTreeSet<Event>, DbError>> + Send + '_>> {
        Box::pin(async move {
            let now_secs = Self::now_secs();
            let Some(limit) = filter.limit else {
                let mut events = self.inner.query(filter).await?;
                let st = self.policy.read().unwrap_or_else(|e| e.into_inner());
                events.retain(|ev| st.is_suppressed(ev, now_secs).is_none());
                return Ok(events);
            };
            if limit == 0 {
                return Ok(BTreeSet::new());
            }

            const MAX_ADAPTIVE_ROUNDS: usize = 3;
            let mut fetch_limit = limit.saturating_mul(2).max(limit.saturating_add(32));
            for round in 0..=MAX_ADAPTIVE_ROUNDS {
                let mut inner_filter = filter.clone();
                inner_filter.limit = if round < MAX_ADAPTIVE_ROUNDS {
                    Some(fetch_limit)
                } else {
                    None
                };
                let mut events = self.inner.query(inner_filter).await?;
                let raw_count = events.len();
                {
                    let st = self.policy.read().unwrap_or_else(|e| e.into_inner());
                    events.retain(|ev| st.is_suppressed(ev, now_secs).is_none());
                }
                if events.len() >= limit
                    || round == MAX_ADAPTIVE_ROUNDS
                    || raw_count < fetch_limit
                {
                    if events.len() > limit {
                        events = events.into_iter().take(limit).collect();
                    }
                    return Ok(events);
                }
                fetch_limit = fetch_limit.saturating_mul(4);
            }
            Ok(BTreeSet::new())
        })
    }

    fn delete(
        &self,
        filter: Filter,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
        self.clear_non_expiring_cache();
        self.inner.delete(filter)
    }

    fn wipe(&self) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
        self.clear_non_expiring_cache();
        self.policy.write().unwrap_or_else(|e| e.into_inner()).clear();
        self.inner.wipe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// Minimal `NostrDatabase` that mirrors `nostr-sqlite`'s `event_expiration: false`
    /// behavior (stores and returns events regardless of NIP-40 expiration) so
    /// tests exercise `ExpirationFilterDatabase`'s read/query/count/check filtering.
    #[derive(Debug, Default)]
    struct UnfilteredStubDb {
        events: Mutex<HashMap<EventId, Event>>,
    }

    impl NostrDatabase for UnfilteredStubDb {
        fn backend(&self) -> &'static str {
            "stub"
        }

        fn features(&self) -> Features {
            Features {
                persistent: false,
                event_expiration: false,
                full_text_search: false,
                request_to_vanish: false,
            }
        }

        fn save_event<'a>(
            &'a self,
            event: &'a Event,
        ) -> Pin<Box<dyn Future<Output = Result<SaveEventStatus, DbError>> + Send + 'a>> {
            Box::pin(async move {
                self.events
                    .lock()
                    .unwrap()
                    .insert(event.id, event.clone());
                Ok(SaveEventStatus::Success)
            })
        }

        fn check_id<'a>(
            &'a self,
            event_id: &'a EventId,
        ) -> Pin<Box<dyn Future<Output = Result<DatabaseEventStatus, DbError>> + Send + 'a>> {
            Box::pin(async move {
                if self.events.lock().unwrap().contains_key(event_id) {
                    Ok(DatabaseEventStatus::Saved)
                } else {
                    Ok(DatabaseEventStatus::NotExistent)
                }
            })
        }

        fn event_by_id<'a>(
            &'a self,
            event_id: &'a EventId,
        ) -> Pin<Box<dyn Future<Output = Result<Option<Event>, DbError>> + Send + 'a>> {
            Box::pin(async move { Ok(self.events.lock().unwrap().get(event_id).cloned()) })
        }

        fn count(
            &self,
            filter: Filter,
        ) -> Pin<Box<dyn Future<Output = Result<usize, DbError>> + Send + '_>> {
            Box::pin(async move { Ok(self.query(filter).await?.len()) })
        }

        fn query(
            &self,
            filter: Filter,
        ) -> Pin<Box<dyn Future<Output = Result<BTreeSet<Event>, DbError>> + Send + '_>> {
            Box::pin(async move {
                let mut set: BTreeSet<Event> = self
                    .events
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|ev| filter.match_event(ev, nostr::filter::MatchEventOptions::new()))
                    .cloned()
                    .collect();
                if let Some(limit) = filter.limit {
                    set = set.into_iter().take(limit).collect();
                }
                Ok(set)
            })
        }

        fn delete(
            &self,
            filter: Filter,
        ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
            Box::pin(async move {
                self.events.lock().unwrap().retain(|_, ev| {
                    !filter.match_event(ev, nostr::filter::MatchEventOptions::new())
                });
                Ok(())
            })
        }

        fn wipe(&self) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
            Box::pin(async move {
                self.events.lock().unwrap().clear();
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn hides_expired_events_on_all_read_paths_and_rejects_expired_saves() {
        let raw = UnfilteredStubDb::default();
        let alice = Keys::generate();

        // Simulate an event that was saved before expiration and is now expired.
        let expired = EventBuilder::new(Kind::TextNote, "ephemeral")
            .tag(Tag::expiration(Timestamp::from(1_000)))
            .finalize(&alice)
            .unwrap();
        raw.save_event(&expired).await.unwrap();

        let live = EventBuilder::new(Kind::TextNote, "still live")
            .tag(Tag::expiration(Timestamp::from(
                crate::platform::timestamp::now_secs() + 3_600,
            )))
            .finalize(&alice)
            .unwrap();
        raw.save_event(&live).await.unwrap();

        let plain = EventBuilder::new(Kind::TextNote, "non-expiring")
            .finalize(&alice)
            .unwrap();

        let db = ExpirationFilterDatabase::new(raw);
        assert!(db.features().event_expiration);
        assert!(db.save_event(&plain).await.unwrap().is_success());
        assert!(db.is_cached_non_expiring(&plain.id));
        assert_eq!(
            db.check_id(&plain.id).await.unwrap(),
            DatabaseEventStatus::Saved
        );

        // First read of expired event lazily purges it from inner store.
        assert_eq!(
            db.check_id(&expired.id).await.unwrap(),
            DatabaseEventStatus::Deleted
        );
        assert!(
            db.inner.event_by_id(&expired.id).await.unwrap().is_none(),
            "expired row must be lazily purged from inner DB"
        );
        assert!(db.event_by_id(&expired.id).await.unwrap().is_none());
        assert!(db.event_by_id(&live.id).await.unwrap().is_some());
        assert_eq!(
            db.check_id(&live.id).await.unwrap(),
            DatabaseEventStatus::Saved
        );

        let filter = Filter::new().author(alice.public_key()).kind(Kind::TextNote);
        assert_eq!(db.count(filter.clone()).await.unwrap(), 2);
        let rows = db.query(filter.clone().limit(2)).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|e| e.id == live.id));
        assert!(rows.iter().any(|e| e.id == plain.id));

        let neg_items = db.negentropy_items(filter).await.unwrap();
        assert_eq!(neg_items.len(), 2);
        assert!(!neg_items.iter().any(|(id, _)| *id == expired.id));

        // Direct save of an already-expired event is rejected.
        let expired2 = EventBuilder::new(Kind::TextNote, "already expired")
            .tag(Tag::expiration(Timestamp::from(2_000)))
            .finalize(&alice)
            .unwrap();
        assert_eq!(
            db.save_event(&expired2).await.unwrap(),
            SaveEventStatus::Rejected(RejectedReason::Expired)
        );
    }

    #[tokio::test]
    async fn enforces_out_of_order_nip09_per_tag_validation_and_nip62_vanished_at_bounds() {
        let raw = UnfilteredStubDb::default();
        let alice = Keys::generate();
        let bob = Keys::generate();

        let alice_note = EventBuilder::new(Kind::TextNote, "alice note")
            .custom_created_at(Timestamp::from(1_000))
            .finalize(&alice)
            .unwrap();
        let alice_late_note = EventBuilder::new(Kind::TextNote, "alice late note")
            .custom_created_at(Timestamp::from(1_001))
            .finalize(&alice)
            .unwrap();
        let bob_note = EventBuilder::new(Kind::TextNote, "bob note")
            .custom_created_at(Timestamp::from(1_000))
            .finalize(&bob)
            .unwrap();

        let db = PolicySqliteDatabase::new(raw);
        db.hydrate_from_inner().await;
        db.save_event(&alice_note).await.unwrap();
        db.save_event(&bob_note).await.unwrap();

        // Single kind:5 referencing bob's note (forged/mismatched author), alice's existing note,
        // and alice_late_note (out-of-order, not yet arrived).
        let del = EventBuilder::new(Kind::EventDeletion, "")
            .tags(vec![
                Tag::event(bob_note.id),
                Tag::event(alice_note.id),
                Tag::event(alice_late_note.id),
            ])
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&del).await.unwrap().is_success());

        // Bob's note MUST survive; Alice's existing note MUST be deleted;
        // Alice's out-of-order late note MUST be rejected on later arrival.
        assert!(db.event_by_id(&bob_note.id).await.unwrap().is_some());
        assert!(db.event_by_id(&alice_note.id).await.unwrap().is_none());
        assert_eq!(
            db.save_event(&alice_late_note).await.unwrap(),
            SaveEventStatus::Rejected(RejectedReason::Deleted)
        );

        // NIP-62 vanish at t=2000 rejects pre-vanish events (<= 2000) but ACCEPTS future events (> 2000).
        let vanish = EventBuilder::new(Kind::Custom(62), "bye")
            .custom_created_at(Timestamp::from(2_000))
            .tag(Tag::custom("relay", ["ALL_RELAYS"]))
            .finalize(&bob)
            .unwrap();
        assert!(db.save_event(&vanish).await.unwrap().is_success());
        assert!(db.event_by_id(&bob_note.id).await.unwrap().is_none());

        let bob_old = EventBuilder::new(Kind::TextNote, "old")
            .custom_created_at(Timestamp::from(2_000))
            .finalize(&bob)
            .unwrap();
        assert_eq!(
            db.save_event(&bob_old).await.unwrap(),
            SaveEventStatus::Rejected(RejectedReason::Vanished)
        );

        let bob_future = EventBuilder::new(Kind::TextNote, "returned after vanish")
            .custom_created_at(Timestamp::from(2_001))
            .finalize(&bob)
            .unwrap();
        assert!(db.save_event(&bob_future).await.unwrap().is_success());
        assert!(db.event_by_id(&bob_future.id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn empty_d_tag_a_deletion_does_not_wipe_regular_or_named_addressable_events() {
        let raw = UnfilteredStubDb::default();
        let alice = Keys::generate();
        let pk_hex = alice.public_key().to_hex();

        let regular_note = EventBuilder::new(Kind::TextNote, "regular note")
            .custom_created_at(Timestamp::from(1_000))
            .finalize(&alice)
            .unwrap();
        let named_article = EventBuilder::new(Kind::LongFormTextNote, "named")
            .tag(Tag::identifier("keep-me"))
            .custom_created_at(Timestamp::from(1_000))
            .finalize(&alice)
            .unwrap();
        let empty_d_article = EventBuilder::new(Kind::LongFormTextNote, "empty-d")
            .tag(Tag::identifier(""))
            .custom_created_at(Timestamp::from(1_000))
            .finalize(&alice)
            .unwrap();

        let db = PolicySqliteDatabase::new(raw);
        db.save_event(&regular_note).await.unwrap();
        db.save_event(&named_article).await.unwrap();
        db.save_event(&empty_d_article).await.unwrap();

        // Malicious or malformed kind:5 with `["a", "1:<pk>:"]` and `["a", "30023:<pk>:"]`.
        let del = EventBuilder::new(Kind::EventDeletion, "")
            .custom_created_at(Timestamp::from(2_000))
            .tags(vec![
                Tag::custom("a", [format!("1:{pk_hex}:")]),
                Tag::custom("a", [format!("30023:{pk_hex}:")]),
            ])
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&del).await.unwrap().is_success());

        // Regular kind:1 note and named-d article MUST survive; empty-d article is deleted.
        assert!(
            db.event_by_id(&regular_note.id).await.unwrap().is_some(),
            "regular kind:1 note must not be wiped by an `a` tag deletion"
        );
        assert!(
            db.event_by_id(&named_article.id).await.unwrap().is_some(),
            "addressable event with non-empty d-tag must not be wiped by empty-d `a` tag deletion"
        );
        assert!(
            db.event_by_id(&empty_d_article.id).await.unwrap().is_none(),
            "addressable event with matching empty d-tag must be deleted"
        );
    }
}
