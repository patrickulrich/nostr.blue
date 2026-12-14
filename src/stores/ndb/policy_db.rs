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

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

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

static ACTIVE_POLICY_STATE: OnceLock<RwLock<Option<Arc<RwLock<PolicyState>>>>> = OnceLock::new();

/// Check whether `event` is suppressed by the active native `PolicyNdbDatabase`
/// sidecar (NIP-09 deletion, NIP-40 expiration, NIP-62 vanish, or pre-wipe
/// suppression). Used by direct `nostrdb` bridge readers (`ndb/mod.rs`,
/// `fetching::fetch_events_ndb_first`) so suppressed rows never bypass policy.
pub fn is_event_suppressed_by_policy(event: &Event) -> bool {
    let now = Timestamp::now();
    if event.is_expired_at(now) {
        return true;
    }
    let Some(state_arc) = ACTIVE_POLICY_STATE
        .get()
        .and_then(|slot| slot.read().ok().and_then(|g| g.clone()))
    else {
        return false;
    };
    state_arc
        .read()
        .ok()
        .is_some_and(|st| st.is_event_suppressed(event, now).is_some())
}

#[derive(Default, Debug)]
struct PolicyState {
    /// Deleted event IDs mapped to the set of author pubkeys that authorized
    /// the deletion (prevents cross-author deletion forgery per NIP-09, and
    /// allows multiple deleters for an ID without overwriting the real author).
    deleted_ids: HashMap<EventId, HashSet<PublicKey>>,
    /// Deleted addressable coordinates `(kind, author_pubkey, d_tag)` -> deletion timestamp.
    deleted_coords: HashMap<(u16, PublicKey, String), u64>,
    /// Pubkeys that published a NIP-62 request-to-vanish -> vanish event `created_at`.
    vanished_pubkeys: HashMap<PublicKey, u64>,
    /// Event IDs present at the time `wipe()` was called. Cleared for any ID
    /// explicitly re-saved after the wipe so historical events from relays can
    /// always be re-ingested (never blackholed by `created_at`).
    wiped_ids: HashSet<EventId>,
}

