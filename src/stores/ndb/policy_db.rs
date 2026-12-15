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
const MAX_DELETED_IDS: usize = 50_000;
const MAX_DELETED_COORDS: usize = 10_000;
const MAX_VANISHED_PUBKEYS: usize = 10_000;
const MAX_WIPED_IDS: usize = 100_000;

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
    fn insert_deleted_id(&mut self, id: EventId, author: PublicKey) {
        if !self.deleted_ids.contains_key(&id)
            && self.deleted_ids.len() >= MAX_DELETED_IDS
            && let Some(victim) = self.deleted_ids.keys().next().copied()
        {
            self.deleted_ids.remove(&victim);
        }
        self.deleted_ids.entry(id).or_default().insert(author);
    }

    fn insert_deleted_coord(&mut self, key: (u16, PublicKey, String), ts: u64) {
        if !self.deleted_coords.contains_key(&key)
            && self.deleted_coords.len() >= MAX_DELETED_COORDS
            && let Some(victim) = self
                .deleted_coords
                .iter()
                .min_by_key(|(_, t)| **t)
                .map(|(k, _)| k.clone())
        {
            self.deleted_coords.remove(&victim);
        }
        let entry = self.deleted_coords.entry(key).or_insert(0);
        *entry = (*entry).max(ts);
    }

    fn insert_vanished_pubkey(&mut self, author: PublicKey, ts: u64) {
        if !self.vanished_pubkeys.contains_key(&author)
            && self.vanished_pubkeys.len() >= MAX_VANISHED_PUBKEYS
            && let Some(victim) = self
                .vanished_pubkeys
                .iter()
                .min_by_key(|(_, t)| **t)
                .map(|(k, _)| *k)
        {
            self.vanished_pubkeys.remove(&victim);
        }
        let entry = self.vanished_pubkeys.entry(author).or_insert(0);
        *entry = (*entry).max(ts);
    }

    fn insert_wiped_id(&mut self, id: EventId) {
        if !self.wiped_ids.contains(&id)
            && self.wiped_ids.len() >= MAX_WIPED_IDS
            && let Some(victim) = self.wiped_ids.iter().next().copied()
        {
            self.wiped_ids.remove(&victim);
        }
        self.wiped_ids.insert(id);
    }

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
        if let Some(deleters) = self.deleted_ids.get(&event.id)
            && deleters.contains(&event.pubkey) {
                return Some(RejectedReason::Deleted);
            }
        if let Some(coord) = event.coordinate() {
            let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
            if let Some(&deleted_at) = self.deleted_coords.get(&key)
                && event.created_at.as_secs() <= deleted_at {
                    return Some(RejectedReason::Deleted);
                }
        }
        None
    }

    fn is_event_rejected_for_save(&self, event: &Event, now: Timestamp) -> Option<RejectedReason> {
        // Explicit re-saves after `wipe()` are allowed (only NIP-09/40/62 reject saves).
        if event.is_expired_at(now) {
            return Some(RejectedReason::Expired);
        }
        if let Some(&vanished_at) = self.vanished_pubkeys.get(&event.pubkey)
            && event.kind.as_u16() != KIND_REQUEST_TO_VANISH
                && event.created_at.as_secs() <= vanished_at
            {
                return Some(RejectedReason::Vanished);
            }
        if let Some(deleters) = self.deleted_ids.get(&event.id)
            && deleters.contains(&event.pubkey) {
                return Some(RejectedReason::Deleted);
            }
        if let Some(coord) = event.coordinate() {
            let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
            if let Some(&deleted_at) = self.deleted_coords.get(&key)
                && event.created_at.as_secs() <= deleted_at {
                    return Some(RejectedReason::Deleted);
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
    /// If a prior session called [`NostrDatabase::wipe`], delete the on-disk
    /// `nostrdb` directory BEFORE opening LMDB so wiped data is reclaimed from
    /// disk rather than only suppressed in memory, then clear the pending flag.
    pub fn apply_pending_wipe_before_open(ndb_dir: &Path, sidecar_path: &Path) {
        if !sidecar_path.exists() {
            return;
        }
        let Ok(conn) = rusqlite::Connection::open(sidecar_path) else {
            return;
        };
        let pending: i64 = conn
            .query_row(
                "SELECT val FROM meta WHERE key = 'wipe_pending'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        if pending != 1 {
            return;
        }
        let removed = match std::fs::remove_dir_all(ndb_dir) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => {
                log::warn!(
                    "PolicyNdbDatabase: failed to delete NDB dir during pending wipe ({e}); keeping persisted wiped_ids"
                );
                false
            }
        };
        if removed {
            let _ = conn.execute_batch(
                "DELETE FROM wiped_ids;
                 INSERT INTO meta (key, val) VALUES ('wipe_pending', 0)
                 ON CONFLICT(key) DO UPDATE SET val = 0;",
            );
            log::info!("PolicyNdbDatabase: completed pending on-disk NDB wipe");
        }
    }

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
            "PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            CREATE TABLE IF NOT EXISTS deleted_ids (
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
            CREATE TABLE IF NOT EXISTS wiped_ids (
                event_id TEXT PRIMARY KEY
            );
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                val INTEGER NOT NULL
            );
            DELETE FROM meta WHERE key = 'wiped_before';",
        )
        .map_err(|e| e.to_string())?;

        if let Ok(mut stmt) = conn.prepare(
            "SELECT event_id, author_pubkey FROM deleted_ids_v2 ORDER BY rowid DESC LIMIT ?1",
        ) && let Ok(rows) = stmt.query_map([MAX_DELETED_IDS as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) {
            for row in rows.flatten() {
                if let (Ok(id), Ok(pk)) =
                    (EventId::from_hex(&row.0), PublicKey::from_hex(&row.1))
                {
                    state.insert_deleted_id(id, pk);
                }
            }
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT kind, author_pubkey, d_tag, deleted_at FROM deleted_coords ORDER BY deleted_at DESC LIMIT ?1",
        ) && let Ok(rows) = stmt.query_map([MAX_DELETED_COORDS as i64], |row| {
            Ok((
                row.get::<_, u16>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?.max(0) as u64,
            ))
        }) {
            for row in rows.flatten() {
                if let Ok(pk) = PublicKey::from_hex(&row.1) {
                    state.insert_deleted_coord((row.0, pk, row.2), row.3);
                }
            }
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT author_pubkey, vanished_at FROM vanished_pubkeys ORDER BY vanished_at DESC LIMIT ?1",
        ) && let Ok(rows) = stmt.query_map([MAX_VANISHED_PUBKEYS as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as u64,
            ))
        }) {
            for row in rows.flatten() {
                if let Ok(pk) = PublicKey::from_hex(&row.0) {
                    state.insert_vanished_pubkey(pk, row.1);
                }
            }
        }
        if let Ok(mut stmt) =
            conn.prepare("SELECT event_id FROM wiped_ids ORDER BY rowid DESC LIMIT ?1")
            && let Ok(rows) = stmt.query_map([MAX_WIPED_IDS as i64], |row| row.get::<_, String>(0))
        {
            for row in rows.flatten() {
                if let Ok(id) = EventId::from_hex(&row) {
                    state.insert_wiped_id(id);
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
            if let Ok(mut conn) = db.lock()
                && let Ok(tx) = conn.transaction()
            {
                for (id, author) in pairs {
                    let _ = tx.execute(
                        "INSERT OR IGNORE INTO deleted_ids_v2 (event_id, author_pubkey) VALUES (?1, ?2)",
                        rusqlite::params![id.to_hex(), author.to_hex()],
                    );
                }
                let _ = tx.commit();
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
            if let Ok(mut conn) = db.lock()
                && let Ok(tx) = conn.transaction()
            {
                for (kind, author, d_tag) in coords {
                    let _ = tx.execute(
                        "INSERT INTO deleted_coords (kind, author_pubkey, d_tag, deleted_at)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(kind, author_pubkey, d_tag)
                         DO UPDATE SET deleted_at = MAX(deleted_coords.deleted_at, excluded.deleted_at)",
                        rusqlite::params![kind, author.to_hex(), d_tag, deleted_at as i64],
                    );
                }
                let _ = tx.commit();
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
                    "INSERT INTO vanished_pubkeys (author_pubkey, vanished_at)
                     VALUES (?1, ?2)
                     ON CONFLICT(author_pubkey)
                     DO UPDATE SET vanished_at = MAX(vanished_pubkeys.vanished_at, excluded.vanished_at)",
                    rusqlite::params![author.to_hex(), vanished_at as i64],
                );
            }
        });
    }

    fn remove_wiped_id_bg(&self, id: EventId) {
        let Some(db) = self.sidecar.clone() else {
            return;
        };
        tokio::task::spawn_blocking(move || {
            if let Ok(conn) = db.lock() {
                let _ = conn.execute(
                    "DELETE FROM wiped_ids WHERE event_id = ?1",
                    rusqlite::params![id.to_hex()],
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
                        st.insert_deleted_id(*id, event.pubkey);
                    }
                    for (k, pk, d) in &new_coords {
                        st.insert_deleted_coord((*k, *pk, d.clone()), ts);
                    }
                }
                let id_pairs: Vec<(EventId, PublicKey)> =
                    new_ids.into_iter().map(|id| (id, event.pubkey)).collect();
                self.persist_deleted_ids_bg(id_pairs);
                self.persist_deleted_coords_bg(new_coords, ts);
            }
        } else if event.kind.as_u16() == KIND_REQUEST_TO_VANISH {
            // NIP-62: only global vanish requests (`["relay", "ALL_RELAYS"]`)
            // suppress an author's events in the local client database; single-relay
            // vanish requests apply only to the specifically named relay(s).
            if !nostr::nips::nip62::is_valid_vanish_request_for_relay(event.tags.as_slice(), None) {
                return;
            }
            let ts = event.created_at.as_secs();
            if let Ok(mut st) = self.state.write() {
                st.insert_vanished_pubkey(event.pubkey, ts);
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
            let mut removed_from_wiped = false;
            if let Ok(mut st) = self.state.write() {
                if let Some(reason) = st.is_event_rejected_for_save(event, now) {
                    return Ok(SaveEventStatus::Rejected(reason));
                }
                // An explicit post-wipe save re-admits this event ID cleanly.
                removed_from_wiped = st.wiped_ids.remove(&event.id);
            }
            if removed_from_wiped {
                self.remove_wiped_id_bg(event.id);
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
                if let Ok(st) = self.state.read()
                    && st.is_event_suppressed(&event, now).is_some() {
                        return Ok(DatabaseEventStatus::Deleted);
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
            if let Ok(st) = self.state.read()
                && st.is_event_suppressed(&event, now).is_some() {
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
            let now = Timestamp::now();
            let Some(limit) = filter.limit else {
                let mut events = self.inner.query(filter).await?;
                if let Ok(st) = self.state.read() {
                    events.retain(|ev| st.is_event_suppressed(ev, now).is_none());
                }
                return Ok(events);
            };
            if limit == 0 {
                return Ok(BTreeSet::new());
            }

            // Adaptive over-fetch ladder: avoid stripping `limit` outright
            // (which forces nostrdb to materialize up to 10,000+ rows on every
            // bounded query) while escalating smoothly when suppressed newest
            // rows reduce the filtered batch below `limit`.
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
                if let Ok(st) = self.state.read() {
                    events.retain(|ev| st.is_event_suppressed(ev, now).is_none());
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
        Box::pin(async move {
            let matching = self.inner.query(filter.clone()).await?;
            let pairs: Vec<(EventId, PublicKey)> =
                matching.into_iter().map(|e| (e.id, e.pubkey)).collect();
            if !pairs.is_empty() {
                if let Ok(mut st) = self.state.write() {
                    for &(id, pk) in &pairs {
                        st.insert_deleted_id(id, pk);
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
            // underlying backend (`NdbDatabase`) ignores `wipe()`, AND set the
            // persistent `wipe_pending` flag in SQLite so the next cold start
            // deletes the on-disk `nostr-blue-ndb/` LMDB directory cleanly.
            let existing_ids: Vec<EventId> = self
                .inner
                .query(Filter::new())
                .await
                .map(|set| set.into_iter().map(|e| e.id).collect())
                .unwrap_or_default();
            if let Ok(mut st) = self.state.write() {
                for &id in &existing_ids {
                    st.insert_wiped_id(id);
                }
            }
            if let Some(db) = self.sidecar.clone() {
                let ids_to_persist = existing_ids;
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(mut conn) = db.lock()
                        && let Ok(tx) = conn.transaction()
                    {
                        let _ = tx.execute(
                            "INSERT INTO meta (key, val) VALUES ('wipe_pending', 1)
                             ON CONFLICT(key) DO UPDATE SET val = 1",
                            [],
                        );
                        for id in ids_to_persist.iter().take(MAX_WIPED_IDS) {
                            let _ = tx.execute(
                                "INSERT OR IGNORE INTO wiped_ids (event_id) VALUES (?1)",
                                rusqlite::params![id.to_hex()],
                            );
                        }
                        let _ = tx.commit();
                    }
                })
                .await;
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

    #[tokio::test]
    async fn single_relay_nip62_vanish_does_not_suppress_locally() {
        let db = PolicyNdbDatabase::in_memory(MemoryDatabase::unbounded());
        let alice = Keys::generate();

        let past_ts = Timestamp::now().as_secs().saturating_sub(10);
        let note = EventBuilder::new(Kind::TextNote, "keep me")
            .custom_created_at(Timestamp::from(past_ts))
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&note).await.unwrap().is_success());

        // Single-relay vanish does NOT carry `["relay", "ALL_RELAYS"]`.
        let single_relay_vanish =
            EventBuilder::new(Kind::Custom(KIND_REQUEST_TO_VANISH), "leaving one relay")
                .tag(Tag::custom("relay", ["wss://one-relay.example.com"]))
                .finalize(&alice)
                .unwrap();
        let _ = db.save_event(&single_relay_vanish).await.unwrap();
        assert!(
            db.event_by_id(&note.id).await.unwrap().is_some(),
            "single-relay NIP-62 vanish must not wipe local cache globally"
        );
    }

    #[tokio::test]
    async fn adaptive_overfetch_escalates_past_large_deleted_prefix() {
        let db = PolicyNdbDatabase::in_memory(MemoryDatabase::unbounded());
        let alice = Keys::generate();

        // Save 80 notes; delete the newest 75 so the first adaptive window (34)
        // returns 0 valid rows and must escalate to reach the oldest 5.
        let mut ids = Vec::new();
        for i in 0..80u64 {
            let note = EventBuilder::new(Kind::TextNote, format!("n{i}"))
                .custom_created_at(Timestamp::from(1_000 + i))
                .finalize(&alice)
                .unwrap();
            db.save_event(&note).await.unwrap();
            ids.push(note.id);
        }
        let del_tags: Vec<Tag> = ids[5..].iter().map(|id| Tag::event(*id)).collect();
        let del = EventBuilder::new(Kind::EventDeletion, "")
            .tags(del_tags)
            .finalize(&alice)
            .unwrap();
        db.save_event(&del).await.unwrap();

        let res = db
            .query(Filter::new().author(alice.public_key()).kind(Kind::TextNote).limit(5))
            .await
            .unwrap();
        assert_eq!(res.len(), 5);
        for id in &ids[..5] {
            assert!(res.iter().any(|e| &e.id == id));
        }
    }

    #[tokio::test]
    async fn sidecar_persists_nip09_nip62_and_wipe_across_reopen() {
        let base = std::env::temp_dir().join(format!(
            "nostr_blue_policy_sidecar_test_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let ndb_dir = base.join("ndb");
        std::fs::create_dir_all(&ndb_dir).unwrap();
        std::fs::write(ndb_dir.join("dummy.mdb"), b"data").unwrap();
        let sidecar = base.join("policy_sidecar.sqlite");

        let alice = Keys::generate();
        let bob = Keys::generate();
        let past_ts = Timestamp::now().as_secs().saturating_sub(30);

        let alice_deleted = EventBuilder::new(Kind::TextNote, "delete me")
            .custom_created_at(Timestamp::from(past_ts))
            .finalize(&alice)
            .unwrap();
        let alice_wiped = EventBuilder::new(Kind::TextNote, "wipe me")
            .custom_created_at(Timestamp::from(past_ts))
            .finalize(&alice)
            .unwrap();
        let bob_vanished = EventBuilder::new(Kind::TextNote, "vanish me")
            .custom_created_at(Timestamp::from(past_ts))
            .finalize(&bob)
            .unwrap();

        {
            let db = PolicyNdbDatabase::open(MemoryDatabase::unbounded(), &sidecar);
            assert!(db.save_event(&alice_deleted).await.unwrap().is_success());
            assert!(db.save_event(&alice_wiped).await.unwrap().is_success());
            assert!(db.save_event(&bob_vanished).await.unwrap().is_success());

            // NIP-09 delete
            let del = EventBuilder::new(Kind::EventDeletion, "")
                .tag(Tag::event(alice_deleted.id))
                .finalize(&alice)
                .unwrap();
            db.save_event(&del).await.unwrap();

            // NIP-62 global vanish
            let vanish = EventBuilder::new(Kind::Custom(KIND_REQUEST_TO_VANISH), "bye")
                .tag(Tag::custom("relay", ["ALL_RELAYS"]))
                .finalize(&bob)
                .unwrap();
            db.save_event(&vanish).await.unwrap();

            // Allow background sidecar persistence tasks to flush, then wipe()
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            db.wipe().await.unwrap();
        }

        // Reopen with a pre-populated inner store (simulating NdbDatabase ignoring wipe):
        // deleted, vanished, and wiped IDs must all stay suppressed from the sidecar!
        {
            let inner = MemoryDatabase::unbounded();
            inner.save_event(&alice_deleted).await.unwrap();
            inner.save_event(&alice_wiped).await.unwrap();
            inner.save_event(&bob_vanished).await.unwrap();
            let reopened = PolicyNdbDatabase::open(inner, &sidecar);
            assert!(
                reopened.event_by_id(&alice_deleted.id).await.unwrap().is_none(),
                "persisted NIP-09 deletion must survive sidecar reopen"
            );
            assert!(
                reopened.event_by_id(&bob_vanished.id).await.unwrap().is_none(),
                "persisted NIP-62 vanish must survive sidecar reopen"
            );
            assert!(
                reopened.event_by_id(&alice_wiped.id).await.unwrap().is_none(),
                "persisted wiped_ids must survive sidecar reopen"
            );
        }

        // Cold-start pending wipe cleanup removes ndb_dir cleanly.
        assert!(ndb_dir.exists());
        PolicyNdbDatabase::<MemoryDatabase>::apply_pending_wipe_before_open(&ndb_dir, &sidecar);
        assert!(
            !ndb_dir.exists(),
            "apply_pending_wipe_before_open must remove the stale NDB directory"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
