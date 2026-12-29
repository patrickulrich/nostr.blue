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

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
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
const MAX_TRUSTED_DELETED_IDS: usize = 50_000;
const MAX_SPECULATIVE_DELETED_IDS: usize = 20_000;
const MAX_SPECULATIVE_PER_AUTHOR: usize = 500;
const MAX_TRUSTED_DELETED_COORDS: usize = 10_000;
const MAX_SPECULATIVE_DELETED_COORDS: usize = 10_000;
const MAX_SPECULATIVE_COORDS_PER_AUTHOR: usize = 200;
const MAX_TRUSTED_VANISHED_PUBKEYS: usize = 10_000;
const MAX_SPECULATIVE_VANISHED_PUBKEYS: usize = 10_000;
const MAX_WIPED_IDS: usize = 100_000;
/// NIP-59 randomized gift-wrap timestamp tolerance (±2 days).
const NIP59_TIMESTAMP_JITTER_SECS: u64 = 2 * 86_400;

static ACTIVE_POLICY_STATE: OnceLock<RwLock<Option<Arc<RwLock<PolicyState>>>>> = OnceLock::new();

/// Check whether `event` is suppressed by the active native `PolicyNdbDatabase`
/// sidecar (NIP-09 deletion, NIP-40 expiration, NIP-62 vanish, or pre-wipe
/// suppression). Used by direct `nostrdb` bridge readers (`ndb/mod.rs`,
/// `fetching::fetch_events_ndb_first`) so suppressed rows never bypass policy.
pub fn is_event_suppressed_by_policy(event: &Event) -> bool {
    let now_secs = crate::platform::timestamp::now_secs();
    if nostrblue_protocol::event::is_event_expired_at(event, now_secs) {
        return true;
    }
    let now = Timestamp::from(now_secs);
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

/// Check whether a raw `NoteData` read directly from `nostrdb` by `NdbWorker`
/// is suppressed by the active native `PolicyNdbDatabase` sidecar (`E10`).
pub fn is_note_data_suppressed_by_policy(
    id_bytes: &[u8; 32],
    pubkey_bytes: &[u8; 32],
    kind: u16,
    created_at: u64,
    tags: &[Vec<String>],
) -> bool {
    let now_secs = crate::platform::timestamp::now_secs();
    // NIP-40 expiration check on raw tags
    for tag in tags {
        if tag.first().map(String::as_str) == Some("expiration")
            && let Some(exp) = tag.get(1).and_then(|v| v.parse::<u64>().ok())
            && exp <= now_secs
        {
            return true;
        }
    }
    let Some(state_arc) = ACTIVE_POLICY_STATE
        .get()
        .and_then(|slot| slot.read().ok().and_then(|g| g.clone()))
    else {
        return false;
    };
    let id = EventId::from_byte_array(*id_bytes);
    let Ok(author) = PublicKey::from_slice(pubkey_bytes) else {
        return false;
    };
    let Ok(st) = state_arc.read() else {
        return false;
    };
    if (st.wiped_in_session && !st.readmitted_after_wipe.contains(&id))
        || st.wiped_ids.contains(&id)
    {
        return true;
    }
    if kind != KIND_REQUEST_TO_VANISH
        && let Some(vanished_at) = st.vanished_at(&author)
        && created_at <= vanished_at
    {
        return true;
    }
    if kind == Kind::GiftWrap.as_u16() {
        for tag in tags {
            if tag.first().map(String::as_str) == Some("p")
                && let Some(pk) = tag.get(1).and_then(|h| PublicKey::from_hex(h).ok())
                && let Some(v_at) = st.vanished_at(&pk)
                && created_at <= v_at.saturating_add(NIP59_TIMESTAMP_JITTER_SECS)
            {
                return true;
            }
        }
    }
    if kind != Kind::EventDeletion.as_u16() && st.is_deleted_by(&id, &author) {
        return true;
    }
    let k = Kind::from(kind);
    if k.is_addressable() || k.is_replaceable() {
        let d_tag = if k.is_addressable() {
            tags.iter()
                .find(|t| t.first().map(String::as_str) == Some("d"))
                .and_then(|t| t.get(1))
                .cloned()
                .unwrap_or_default()
        } else {
            String::new()
        };
        let coord_key = (kind, author, d_tag);
        if let Some(deleted_at) = st.deleted_coord_at(&coord_key)
            && created_at <= deleted_at
        {
            return true;
        }
    }
    false
}

#[derive(Default, Debug)]
struct PolicyState {
    /// Trusted deleted event IDs (from local `delete(filter)`, `kind: 5`
    /// targeting an already-stored event by the same author, or `kind: 5`
    /// authored by the logged-in account). Never evicted by untrusted remote spam.
    trusted_deleted_ids: HashMap<EventId, HashSet<PublicKey>>,
    /// Speculative remote `kind: 5` `e`-tags for not-yet-seen event IDs
    /// (supports out-of-order NIP-09 while bounded per-author & globally FIFO so
    /// spam cannot evict trusted deletions).
    speculative_deleted_ids: HashMap<EventId, HashSet<PublicKey>>,
    speculative_by_author: HashMap<PublicKey, VecDeque<EventId>>,
    speculative_order: VecDeque<(EventId, PublicKey)>,
    /// Trusted deleted addressable coordinates (self-authored or verified against
    /// a locally stored coordinate). Never evicted by untrusted remote spam (`E10`).
    trusted_deleted_coords: HashMap<(u16, PublicKey, String), u64>,
    /// Speculative remote `a`-tag deletions, bounded per-author and globally FIFO (`E10`).
    speculative_deleted_coords: HashMap<(u16, PublicKey, String), u64>,
    speculative_coords_by_author: HashMap<PublicKey, VecDeque<(u16, String)>>,
    speculative_coords_order: VecDeque<(u16, PublicKey, String)>,
    /// Trusted NIP-62 vanish watermarks (self or locally observed authors).
    trusted_vanished_pubkeys: HashMap<PublicKey, u64>,
    /// Speculative remote NIP-62 vanish watermarks (FIFO-bounded).
    speculative_vanished_pubkeys: HashMap<PublicKey, u64>,
    speculative_vanished_order: VecDeque<PublicKey>,
    /// True once `wipe()` has run in this session (or a pending wipe was still
    /// recorded on disk when opened). Suppresses all pre-wipe LMDB rows in O(1)
    /// without hitting `nostr-ndb`'s 10,000-row query cap.
    wiped_in_session: bool,
    /// Event IDs explicitly saved *after* `wipe()`, so historical events from
    /// relays can always be re-ingested without being blackholed by `created_at`.
    readmitted_after_wipe: HashSet<EventId>,
    /// Legacy persisted `wiped_ids` rows from older sidecar databases.
    wiped_ids: HashSet<EventId>,
}

impl PolicyState {
    fn is_clean_for_fast_path(&self) -> bool {
        self.trusted_deleted_ids.is_empty()
            && self.speculative_deleted_ids.is_empty()
            && self.trusted_deleted_coords.is_empty()
            && self.speculative_deleted_coords.is_empty()
            && self.trusted_vanished_pubkeys.is_empty()
            && self.speculative_vanished_pubkeys.is_empty()
            && !self.wiped_in_session
            && self.wiped_ids.is_empty()
    }

    fn insert_trusted_deleted_id(&mut self, id: EventId, author: PublicKey) {
        if !self.trusted_deleted_ids.contains_key(&id)
            && self.trusted_deleted_ids.len() >= MAX_TRUSTED_DELETED_IDS
            && let Some(victim) = self.trusted_deleted_ids.keys().next().copied()
        {
            self.trusted_deleted_ids.remove(&victim);
        }
        self.trusted_deleted_ids.entry(id).or_default().insert(author);
    }

    fn insert_speculative_deleted_id(&mut self, id: EventId, author: PublicKey) {
        if self
            .trusted_deleted_ids
            .get(&id)
            .is_some_and(|s| s.contains(&author))
            || self
                .speculative_deleted_ids
                .get(&id)
                .is_some_and(|s| s.contains(&author))
        {
            return;
        }
        let author_queue = self.speculative_by_author.entry(author).or_default();
        while author_queue.len() >= MAX_SPECULATIVE_PER_AUTHOR {
            if let Some(old_id) = author_queue.pop_front()
                && let Some(set) = self.speculative_deleted_ids.get_mut(&old_id)
            {
                set.remove(&author);
                if set.is_empty() {
                    self.speculative_deleted_ids.remove(&old_id);
                }
            }
        }
        while self.speculative_deleted_ids.len() >= MAX_SPECULATIVE_DELETED_IDS {
            let Some((old_id, old_author)) = self.speculative_order.pop_front() else {
                break;
            };
            if let Some(set) = self.speculative_deleted_ids.get_mut(&old_id) {
                set.remove(&old_author);
                if set.is_empty() {
                    self.speculative_deleted_ids.remove(&old_id);
                }
            }
            if let Some(q) = self.speculative_by_author.get_mut(&old_author) {
                if q.front() == Some(&old_id) {
                    q.pop_front();
                } else if let Some(pos) = q.iter().position(|x| x == &old_id) {
                    q.remove(pos);
                }
                if q.is_empty() {
                    self.speculative_by_author.remove(&old_author);
                }
            }
        }
        self.speculative_deleted_ids
            .entry(id)
            .or_default()
            .insert(author);
        self.speculative_by_author
            .entry(author)
            .or_default()
            .push_back(id);
        self.speculative_order.push_back((id, author));
    }

    fn is_deleted_by(&self, id: &EventId, author: &PublicKey) -> bool {
        self.trusted_deleted_ids
            .get(id)
            .is_some_and(|s| s.contains(author))
            || self
                .speculative_deleted_ids
                .get(id)
                .is_some_and(|s| s.contains(author))
    }

    fn vanished_at(&self, author: &PublicKey) -> Option<u64> {
        match (
            self.trusted_vanished_pubkeys.get(author).copied(),
            self.speculative_vanished_pubkeys.get(author).copied(),
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn deleted_coord_at(&self, key: &(u16, PublicKey, String)) -> Option<u64> {
        match (
            self.trusted_deleted_coords.get(key).copied(),
            self.speculative_deleted_coords.get(key).copied(),
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn is_vanished(&self, event: &Event) -> bool {
        if let Some(vanished_at) = self.vanished_at(&event.pubkey)
            && event.kind.as_u16() != KIND_REQUEST_TO_VANISH
            && event.created_at.as_secs() <= vanished_at
        {
            return true;
        }
        // NIP-62 parity with nostr-sqlite: suppress kind-1059 gift wraps `#p`-tagged
        // to a vanished pubkey (allowing NIP-59's ±2-day timestamp jitter).
        event.kind == Kind::GiftWrap
            && event.tags.public_keys().any(|pk| {
                self.vanished_at(&pk).is_some_and(|v_at| {
                    event.created_at.as_secs() <= v_at.saturating_add(NIP59_TIMESTAMP_JITTER_SECS)
                })
            })
    }

    fn insert_trusted_deleted_coord(&mut self, key: (u16, PublicKey, String), ts: u64) {
        self.speculative_deleted_coords.remove(&key);
        if !self.trusted_deleted_coords.contains_key(&key)
            && self.trusted_deleted_coords.len() >= MAX_TRUSTED_DELETED_COORDS
            && let Some(victim) = self
                .trusted_deleted_coords
                .iter()
                .min_by_key(|(_, t)| **t)
                .map(|(k, _)| k.clone())
        {
            self.trusted_deleted_coords.remove(&victim);
        }
        let entry = self.trusted_deleted_coords.entry(key).or_insert(0);
        *entry = (*entry).max(ts);
    }

    fn insert_speculative_deleted_coord(&mut self, key: (u16, PublicKey, String), ts: u64) {
        if let Some(trusted_ts) = self.trusted_deleted_coords.get_mut(&key) {
            *trusted_ts = (*trusted_ts).max(ts);
            return;
        }
        if let Some(existing) = self.speculative_deleted_coords.get_mut(&key) {
            *existing = (*existing).max(ts);
            return;
        }
        let author = key.1;
        let author_q = self.speculative_coords_by_author.entry(author).or_default();
        while author_q.len() >= MAX_SPECULATIVE_COORDS_PER_AUTHOR {
            if let Some((old_k, old_d)) = author_q.pop_front() {
                self.speculative_deleted_coords.remove(&(old_k, author, old_d));
            }
        }
        while self.speculative_deleted_coords.len() >= MAX_SPECULATIVE_DELETED_COORDS {
            let Some(victim) = self.speculative_coords_order.pop_front() else {
                break;
            };
            self.speculative_deleted_coords.remove(&victim);
            if let Some(q) = self.speculative_coords_by_author.get_mut(&victim.1) {
                if let Some(pos) = q.iter().position(|(k, d)| *k == victim.0 && *d == victim.2) {
                    q.remove(pos);
                }
                if q.is_empty() {
                    self.speculative_coords_by_author.remove(&victim.1);
                }
            }
        }
        self.speculative_deleted_coords.insert(key.clone(), ts);
        self.speculative_coords_by_author
            .entry(author)
            .or_default()
            .push_back((key.0, key.2.clone()));
        self.speculative_coords_order.push_back(key);
    }

    fn insert_trusted_vanished_pubkey(&mut self, author: PublicKey, ts: u64) {
        self.speculative_vanished_pubkeys.remove(&author);
        if !self.trusted_vanished_pubkeys.contains_key(&author)
            && self.trusted_vanished_pubkeys.len() >= MAX_TRUSTED_VANISHED_PUBKEYS
            && let Some(victim) = self
                .trusted_vanished_pubkeys
                .iter()
                .min_by_key(|(_, t)| **t)
                .map(|(k, _)| *k)
        {
            self.trusted_vanished_pubkeys.remove(&victim);
        }
        let entry = self.trusted_vanished_pubkeys.entry(author).or_insert(0);
        *entry = (*entry).max(ts);
    }

    fn insert_speculative_vanished_pubkey(&mut self, author: PublicKey, ts: u64) {
        if let Some(trusted_ts) = self.trusted_vanished_pubkeys.get_mut(&author) {
            *trusted_ts = (*trusted_ts).max(ts);
            return;
        }
        if let Some(existing) = self.speculative_vanished_pubkeys.get_mut(&author) {
            *existing = (*existing).max(ts);
            return;
        }
        while self.speculative_vanished_pubkeys.len() >= MAX_SPECULATIVE_VANISHED_PUBKEYS {
            let Some(victim) = self.speculative_vanished_order.pop_front() else {
                break;
            };
            self.speculative_vanished_pubkeys.remove(&victim);
        }
        self.speculative_vanished_pubkeys.insert(author, ts);
        self.speculative_vanished_order.push_back(author);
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
        if nostrblue_protocol::event::is_event_expired_at(event, now.as_secs()) {
            return Some(RejectedReason::Expired);
        }
        if (self.wiped_in_session && !self.readmitted_after_wipe.contains(&event.id))
            || self.wiped_ids.contains(&event.id)
        {
            return Some(RejectedReason::Deleted);
        }
        if self.is_vanished(event) {
            return Some(RejectedReason::Vanished);
        }
        if event.kind != Kind::EventDeletion && self.is_deleted_by(&event.id, &event.pubkey) {
            return Some(RejectedReason::Deleted);
        }
        if let Some(coord) = event.coordinate() {
            let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
            if let Some(deleted_at) = self.deleted_coord_at(&key)
                && event.created_at.as_secs() <= deleted_at
            {
                return Some(RejectedReason::Deleted);
            }
        }
        None
    }

    fn is_event_rejected_for_save(&self, event: &Event, now: Timestamp) -> Option<RejectedReason> {
        // Explicit re-saves after `wipe()` are allowed (only NIP-09/40/62 reject saves).
        if nostrblue_protocol::event::is_event_expired_at(event, now.as_secs()) {
            return Some(RejectedReason::Expired);
        }
        if self.is_vanished(event) {
            return Some(RejectedReason::Vanished);
        }
        if event.kind != Kind::EventDeletion && self.is_deleted_by(&event.id, &event.pubkey) {
            return Some(RejectedReason::Deleted);
        }
        if let Some(coord) = event.coordinate() {
            let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
            if let Some(deleted_at) = self.deleted_coord_at(&key)
                && event.created_at.as_secs() <= deleted_at
            {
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
    inner: Arc<D>,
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
            inner: Arc::new(inner),
            state: state_arc,
            sidecar,
        }
    }

    /// Construct an in-memory-only policy wrapper (useful for unit tests).
    #[cfg(test)]
    pub fn in_memory(inner: D) -> Self {
        Self {
            inner: Arc::new(inner),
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
            CREATE TABLE IF NOT EXISTS speculative_deleted_ids (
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
        ) && let Ok(rows) = stmt.query_map([MAX_TRUSTED_DELETED_IDS as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) {
            for row in rows.flatten() {
                if let (Ok(id), Ok(pk)) =
                    (EventId::from_hex(&row.0), PublicKey::from_hex(&row.1))
                {
                    state.insert_trusted_deleted_id(id, pk);
                }
            }
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT event_id, author_pubkey FROM speculative_deleted_ids ORDER BY rowid DESC LIMIT ?1",
        ) && let Ok(rows) = stmt.query_map([MAX_SPECULATIVE_DELETED_IDS as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) {
            for row in rows.flatten() {
                if let (Ok(id), Ok(pk)) =
                    (EventId::from_hex(&row.0), PublicKey::from_hex(&row.1))
                {
                    state.insert_speculative_deleted_id(id, pk);
                }
            }
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT kind, author_pubkey, d_tag, deleted_at FROM deleted_coords ORDER BY deleted_at DESC LIMIT ?1",
        ) && let Ok(rows) = stmt.query_map([MAX_TRUSTED_DELETED_COORDS as i64], |row| {
            Ok((
                row.get::<_, u16>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?.max(0) as u64,
            ))
        }) {
            for row in rows.flatten() {
                if let Ok(pk) = PublicKey::from_hex(&row.1) {
                    state.insert_trusted_deleted_coord((row.0, pk, row.2), row.3);
                }
            }
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT author_pubkey, vanished_at FROM vanished_pubkeys ORDER BY vanished_at DESC LIMIT ?1",
        ) && let Ok(rows) = stmt.query_map([MAX_TRUSTED_VANISHED_PUBKEYS as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as u64,
            ))
        }) {
            for row in rows.flatten() {
                if let Ok(pk) = PublicKey::from_hex(&row.0) {
                    state.insert_trusted_vanished_pubkey(pk, row.1);
                }
            }
        }
        let wipe_pending: i64 = conn
            .query_row(
                "SELECT val FROM meta WHERE key = 'wipe_pending'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        if wipe_pending == 1 {
            state.wiped_in_session = true;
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

    fn persist_speculative_deleted_ids_bg(&self, pairs: Vec<(EventId, PublicKey)>) {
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
                        "INSERT OR IGNORE INTO speculative_deleted_ids (event_id, author_pubkey) VALUES (?1, ?2)",
                        rusqlite::params![id.to_hex(), author.to_hex()],
                    );
                }
                let _ = tx.execute(
                    "DELETE FROM speculative_deleted_ids WHERE rowid NOT IN (
                        SELECT rowid FROM speculative_deleted_ids ORDER BY rowid DESC LIMIT ?1
                    )",
                    rusqlite::params![MAX_SPECULATIVE_DELETED_IDS as i64],
                );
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

    async fn record_policy_event(&self, event: &Event) {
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
                            // NIP-09: an author may only delete their own replaceable/addressable coordinates.
                            if coord.public_key == event.pubkey
                                && (coord.kind.is_replaceable() || coord.kind.is_addressable())
                            {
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
                let is_self_author = crate::stores::auth_store::mirrored_pubkey()
                    .is_some_and(|pk| pk.eq_ignore_ascii_case(&event.pubkey.to_hex()));
                let mut trusted_ids = Vec::new();
                let mut speculative_ids = Vec::new();
                for id in new_ids {
                    let verified_local = is_self_author
                        || self
                            .inner
                            .event_by_id(&id)
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|ev| {
                                ev.pubkey == event.pubkey && ev.kind != Kind::EventDeletion
                            });
                    if verified_local {
                        trusted_ids.push(id);
                    } else {
                        speculative_ids.push(id);
                    }
                }
                let mut trusted_coords = Vec::new();
                let mut speculative_coords = Vec::new();
                for (k, pk, d) in new_coords {
                    let kind = Kind::from(k);
                    let verified_local = is_self_author || {
                        let mut f = Filter::new().author(pk).kind(kind);
                        if !d.is_empty() {
                            f = f.identifier(d.as_str()).limit(1);
                        } else if kind.is_replaceable() {
                            f = f.limit(1);
                        } else {
                            // Empty-`d` addressable tag: never promote on an arbitrary
                            // non-empty-`d` event of the same kind; inspect a bounded
                            // page and require an exact coordinate match.
                            f = f.limit(256);
                        }
                        self.inner.query(f).await.ok().is_some_and(|evs| {
                            evs.iter().any(|ev| {
                                ev.coordinate().is_some_and(|c| {
                                    c.kind == kind && c.public_key == pk && c.identifier == d
                                })
                            })
                        })
                    };
                    if verified_local {
                        trusted_coords.push((k, pk, d));
                    } else {
                        speculative_coords.push((k, pk, d));
                    }
                }
                if let Ok(mut st) = self.state.write() {
                    for id in &trusted_ids {
                        st.insert_trusted_deleted_id(*id, event.pubkey);
                    }
                    for id in &speculative_ids {
                        st.insert_speculative_deleted_id(*id, event.pubkey);
                    }
                    for (k, pk, d) in &trusted_coords {
                        st.insert_trusted_deleted_coord((*k, *pk, d.clone()), ts);
                    }
                    for (k, pk, d) in &speculative_coords {
                        st.insert_speculative_deleted_coord((*k, *pk, d.clone()), ts);
                    }
                }
                let id_pairs: Vec<(EventId, PublicKey)> =
                    trusted_ids.into_iter().map(|id| (id, event.pubkey)).collect();
                let spec_id_pairs: Vec<(EventId, PublicKey)> = speculative_ids
                    .into_iter()
                    .map(|id| (id, event.pubkey))
                    .collect();
                self.persist_deleted_ids_bg(id_pairs);
                self.persist_speculative_deleted_ids_bg(spec_id_pairs);
                self.persist_deleted_coords_bg(trusted_coords, ts);
            }
        } else if event.kind.as_u16() == KIND_REQUEST_TO_VANISH {
            // NIP-62: only global vanish requests (`["relay", "ALL_RELAYS"]`)
            // suppress an author's events in the local client database; single-relay
            // vanish requests apply only to the specifically named relay(s).
            if !nostr::nips::nip62::is_valid_vanish_request_for_relay(event.tags.as_slice(), None) {
                return;
            }
            let ts = event.created_at.as_secs();
            let is_self_author = crate::stores::auth_store::mirrored_pubkey()
                .is_some_and(|pk| pk.eq_ignore_ascii_case(&event.pubkey.to_hex()));
            let trusted_vanish = is_self_author
                || self
                    .inner
                    .query(Filter::new().author(event.pubkey).limit(1))
                    .await
                    .ok()
                    .is_some_and(|evs| !evs.is_empty());
            if let Ok(mut st) = self.state.write() {
                if trusted_vanish {
                    st.insert_trusted_vanished_pubkey(event.pubkey, ts);
                } else {
                    st.insert_speculative_vanished_pubkey(event.pubkey, ts);
                }
            }
            if trusted_vanish {
                self.persist_vanish_bg(event.pubkey, ts);
            }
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
            // NIP-01 parity with nostr-sqlite: never persist ephemeral events
            // (20000..=29999) into LMDB; live `ClientNotification::Event` still
            // fires when `save_event` returns `Rejected(Ephemeral)`.
            if event.kind.is_ephemeral() {
                return Ok(SaveEventStatus::Rejected(RejectedReason::Ephemeral));
            }
            let now = Timestamp::now();
            // Read-lock fast path for normal events; take the write lock only
            // when re-admitting a post-wipe save or recording policy events.
            let needs_readmit = if let Ok(st) = self.state.read() {
                if let Some(reason) = st.is_event_rejected_for_save(event, now) {
                    return Ok(SaveEventStatus::Rejected(reason));
                }
                (st.wiped_in_session && !st.readmitted_after_wipe.contains(&event.id))
                    || st.wiped_ids.contains(&event.id)
            } else {
                false
            };
            if needs_readmit {
                let mut removed_from_wiped = false;
                if let Ok(mut st) = self.state.write() {
                    if let Some(reason) = st.is_event_rejected_for_save(event, now) {
                        return Ok(SaveEventStatus::Rejected(reason));
                    }
                    if st.wiped_in_session {
                        st.readmitted_after_wipe.insert(event.id);
                    }
                    removed_from_wiped = st.wiped_ids.remove(&event.id);
                }
                if removed_from_wiped {
                    self.remove_wiped_id_bg(event.id);
                }
            }
            if event.kind == Kind::EventDeletion || event.kind.as_u16() == KIND_REQUEST_TO_VANISH {
                self.record_policy_event(event).await;
            }
            self.inner.save_event(event).await
        })
    }

    fn check_id<'a>(
        &'a self,
        event_id: &'a EventId,
    ) -> Pin<Box<dyn Future<Output = Result<DatabaseEventStatus, DbError>> + Send + 'a>> {
        Box::pin(async move {
            // Check inner ID existence FIRST so cache misses (the hot path for
            // newly arriving events) pay only one lightweight lookup.
            let status = self.inner.check_id(event_id).await?;
            if status != DatabaseEventStatus::Saved {
                return Ok(status);
            }
            if let Some(event) = self.inner.event_by_id(event_id).await? {
                let now = Timestamp::now();
                if let Ok(st) = self.state.read()
                    && st.is_event_suppressed(&event, now).is_some()
                {
                    return Ok(DatabaseEventStatus::Deleted);
                }
                return Ok(DatabaseEventStatus::Saved);
            }
            Ok(DatabaseEventStatus::NotExistent)
        })
    }

    fn negentropy_items(
        &self,
        filter: Filter,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(EventId, Timestamp)>, DbError>> + Send + '_>> {
        Box::pin(async move {
            let clean = self
                .state
                .read()
                .ok()
                .is_some_and(|st| st.is_clean_for_fast_path());
            if clean {
                let inner = Arc::clone(&self.inner);
                return if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    tokio::task::spawn_blocking(move || handle.block_on(inner.negentropy_items(filter)))
                        .await
                        .map_err(DbError::storage)?
                } else {
                    inner.negentropy_items(filter).await
                };
            }
            let events = self.query(filter).await?;
            Ok(events
                .into_iter()
                .map(|ev| (ev.id, ev.created_at))
                .collect())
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
            // E10: Offload synchronous LMDB scans (`nostr-ndb 0.45.2`) onto the
            // Tokio blocking pool so large queries never stall the UI / async
            // reactor thread.
            let run_inner_query = |inner: Arc<D>, f: Filter| async move {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    tokio::task::spawn_blocking(move || handle.block_on(inner.query(f)))
                        .await
                        .map_err(DbError::storage)?
                } else {
                    inner.query(f).await
                }
            };
            let now = Timestamp::now();
            let Some(limit) = filter.limit else {
                let mut events = run_inner_query(Arc::clone(&self.inner), filter).await?;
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
                let mut events = run_inner_query(Arc::clone(&self.inner), inner_filter).await?;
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
                        st.insert_trusted_deleted_id(id, pk);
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
            // O(1) session wipe: suppress all pre-wipe LMDB rows (regardless of
            // row count — avoids nostr-ndb's 10,000-row query cap) until
            // explicitly re-saved via `save_event()`, AND set persistent
            // `wipe_pending = 1` in SQLite so the next cold start deletes the
            // on-disk `nostr-blue-ndb/` LMDB directory cleanly.
            if let Ok(mut st) = self.state.write() {
                st.wiped_in_session = true;
                st.readmitted_after_wipe.clear();
                st.wiped_ids.clear();
            }
            super::clear_bridge_cache();
            if let Some(db) = self.sidecar.clone() {
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(mut conn) = db.lock()
                        && let Ok(tx) = conn.transaction()
                    {
                        let _ = tx.execute(
                            "INSERT INTO meta (key, val) VALUES ('wipe_pending', 1)
                             ON CONFLICT(key) DO UPDATE SET val = 1",
                            [],
                        );
                        let _ = tx.execute("DELETE FROM wiped_ids", []);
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

    #[tokio::test]
    async fn nip09_kind5_cannot_delete_another_kind5_in_or_out_of_order() {
        // Mirror NdbDatabase (which does not run its own NIP-09 deletion pass)
        // so this test directly exercises PolicyNdbDatabase's NIP-09 rules.
        let inner = MemoryDatabase::builder().process_nip09(false).build();
        let db = PolicyNdbDatabase::in_memory(inner);
        let alice = Keys::generate();

        let note = EventBuilder::new(Kind::TextNote, "victim")
            .finalize(&alice)
            .unwrap();
        let d1 = EventBuilder::new(Kind::EventDeletion, "")
            .tag(Tag::event(note.id))
            .finalize(&alice)
            .unwrap();
        let d2 = EventBuilder::new(Kind::EventDeletion, "")
            .tag(Tag::event(d1.id))
            .finalize(&alice)
            .unwrap();

        // Out-of-order: D2(e=D1) arrives BEFORE D1(e=note).
        assert!(db.save_event(&note).await.unwrap().is_success());
        assert!(db.save_event(&d2).await.unwrap().is_success());
        assert!(
            db.save_event(&d1).await.unwrap().is_success(),
            "NIP-09 deletion of a deletion must NOT block D1"
        );
        assert!(db.event_by_id(&d1.id).await.unwrap().is_some());
        assert!(
            db.event_by_id(&note.id).await.unwrap().is_none(),
            "D1 must still suppress note"
        );

        // In-order: D3(e=D1) arrives AFTER D1 is already stored (distinct
        // content so D3 has a distinct event ID from D2).
        let d3 = EventBuilder::new(Kind::EventDeletion, "in-order delete attempt")
            .tag(Tag::event(d1.id))
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&d3).await.unwrap().is_success());
        assert!(
            db.event_by_id(&d1.id).await.unwrap().is_some(),
            "in-order D3 must not suppress D1"
        );
        assert!(db.event_by_id(&note.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn speculative_kind5_spam_cannot_evict_trusted_deletions() {
        let db = PolicyNdbDatabase::in_memory(MemoryDatabase::unbounded());
        let alice = Keys::generate();
        let spammer = Keys::generate();

        let alice_note = EventBuilder::new(Kind::TextNote, "delete me")
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&alice_note).await.unwrap().is_success());
        db.delete(Filter::new().id(alice_note.id)).await.unwrap();

        // Spammer sends kind-5 referencing > MAX_SPECULATIVE_PER_AUTHOR uncached IDs.
        let mut spam_tags = Vec::new();
        for i in 0..(MAX_SPECULATIVE_PER_AUTHOR + 50) {
            let mut bytes = [0u8; 32];
            bytes[0..8].copy_from_slice(&(i as u64).to_le_bytes());
            spam_tags.push(Tag::event(EventId::from_byte_array(bytes)));
        }
        let spam_del = EventBuilder::new(Kind::EventDeletion, "")
            .tags(spam_tags)
            .finalize(&spammer)
            .unwrap();
        let _ = db.save_event(&spam_del).await.unwrap();

        assert!(
            db.event_by_id(&alice_note.id).await.unwrap().is_none(),
            "trusted local deletion must never be evicted by speculative remote spam"
        );
        let st = db.state.read().unwrap();
        assert!(
            st.speculative_by_author
                .get(&spammer.public_key())
                .map_or(0, |q| q.len())
                <= MAX_SPECULATIVE_PER_AUTHOR
        );
    }

    #[tokio::test]
    async fn rejects_ephemeral_suppresses_vanished_giftwraps_and_filters_negentropy() {
        let db = PolicyNdbDatabase::in_memory(MemoryDatabase::unbounded());
        let alice = Keys::generate();
        let bob = Keys::generate();

        // Ephemeral event rejected on save.
        let eph = EventBuilder::new(Kind::Custom(20001), "ephemeral ping")
            .finalize(&alice)
            .unwrap();
        assert_eq!(
            db.save_event(&eph).await.unwrap(),
            SaveEventStatus::Rejected(RejectedReason::Ephemeral)
        );

        // GiftWrap addressed to bob is suppressed after bob vanishes globally.
        let wrap = EventBuilder::new(Kind::GiftWrap, "ciphertext")
            .tag(Tag::public_key(bob.public_key()))
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&wrap).await.unwrap().is_success());
        let vanish_bob = EventBuilder::new(Kind::Custom(KIND_REQUEST_TO_VANISH), "bye")
            .tag(Tag::custom("relay", ["ALL_RELAYS"]))
            .finalize(&bob)
            .unwrap();
        assert!(db.save_event(&vanish_bob).await.unwrap().is_success());
        assert!(
            db.event_by_id(&wrap.id).await.unwrap().is_none(),
            "NIP-62 vanish must suppress kind-1059 gift wraps tagged to vanished pubkey"
        );

        // Negentropy items must exclude deleted, vanished, and wiped rows.
        let keep = EventBuilder::new(Kind::TextNote, "keep")
            .finalize(&alice)
            .unwrap();
        let del_target = EventBuilder::new(Kind::TextNote, "drop")
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&keep).await.unwrap().is_success());
        assert!(db.save_event(&del_target).await.unwrap().is_success());
        let del = EventBuilder::new(Kind::EventDeletion, "")
            .tag(Tag::event(del_target.id))
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&del).await.unwrap().is_success());

        let neg = db
            .negentropy_items(Filter::new().author(alice.public_key()).kind(Kind::TextNote))
            .await
            .unwrap();
        assert_eq!(neg.len(), 1);
        assert_eq!(neg[0].0, keep.id);

        // After wipe(), negentropy_items returns empty until post-wipe saves arrive.
        db.wipe().await.unwrap();
        let neg_after_wipe = db
            .negentropy_items(Filter::new().author(alice.public_key()).kind(Kind::TextNote))
            .await
            .unwrap();
        assert!(neg_after_wipe.is_empty());
    }
}
