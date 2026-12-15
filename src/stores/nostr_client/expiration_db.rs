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
use std::pin::Pin;

use nostr::event::{Event, EventId};
use nostr::filter::Filter;
use nostr::types::Timestamp;
use nostr_database::error::Error as DbError;
use nostr_database::{
    DatabaseEventStatus, Features, NostrDatabase, RejectedReason, SaveEventStatus,
};

/// `NostrDatabase` decorator enforcing NIP-40 `event.is_expired_at(now)` on
/// saves, point reads, ID checks, counts, and bounded queries.
#[derive(Debug)]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub struct ExpirationFilterDatabase<D: NostrDatabase> {
    inner: D,
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
impl<D: NostrDatabase> ExpirationFilterDatabase<D> {
    pub fn new(inner: D) -> Self {
        Self { inner }
    }

    #[inline]
    fn current_timestamp() -> Timestamp {
        Timestamp::from(crate::platform::timestamp::now_secs())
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
            self.inner.save_event(event).await
        })
    }

    fn check_id<'a>(
        &'a self,
        event_id: &'a EventId,
    ) -> Pin<Box<dyn Future<Output = Result<DatabaseEventStatus, DbError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(event) = self.inner.event_by_id(event_id).await? {
                if event.is_expired_at(Self::current_timestamp()) {
                    return Ok(DatabaseEventStatus::Deleted);
                }
                return Ok(DatabaseEventStatus::Saved);
            }
            self.inner.check_id(event_id).await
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
                return Ok(None);
            }
            Ok(Some(event))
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
        self.inner.delete(filter)
    }

    fn wipe(&self) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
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
            _filter: Filter,
        ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
            Box::pin(async move { Ok(()) })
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

        let db = ExpirationFilterDatabase::new(raw);
        assert!(db.features().event_expiration);
        assert!(db.event_by_id(&expired.id).await.unwrap().is_none());
        assert_eq!(
            db.check_id(&expired.id).await.unwrap(),
            DatabaseEventStatus::Deleted
        );
        assert!(db.event_by_id(&live.id).await.unwrap().is_some());
        assert_eq!(
            db.check_id(&live.id).await.unwrap(),
            DatabaseEventStatus::Saved
        );

        let filter = Filter::new().author(alice.public_key()).kind(Kind::TextNote);
        assert_eq!(db.count(filter.clone()).await.unwrap(), 1);
        let rows = db.query(filter.limit(1)).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows.iter().any(|e| e.id == live.id));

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
