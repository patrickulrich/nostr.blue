//! Thin NIP-40 event-expiration enforcing wrapper over any `NostrDatabase`.
//!
//! `nostr-sqlite 0.45` declares `event_expiration: false`, meaning events saved
//! with a future NIP-40 `["expiration", "<ts>"]` tag continue to be returned by
//! `event_by_id`, `query`, `count`, and `check_id` after their expiration time
//! passes. Wrapping the Web `NostrSqlite` backend with
//! [`ExpirationFilterDatabase`] brings Web into full NIP-40 parity with native
//! `PolicyNdbDatabase`.

use std::collections::BTreeSet;
use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Mutex;

use lru::LruCache;
use nostr::event::{Event, EventId};
use nostr::filter::Filter;
use nostr::types::Timestamp;
use nostr_database::error::Error as DbError;
use nostr_database::{
    DatabaseEventStatus, Features, NostrDatabase, RejectedReason, SaveEventStatus,
};

const NON_EXPIRING_LRU_CAP: usize = 16_384;

/// `NostrDatabase` decorator enforcing NIP-40 `event.is_expired_at(now)` on
/// saves, point reads, ID checks, counts, and bounded queries.
#[derive(Debug)]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub struct ExpirationFilterDatabase<D: NostrDatabase> {
    inner: D,
    /// Bounded set of event IDs verified to have NO NIP-40 `expiration` tag,
    /// allowing `check_id()` to return `Saved` without a second DB fetch.
    non_expiring_ids: Mutex<LruCache<EventId, ()>>,
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
impl<D: NostrDatabase> ExpirationFilterDatabase<D> {
    pub fn new(inner: D) -> Self {
        Self {
            inner,
            non_expiring_ids: Mutex::new(LruCache::new(
                NonZeroUsize::new(NON_EXPIRING_LRU_CAP).expect("non-zero LRU cap"),
            )),
        }
    }

    #[inline]
    fn current_timestamp() -> Timestamp {
        Timestamp::from(crate::platform::timestamp::now_secs())
    }

    #[inline]
    fn is_cached_non_expiring(&self, event_id: &EventId) -> bool {
        self.non_expiring_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek(event_id)
            .is_some()
    }

    #[inline]
    fn remember_non_expiring(&self, event: &Event) {
        if event.tags.expiration().is_none() {
            self.non_expiring_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .put(event.id, ());
        }
    }

    #[inline]
    fn clear_non_expiring_cache(&self) {
        self.non_expiring_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

impl<D: NostrDatabase + 'static> NostrDatabase for ExpirationFilterDatabase<D> {
    fn backend(&self) -> &'static str {
        self.inner.backend()
    }

    fn features(&self) -> Features {
        let mut f = self.inner.features();
        f.event_expiration = true;
        f
    }

    fn save_event<'a>(
        &'a self,
        event: &'a Event,
    ) -> Pin<Box<dyn Future<Output = Result<SaveEventStatus, DbError>> + Send + 'a>> {
        Box::pin(async move {
            let now = Self::current_timestamp();
            if event.is_expired_at(now) {
                return Ok(SaveEventStatus::Rejected(RejectedReason::Expired));
            }
            let status = self.inner.save_event(event).await?;
            if status.is_success() {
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
            // Check inner ID existence FIRST so cache misses (the hot path for
            // newly arriving events) pay only one lightweight lookup instead of
            // attempting a full event deserialization.
            let status = self.inner.check_id(event_id).await?;
            if status != DatabaseEventStatus::Saved {
                return Ok(status);
            }
            if self.is_cached_non_expiring(event_id) {
                return Ok(DatabaseEventStatus::Saved);
            }
            if let Some(event) = self.inner.event_by_id(event_id).await? {
                if event.is_expired_at(Self::current_timestamp()) {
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
            if event.is_expired_at(Self::current_timestamp()) {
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
        // `nostr-sqlite 0.45.2` already filters NIP-40 expiration directly inside
        // `negentropy_items` without full event construction, and the default
        // `NostrDatabase` impl also enforces expiration.
        self.inner.negentropy_items(filter)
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
            let now = Self::current_timestamp();
            let Some(limit) = filter.limit else {
                let mut events = self.inner.query(filter).await?;
                events.retain(|ev| !ev.is_expired_at(now));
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
                events.retain(|ev| !ev.is_expired_at(now));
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
}