impl PolicyState {
    fn is_event_suppressed(&self, event: &Event, now: Timestamp) -> Option<RejectedReason> {
        if event.is_expired_at(now) {
            return Some(RejectedReason::Expired);
        }
        if self.wiped_ids.contains(&event.id) {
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
        if let Some(deleters) = self.deleted_ids.get(&event.id) {
            if deleters.contains(&event.pubkey) {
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

    fn is_event_rejected_for_save(&self, event: &Event, now: Timestamp) -> Option<RejectedReason> {
        // Explicit re-saves after `wipe()` are allowed (only NIP-09/40/62 reject saves).
        if event.is_expired_at(now) {
            return Some(RejectedReason::Expired);
        }
        if let Some(&vanished_at) = self.vanished_pubkeys.get(&event.pubkey) {
            if event.kind.as_u16() != KIND_REQUEST_TO_VANISH
                && event.created_at.as_secs() <= vanished_at
            {
                return Some(RejectedReason::Vanished);
            }
        }
        if let Some(deleters) = self.deleted_ids.get(&event.id) {
            if deleters.contains(&event.pubkey) {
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
        let state_arc = Arc::new(RwLock::new(state));
        if let Ok(mut slot) = ACTIVE_POLICY_STATE.get_or_init(|| RwLock::new(None)).write() {
            *slot = Some(state_arc.clone());
        }
        Self {
            inner,
            state: state_arc,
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
            CREATE TABLE IF NOT EXISTS deleted_ids_v2 (
                event_id TEXT NOT NULL,
                author_pubkey TEXT NOT NULL,
                PRIMARY KEY (event_id, author_pubkey)
            );
            INSERT OR IGNORE INTO deleted_ids_v2 (event_id, author_pubkey)
                SELECT event_id, author_pubkey FROM deleted_ids;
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
            );
            DELETE FROM meta WHERE key = 'wiped_before';",
        )
        .map_err(|e| e.to_string())?;

        if let Ok(mut stmt) = conn.prepare("SELECT event_id, author_pubkey FROM deleted_ids_v2") {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            }) {
                for row in rows.flatten() {
                    if let (Ok(id), Ok(pk)) =
                        (EventId::from_hex(&row.0), PublicKey::from_hex(&row.1))
                    {
                        state.deleted_ids.entry(id).or_default().insert(pk);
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
        Ok(conn)
    }

    fn persist_deleted_ids_bg(&self, pairs: Vec<(EventId, PublicKey)>) {
        let Some(db) = self.sidecar.clone() else {
            return;
        };
        if pairs.is_empty() {
            return;
        }
        tokio::task::spawn_blocking(move || {
            if let Ok(conn) = db.lock() {
                for (id, author) in pairs {
                    let _ = conn.execute(
                        "INSERT OR IGNORE INTO deleted_ids_v2 (event_id, author_pubkey) VALUES (?1, ?2)",
                        rusqlite::params![id.to_hex(), author.to_hex()],
                    );
                }
            }
        });
    }

    fn persist_deleted_coords_bg(&self, coords: Vec<(u16, PublicKey, String)>, deleted_at: u64) {
        let Some(db) = self.sidecar.clone() else {
            return;
        };
        if coords.is_empty() {
            return;
        }
        tokio::task::spawn_blocking(move || {
            if let Ok(conn) = db.lock() {
                for (kind, author, d_tag) in coords {
                    let _ = conn.execute(
                        "INSERT OR REPLACE INTO deleted_coords (kind, author_pubkey, d_tag, deleted_at) VALUES (?1, ?2, ?3, ?4)",
                        rusqlite::params![kind, author.to_hex(), d_tag, deleted_at as i64],
                    );
                }
            }
        });
    }

    fn persist_vanish_bg(&self, author: PublicKey, vanished_at: u64) {
        let Some(db) = self.sidecar.clone() else {
            return;
        };
        tokio::task::spawn_blocking(move || {
            if let Ok(conn) = db.lock() {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO vanished_pubkeys (author_pubkey, vanished_at) VALUES (?1, ?2)",
                    rusqlite::params![author.to_hex(), vanished_at as i64],
                );
            }
        });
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
                let ts = event.created_at.as_secs();
                if let Ok(mut st) = self.state.write() {
                    for id in &new_ids {
                        st.deleted_ids.entry(*id).or_default().insert(event.pubkey);
                    }
                    for (k, pk, d) in &new_coords {
                        let entry = st.deleted_coords.entry((*k, *pk, d.clone())).or_insert(0);
                        *entry = (*entry).max(ts);
                    }
                }
                let id_pairs: Vec<(EventId, PublicKey)> =
                    new_ids.into_iter().map(|id| (id, event.pubkey)).collect();
                self.persist_deleted_ids_bg(id_pairs);
                self.persist_deleted_coords_bg(new_coords, ts);
            }
        } else if event.kind.as_u16() == KIND_REQUEST_TO_VANISH {
            let ts = event.created_at.as_secs();
            if let Ok(mut st) = self.state.write() {
                let entry = st.vanished_pubkeys.entry(event.pubkey).or_insert(0);
                *entry = (*entry).max(ts);
            }
            self.persist_vanish_bg(event.pubkey, ts);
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
            if let Ok(mut st) = self.state.write() {
                if let Some(reason) = st.is_event_rejected_for_save(event, now) {
                    return Ok(SaveEventStatus::Rejected(reason));
                }
                // An explicit post-wipe save re-admits this event ID cleanly.
                st.wiped_ids.remove(&event.id);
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
            // Do NOT return `Deleted` purely from `deleted_ids.contains_key`
            // when the event is uncached: we do not know the target event's
            // author yet, so returning `Deleted` here would allow any attacker
            // to censor uncached events via forged cross-author `kind: 5`.
            // `save_event()` enforces the author-verified NIP-09 check once the
            // full event arrives.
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
            let requested_limit = filter.limit;
            let mut inner_filter = filter;
            if requested_limit.is_some() {
                // Fetch without premature limit truncation so suppressed rows
                // do not starve valid results, then truncate to `requested_limit`
                // after filtering (`Event` orders newest-first in `BTreeSet`).
                inner_filter.limit = None;
            }
            let mut events = self.inner.query(inner_filter).await?;
            let now = Timestamp::now();
            if let Ok(st) = self.state.read() {
                events.retain(|ev| st.is_event_suppressed(ev, now).is_none());
            }
            if let Some(limit) = requested_limit {
                if events.len() > limit {
                    events = events.into_iter().take(limit).collect();
                }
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
                        st.deleted_ids.entry(id).or_default().insert(pk);
                    }
                }
                self.persist_deleted_ids_bg(pairs);
            }
            // Underlying NdbDatabase returns Unsupported for delete(); swallow that
            // because the policy sidecar has tombstoned every matching event.
            let _ = self.inner.delete(filter).await;
            Ok(())
        })
    }

    fn wipe(&self) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
        Box::pin(async move {
            // Snapshot currently-present event IDs to suppress them if the
            // underlying backend (`NdbDatabase`) ignores `wipe()`, without
            // setting a `created_at` watermark that would permanently blackhole
            // historical events fetched from relays later.
            let existing_ids: Vec<EventId> = self
                .inner
                .query(Filter::new())
                .await
                .map(|set| set.into_iter().map(|e| e.id).collect())
                .unwrap_or_default();
            if let Ok(mut st) = self.state.write() {
                st.wiped_ids.extend(existing_ids);
            }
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

    #[tokio::test]
    async fn forged_kind5_before_target_event_cannot_censor_victim() {
        let db = PolicyNdbDatabase::in_memory(MemoryDatabase::unbounded());
        let alice = Keys::generate();
        let mallory = Keys::generate();

        let note = EventBuilder::new(Kind::TextNote, "victim post")
            .finalize(&alice)
            .unwrap();
        // Mallory publishes a forged kind-5 BEFORE Alice's note is ever cached.
        let forged_del = EventBuilder::new(Kind::EventDeletion, "")
            .tag(Tag::event(note.id))
            .finalize(&mallory)
            .unwrap();
        let _ = db.save_event(&forged_del).await.unwrap();

        // check_id MUST NOT report Deleted for an uncached event!
        assert_eq!(
            db.check_id(&note.id).await.unwrap(),
            DatabaseEventStatus::NotExistent
        );
        // Saving Alice's note afterwards MUST succeed!
        assert!(db.save_event(&note).await.unwrap().is_success());
        assert!(db.event_by_id(&note.id).await.unwrap().is_some());

        // Now Alice legitimately deletes her own note (coexisting with Mallory's entry).
        let alice_del = EventBuilder::new(Kind::EventDeletion, "")
            .tag(Tag::event(note.id))
            .finalize(&alice)
            .unwrap();
        let _ = db.save_event(&alice_del).await.unwrap();
        assert_eq!(
            db.check_id(&note.id).await.unwrap(),
            DatabaseEventStatus::Deleted
        );
        assert!(db.event_by_id(&note.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn wipe_clears_existing_events_without_blackholing_historical_saves() {
        let db = PolicyNdbDatabase::in_memory(MemoryDatabase::unbounded());
        let alice = Keys::generate();
        let old_ts = Timestamp::from(1_700_000_000);

        let before = EventBuilder::new(Kind::TextNote, "pre-wipe")
            .custom_created_at(old_ts)
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&before).await.unwrap().is_success());

        db.wipe().await.unwrap();
        assert!(db.event_by_id(&before.id).await.unwrap().is_none());

        // Historical events saved AFTER wipe MUST be accepted and queryable!
        let historical = EventBuilder::new(Kind::TextNote, "post-wipe historical")
            .custom_created_at(Timestamp::from(1_690_000_000))
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&historical).await.unwrap().is_success());
        assert!(db.event_by_id(&historical.id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn query_with_limit_does_not_starve_on_deleted_newest_rows() {
        let db = PolicyNdbDatabase::in_memory(MemoryDatabase::unbounded());
        let alice = Keys::generate();

        let n1 = EventBuilder::new(Kind::TextNote, "n1")
            .custom_created_at(Timestamp::from(100))
            .finalize(&alice)
            .unwrap();
        let n2 = EventBuilder::new(Kind::TextNote, "n2")
            .custom_created_at(Timestamp::from(200))
            .finalize(&alice)
            .unwrap();
        let n3 = EventBuilder::new(Kind::TextNote, "n3")
            .custom_created_at(Timestamp::from(300))
            .finalize(&alice)
            .unwrap();
        for n in [&n1, &n2, &n3] {
            db.save_event(n).await.unwrap();
        }
        // Delete the newest note n3
        let del = EventBuilder::new(Kind::EventDeletion, "")
            .tag(Tag::event(n3.id))
            .finalize(&alice)
            .unwrap();
        db.save_event(&del).await.unwrap();

        let res = db
            .query(Filter::new().author(alice.public_key()).kind(Kind::TextNote).limit(2))
            .await
            .unwrap();
        assert_eq!(res.len(), 2);
        assert!(res.iter().any(|e| e.id == n1.id));
        assert!(res.iter().any(|e| e.id == n2.id));
    }
}
