//! Policy-enforcing `NostrDatabase` wrapper for native `NdbDatabase`.
//!
//! `nostr-ndb 0.45.2` declares `event_expiration: false`, `request_to_vanish: false`,
//! and leaves `delete()`/`wipe()` unsupported. This wrapper layers a lightweight
//! SQLite-persisted tombstone & vanish sidecar over `NdbDatabase` so native
//! (Linux desktop & Android) builds honor:
//! - **NIP-09** author-verified event deletions (`kind 5` `e` and `a` tags + `delete(filter)`)
//! - **NIP-40** event expiration (`event.is_expired_at(now)`)
//! - **NIP-62** request-to-vanish (`kind 62` author purge/suppression)
//! - **Local `wipe()`** (monotonic watermark suppressing pre-wipe records)

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use nostr::event::{Event, EventId, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::nips::nip01::Coordinate;
use nostr::types::Timestamp;
use nostr_database::error::Error as DbError;
use nostr_database::{
    DatabaseEventStatus, Features, NostrDatabase, RejectedReason, SaveEventStatus,
};

const KIND_REQUEST_TO_VANISH: u16 = 62;

#[derive(Default, Debug)]
struct PolicyState {
    /// Deleted event IDs mapped to the author pubkey that authorized the deletion
    /// (prevents cross-author deletion forgery per NIP-09).
    deleted_ids: HashMap<EventId, PublicKey>,
    /// Deleted addressable coordinates `(kind, author_pubkey, d_tag)` -> deletion timestamp.
    deleted_coords: HashMap<(u16, PublicKey, String), u64>,
    /// Pubkeys that published a NIP-62 request-to-vanish -> vanish event `created_at`.
    vanished_pubkeys: HashMap<PublicKey, u64>,
    /// Local wipe watermark: events with `created_at <= wiped_before` are suppressed.
    wiped_before: u64,
}

impl PolicyState {
    fn is_event_suppressed(&self, event: &Event, now: Timestamp) -> Option<RejectedReason> {
        if event.is_expired_at(now) {
            return Some(RejectedReason::Expired);
        }
        if self.wiped_before > 0 && event.created_at.as_secs() <= self.wiped_before {
            return Some(RejectedReason::Deleted);
        }
        if let Some(&vanished_at) = self.vanished_pubkeys.get(&event.pubkey) {
            // Keep the vanish event itself if newer, suppress all earlier events from author.
            if event.kind.as_u16() != KIND_REQUEST_TO_VANISH
                && event.created_at.as_secs() <= vanished_at
            {
                return Some(RejectedReason::Vanished);
            }
        }
        if let Some(&deleter) = self.deleted_ids.get(&event.id) {
            if deleter == event.pubkey {
                return Some(RejectedReason::Deleted);
            }
        }
        if let Some(coord) = event.coordinate() {
            let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
            if let Some(&deleted_at) = self.deleted_coords.get(&key) {
                if event.created_at.as_secs() <= deleted_at {
                    return Some(RejectedReason::Deleted);
                }
            }
        }
        None
    }
}

/// Native `NostrDatabase` wrapper enforcing NIP-09, NIP-40, and NIP-62 policies
/// on top of any underlying `NostrDatabase` (such as `NdbDatabase`).
#[derive(Debug)]
pub struct PolicyNdbDatabase<D: NostrDatabase> {
    inner: D,
    state: Arc<RwLock<PolicyState>>,
    /// Optional SQLite sidecar connection for durable tombstone/vanish storage.
    sidecar: Option<Arc<Mutex<rusqlite::Connection>>>,
}

impl<D: NostrDatabase> PolicyNdbDatabase<D> {
    /// Open a policy wrapper backed by an on-disk SQLite sidecar at `sidecar_path`.
    /// Falls back to in-memory policy enforcement if SQLite cannot be opened.
    pub fn open(inner: D, sidecar_path: &Path) -> Self {
        let mut state = PolicyState::default();
        let sidecar = match Self::init_sqlite(sidecar_path, &mut state) {
            Ok(conn) => Some(Arc::new(Mutex::new(conn))),
            Err(e) => {
                log::warn!(
                    "PolicyNdbDatabase sidecar open failed ({e}); running with in-memory policy state"
                );
                None
            }
        };
        Self {
            inner,
            state: Arc::new(RwLock::new(state)),
            sidecar,
        }
    }

    /// Construct an in-memory-only policy wrapper (useful for unit tests).
    #[cfg(test)]
    pub fn in_memory(inner: D) -> Self {
        Self {
            inner,
            state: Arc::new(RwLock::new(PolicyState::default())),
            sidecar: None,
        }
    }

    fn init_sqlite(path: &Path, state: &mut PolicyState) -> Result<rusqlite::Connection, String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = rusqlite::Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS deleted_ids (
                event_id TEXT PRIMARY KEY,
                author_pubkey TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS deleted_coords (
                kind INTEGER NOT NULL,
                author_pubkey TEXT NOT NULL,
                d_tag TEXT NOT NULL,
                deleted_at INTEGER NOT NULL,
                PRIMARY KEY (kind, author_pubkey, d_tag)
            );
            CREATE TABLE IF NOT EXISTS vanished_pubkeys (
                author_pubkey TEXT PRIMARY KEY,
                vanished_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                val INTEGER NOT NULL
            );",
        )
        .map_err(|e| e.to_string())?;

        if let Ok(mut stmt) = conn.prepare("SELECT event_id, author_pubkey FROM deleted_ids") {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            }) {
                for row in rows.flatten() {
                    if let (Ok(id), Ok(pk)) =
                        (EventId::from_hex(&row.0), PublicKey::from_hex(&row.1))
                    {
                        state.deleted_ids.insert(id, pk);
                    }
                }
            }
        }
        if let Ok(mut stmt) =
            conn.prepare("SELECT kind, author_pubkey, d_tag, deleted_at FROM deleted_coords")
        {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, u16>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?.max(0) as u64,
                ))
            }) {
                for row in rows.flatten() {
                    if let Ok(pk) = PublicKey::from_hex(&row.1) {
                        state.deleted_coords.insert((row.0, pk, row.2), row.3);
                    }
                }
            }
        }
        if let Ok(mut stmt) =
            conn.prepare("SELECT author_pubkey, vanished_at FROM vanished_pubkeys")
        {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as u64,
                ))
            }) {
                for row in rows.flatten() {
                    if let Ok(pk) = PublicKey::from_hex(&row.0) {
                        state.vanished_pubkeys.insert(pk, row.1);
                    }
                }
            }
        }
        if let Ok(wiped) = conn.query_row(
            "SELECT val FROM meta WHERE key = 'wiped_before'",
            [],
            |row| Ok(row.get::<_, i64>(0)?.max(0) as u64),
        ) {
            state.wiped_before = wiped;
        }
        Ok(conn)
    }

    fn persist_deleted_id(&self, id: EventId, author: PublicKey) {
        if let Some(ref db) = self.sidecar {
            if let Ok(conn) = db.lock() {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO deleted_ids (event_id, author_pubkey) VALUES (?1, ?2)",
                    rusqlite::params![id.to_hex(), author.to_hex()],
                );
            }
        }
    }

    fn persist_deleted_coord(&self, kind: u16, author: PublicKey, d_tag: &str, deleted_at: u64) {
        if let Some(ref db) = self.sidecar {
            if let Ok(conn) = db.lock() {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO deleted_coords (kind, author_pubkey, d_tag, deleted_at) VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![kind, author.to_hex(), d_tag, deleted_at as i64],
                );
            }
        }
    }

    fn persist_vanish(&self, author: PublicKey, vanished_at: u64) {
        if let Some(ref db) = self.sidecar {
            if let Ok(conn) = db.lock() {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO vanished_pubkeys (author_pubkey, vanished_at) VALUES (?1, ?2)",
                    rusqlite::params![author.to_hex(), vanished_at as i64],
                );
            }
        }
    }

    fn persist_wiped_before(&self, ts: u64) {
        if let Some(ref db) = self.sidecar {
            if let Ok(conn) = db.lock() {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO meta (key, val) VALUES ('wiped_before', ?1)",
                    rusqlite::params![ts as i64],
                );
            }
        }
    }

    fn record_policy_event(&self, event: &Event) {
        if event.kind == Kind::EventDeletion {
            let mut new_ids = Vec::new();
            let mut new_coords = Vec::new();
            for tag in event.tags.iter() {
                match tag.kind() {
                    "e" => {
                        if let Some(id) = tag.content().and_then(|s| EventId::from_hex(s).ok()) {
                            new_ids.push(id);
                        }
                    }
                    "a" => {
                        if let Some(coord) =
                            tag.content().and_then(|s| Coordinate::from_kpi_format(s).ok())
                        {
                            // NIP-09: an author may only delete their own addressable coordinates.
                            if coord.public_key == event.pubkey {
                                new_coords.push((
                                    coord.kind.as_u16(),
                                    coord.public_key,
                                    coord.identifier,
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !new_ids.is_empty() || !new_coords.is_empty() {
                if let Ok(mut st) = self.state.write() {
                    for id in &new_ids {
                        st.deleted_ids.insert(*id, event.pubkey);
                    }
                    let ts = event.created_at.as_secs();
                    for (k, pk, d) in &new_coords {
                        let entry = st.deleted_coords.entry((*k, *pk, d.clone())).or_insert(0);
                        *entry = (*entry).max(ts);
                    }
                }
                for id in new_ids {
                    self.persist_deleted_id(id, event.pubkey);
                }
                let ts = event.created_at.as_secs();
                for (k, pk, d) in new_coords {
                    self.persist_deleted_coord(k, pk, &d, ts);
                }
            }
        } else if event.kind.as_u16() == KIND_REQUEST_TO_VANISH {
            let ts = event.created_at.as_secs();
            if let Ok(mut st) = self.state.write() {
                let entry = st.vanished_pubkeys.entry(event.pubkey).or_insert(0);
                *entry = (*entry).max(ts);
            }
            self.persist_vanish(event.pubkey, ts);
        }
    }
}

impl<D: NostrDatabase + 'static> NostrDatabase for PolicyNdbDatabase<D> {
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
            let now = Timestamp::now();
            if let Ok(st) = self.state.read() {
                if let Some(reason) = st.is_event_suppressed(event, now) {
                    return Ok(SaveEventStatus::Rejected(reason));
                }
            }
            self.record_policy_event(event);
            self.inner.save_event(event).await
        })
    }

    fn check_id<'a>(
        &'a self,
        event_id: &'a EventId,
    ) -> Pin<Box<dyn Future<Output = Result<DatabaseEventStatus, DbError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(event) = self.inner.event_by_id(event_id).await? {
                let now = Timestamp::now();
                if let Ok(st) = self.state.read() {
                    if st.is_event_suppressed(&event, now).is_some() {
                        return Ok(DatabaseEventStatus::Deleted);
                    }
                }
                return Ok(DatabaseEventStatus::Saved);
            }
            if let Ok(st) = self.state.read() {
                if st.deleted_ids.contains_key(event_id) {
                    return Ok(DatabaseEventStatus::Deleted);
                }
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
            let now = Timestamp::now();
            if let Ok(st) = self.state.read() {
                if st.is_event_suppressed(&event, now).is_some() {
                    return Ok(None);
                }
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
            let mut events = self.inner.query(filter).await?;
            let now = Timestamp::now();
            if let Ok(st) = self.state.read() {
                events.retain(|ev| st.is_event_suppressed(ev, now).is_none());
            }
            Ok(events)
        })
    }

    fn delete(
        &self,
        filter: Filter,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
        Box::pin(async move {
            let matching = self.inner.query(filter.clone()).await?;
            let pairs: Vec<(EventId, PublicKey)> =
                matching.into_iter().map(|e| (e.id, e.pubkey)).collect();
            if !pairs.is_empty() {
                if let Ok(mut st) = self.state.write() {
                    for &(id, pk) in &pairs {
                        st.deleted_ids.insert(id, pk);
                    }
                }
                for (id, pk) in pairs {
                    self.persist_deleted_id(id, pk);
                }
            }
            // Underlying NdbDatabase returns Unsupported for delete(); swallow that
            // because the policy sidecar has tombstoned every matching event.
            let _ = self.inner.delete(filter).await;
            Ok(())
        })
    }

    fn wipe(&self) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
        Box::pin(async move {
            let now_secs = Timestamp::now().as_secs();
            if let Ok(mut st) = self.state.write() {
                st.wiped_before = st.wiped_before.max(now_secs);
            }
            self.persist_wiped_before(now_secs);
            let _ = self.inner.wipe().await;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;
    use nostr_memory::MemoryDatabase;

    #[tokio::test]
    async fn enforces_nip09_author_verified_deletion_and_rejects_forgery() {
        let db = PolicyNdbDatabase::in_memory(MemoryDatabase::unbounded());
        let alice = Keys::generate();
        let mallory = Keys::generate();

        let note = EventBuilder::new(Kind::TextNote, "alice post")
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&note).await.unwrap().is_success());

        // Mallory tries to delete Alice's note -> must NOT suppress Alice's note!
        let forged_del = EventBuilder::new(Kind::EventDeletion, "")
            .tag(Tag::event(note.id))
            .finalize(&mallory)
            .unwrap();
        let _ = db.save_event(&forged_del).await.unwrap();
        assert!(
            db.event_by_id(&note.id).await.unwrap().is_some(),
            "cross-author deletion forgery must not hide victim's event"
        );

        // Alice deletes her own note -> suppressed from event_by_id and query!
        let valid_del = EventBuilder::new(Kind::EventDeletion, "")
            .tag(Tag::event(note.id))
            .finalize(&alice)
            .unwrap();
        let _ = db.save_event(&valid_del).await.unwrap();
        assert!(db.event_by_id(&note.id).await.unwrap().is_none());
        let queried = db
            .query(Filter::new().author(alice.public_key()).kind(Kind::TextNote))
            .await
            .unwrap();
        assert!(queried.is_empty());
    }

    #[tokio::test]
    async fn enforces_nip40_expiration_and_nip62_vanish() {
        let db = PolicyNdbDatabase::in_memory(MemoryDatabase::unbounded());
        let alice = Keys::generate();

        // Expired NIP-40 event is rejected on save.
        let expired = EventBuilder::new(Kind::TextNote, "ephemeral")
            .tag(Tag::expiration(Timestamp::from(1000)))
            .finalize(&alice)
            .unwrap();
        assert_eq!(
            db.save_event(&expired).await.unwrap(),
            SaveEventStatus::Rejected(RejectedReason::Expired)
        );

        // Regular event saved, then NIP-62 vanish suppresses it.
        let past_ts = Timestamp::now().as_secs().saturating_sub(10);
        let note = EventBuilder::new(Kind::TextNote, "before vanish")
            .custom_created_at(Timestamp::from(past_ts))
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&note).await.unwrap().is_success());

        let vanish = EventBuilder::new(Kind::Custom(KIND_REQUEST_TO_VANISH), "goodbye")
            .tag(Tag::custom("relay", ["ALL_RELAYS"]))
            .finalize(&alice)
            .unwrap();
        let _ = db.save_event(&vanish).await.unwrap();
        assert!(db.event_by_id(&note.id).await.unwrap().is_none());
    }
}
