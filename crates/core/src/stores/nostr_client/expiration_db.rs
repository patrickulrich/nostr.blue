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

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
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
/// NIP-59 gift-wrap timestamps are randomized up to ±2 days around the true
/// send time, matching `PolicyNdbDatabase` (`nostr-ndb` parity).
const NIP59_TIMESTAMP_JITTER_SECS: u64 = 2 * 24 * 60 * 60;
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
const HYDRATE_PAGE_SIZE: usize = 500;
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
const MAX_HYDRATE_PAGES: usize = 20;
const MAX_TRUSTED_DELETED_IDS: usize = 100_000;
const MAX_SPECULATIVE_DELETED_IDS: usize = 20_000;
const MAX_SPECULATIVE_PER_AUTHOR: usize = 256;
const MAX_TRUSTED_DELETED_COORDS: usize = 20_000;
const MAX_SPECULATIVE_DELETED_COORDS: usize = 5_000;
const MAX_SPECULATIVE_COORDS_PER_AUTHOR: usize = 128;
const MAX_TRUSTED_VANISHED_AUTHORS: usize = 20_000;
const MAX_SPECULATIVE_VANISHED_AUTHORS: usize = 5_000;

type CoordKey = (u16, PublicKey, String);

#[derive(Clone, Debug)]
struct CachedEventMeta {
    pubkey: PublicKey,
    kind_u16: u16,
    created_at: u64,
    coord: Option<CoordKey>,
    gift_wrap_recipients: Vec<PublicKey>,
}

impl CachedEventMeta {
    fn from_event(event: &Event) -> Self {
        let coord = event
            .coordinate()
            .map(|c| (c.kind.as_u16(), c.public_key, c.identifier));
        let gift_wrap_recipients = if event.kind == Kind::GiftWrap {
            event.tags.public_keys().collect()
        } else {
            Vec::new()
        };
        Self {
            pubkey: event.pubkey,
            kind_u16: event.kind.as_u16(),
            created_at: event.created_at.as_secs(),
            coord,
            gift_wrap_recipients,
        }
    }
}

#[derive(Debug, Default)]
struct SqlitePolicyState {
    /// Active/trusted event ID deletions (self-authored or verified against a
    /// locally stored event). Never evicted by untrusted remote speculative churn.
    trusted_deleted_ids: HashMap<EventId, HashSet<PublicKey>>,
    /// Speculative out-of-order `kind:5` `e`-tag deletions, bounded per-author
    /// and globally FIFO so remote spam cannot drop active tombstones.
    speculative_deleted_ids: HashMap<EventId, HashSet<PublicKey>>,
    speculative_by_author: HashMap<PublicKey, VecDeque<EventId>>,
    speculative_order: VecDeque<(EventId, PublicKey)>,
    /// Active/trusted addressable/replaceable coordinate deletions.
    trusted_deleted_coords: HashMap<CoordKey, u64>,
    /// Speculative remote `a`-tag coordinate deletions (FIFO-bounded).
    speculative_deleted_coords: HashMap<CoordKey, u64>,
    speculative_coords_by_author: HashMap<PublicKey, VecDeque<(u16, String)>>,
    speculative_coords_order: VecDeque<CoordKey>,
    /// Active/trusted global NIP-62 (`ALL_RELAYS`) vanish watermarks.
    trusted_vanished_authors: HashMap<PublicKey, u64>,
    /// Speculative remote NIP-62 (`ALL_RELAYS`) vanish watermarks (FIFO-bounded).
    speculative_vanished_authors: HashMap<PublicKey, u64>,
    speculative_vanished_order: VecDeque<PublicKey>,
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
impl SqlitePolicyState {
    fn is_global_vanish(event: &Event) -> bool {
        event.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("relay")
                && s.get(1)
                    .is_some_and(|v| v.eq_ignore_ascii_case("ALL_RELAYS"))
        })
    }

    fn insert_trusted_deleted_id(&mut self, id: EventId, deleter: PublicKey) {
        if let Some(set) = self.speculative_deleted_ids.get_mut(&id) {
            set.remove(&deleter);
            if set.is_empty() {
                self.speculative_deleted_ids.remove(&id);
            }
        }
        if !self.trusted_deleted_ids.contains_key(&id)
            && self.trusted_deleted_ids.len() >= MAX_TRUSTED_DELETED_IDS
        {
            return;
        }
        self.trusted_deleted_ids.entry(id).or_default().insert(deleter);
    }

    fn insert_speculative_deleted_id_with_caps(
        &mut self,
        id: EventId,
        deleter: PublicKey,
        max_per_author: usize,
        max_global: usize,
    ) {
        if self
            .trusted_deleted_ids
            .get(&id)
            .is_some_and(|s| s.contains(&deleter))
            || self
                .speculative_deleted_ids
                .get(&id)
                .is_some_and(|s| s.contains(&deleter))
        {
            return;
        }
        let author_queue = self.speculative_by_author.entry(deleter).or_default();
        while author_queue.len() >= max_per_author {
            if let Some(old_id) = author_queue.pop_front()
                && let Some(set) = self.speculative_deleted_ids.get_mut(&old_id)
            {
                set.remove(&deleter);
                if set.is_empty() {
                    self.speculative_deleted_ids.remove(&old_id);
                }
            }
        }
        while self.speculative_deleted_ids.len() >= max_global {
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
            .insert(deleter);
        self.speculative_by_author
            .entry(deleter)
            .or_default()
            .push_back(id);
        self.speculative_order.push_back((id, deleter));
    }

    fn insert_trusted_deleted_coord(&mut self, key: CoordKey, del_ts: u64) {
        self.speculative_deleted_coords.remove(&key);
        if !self.trusted_deleted_coords.contains_key(&key)
            && self.trusted_deleted_coords.len() >= MAX_TRUSTED_DELETED_COORDS
        {
            return;
        }
        self.trusted_deleted_coords
            .entry(key)
            .and_modify(|ts| *ts = (*ts).max(del_ts))
            .or_insert(del_ts);
    }

    fn insert_speculative_deleted_coord_with_caps(
        &mut self,
        key: CoordKey,
        del_ts: u64,
        max_per_author: usize,
        max_global: usize,
    ) {
        if let Some(trusted_ts) = self.trusted_deleted_coords.get_mut(&key) {
            *trusted_ts = (*trusted_ts).max(del_ts);
            return;
        }
        if let Some(existing) = self.speculative_deleted_coords.get_mut(&key) {
            *existing = (*existing).max(del_ts);
            return;
        }
        let author = key.1;
        let author_q = self.speculative_coords_by_author.entry(author).or_default();
        while author_q.len() >= max_per_author {
            if let Some((old_k, old_d)) = author_q.pop_front() {
                self.speculative_deleted_coords
                    .remove(&(old_k, author, old_d));
            }
        }
        while self.speculative_deleted_coords.len() >= max_global {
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
        self.speculative_deleted_coords.insert(key.clone(), del_ts);
        self.speculative_coords_by_author
            .entry(author)
            .or_default()
            .push_back((key.0, key.2.clone()));
        self.speculative_coords_order.push_back(key);
    }

    fn insert_trusted_vanished_author(&mut self, author: PublicKey, ts: u64) {
        self.speculative_vanished_authors.remove(&author);
        if !self.trusted_vanished_authors.contains_key(&author)
            && self.trusted_vanished_authors.len() >= MAX_TRUSTED_VANISHED_AUTHORS
        {
            return;
        }
        self.trusted_vanished_authors
            .entry(author)
            .and_modify(|cur| *cur = (*cur).max(ts))
            .or_insert(ts);
    }

    fn insert_speculative_vanished_author_with_cap(
        &mut self,
        author: PublicKey,
        ts: u64,
        max_global: usize,
    ) {
        if let Some(trusted_ts) = self.trusted_vanished_authors.get_mut(&author) {
            *trusted_ts = (*trusted_ts).max(ts);
            return;
        }
        if let Some(existing) = self.speculative_vanished_authors.get_mut(&author) {
            *existing = (*existing).max(ts);
            return;
        }
        while self.speculative_vanished_authors.len() >= max_global {
            let Some(victim) = self.speculative_vanished_order.pop_front() else {
                break;
            };
            self.speculative_vanished_authors.remove(&victim);
        }
        self.speculative_vanished_authors.insert(author, ts);
        self.speculative_vanished_order.push_back(author);
    }

    fn record_deletion_event(
        &mut self,
        event: &Event,
        is_trusted_author: bool,
        matched_ids: &HashSet<EventId>,
        matched_coords: &HashSet<CoordKey>,
    ) {
        let deleter = event.pubkey;
        let del_ts = event.created_at.as_secs();
        for tag in event.tags.iter() {
            let slice = tag.as_slice();
            match slice.first().map(String::as_str) {
                Some("e") => {
                    if let Some(id) = slice.get(1).and_then(|s| EventId::from_hex(s).ok()) {
                        if is_trusted_author || matched_ids.contains(&id) {
                            self.insert_trusted_deleted_id(id, deleter);
                        } else {
                            self.insert_speculative_deleted_id_with_caps(
                                id,
                                deleter,
                                MAX_SPECULATIVE_PER_AUTHOR,
                                MAX_SPECULATIVE_DELETED_IDS,
                            );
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
                        let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
                        if is_trusted_author || matched_coords.contains(&key) {
                            self.insert_trusted_deleted_coord(key, del_ts);
                        } else {
                            self.insert_speculative_deleted_coord_with_caps(
                                key,
                                del_ts,
                                MAX_SPECULATIVE_COORDS_PER_AUTHOR,
                                MAX_SPECULATIVE_DELETED_COORDS,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn record_vanish_event(&mut self, event: &Event, is_trusted: bool) -> bool {
        if !Self::is_global_vanish(event) {
            return false;
        }
        let ts = event.created_at.as_secs();
        if is_trusted {
            self.insert_trusted_vanished_author(event.pubkey, ts);
        } else {
            self.insert_speculative_vanished_author_with_cap(
                event.pubkey,
                ts,
                MAX_SPECULATIVE_VANISHED_AUTHORS,
            );
        }
        true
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

    fn deleted_coord_at(&self, key: &CoordKey) -> Option<u64> {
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

    fn vanished_at(&self, author: &PublicKey) -> Option<u64> {
        match (
            self.trusted_vanished_authors.get(author).copied(),
            self.speculative_vanished_authors.get(author).copied(),
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn is_vanished(&self, event: &Event) -> bool {
        if event.kind.as_u16() != KIND_REQUEST_TO_VANISH
            && let Some(vanished_at) = self.vanished_at(&event.pubkey)
            && event.created_at.as_secs() <= vanished_at
        {
            return true;
        }
        // NIP-62 parity with `PolicyNdbDatabase`: suppress `kind:1059` gift wraps
        // `#p`-tagged to a vanished pubkey (allowing NIP-59's ±2-day timestamp jitter).
        event.kind == Kind::GiftWrap
            && event.tags.public_keys().any(|pk| {
                self.vanished_at(&pk).is_some_and(|v_at| {
                    event.created_at.as_secs() <= v_at.saturating_add(NIP59_TIMESTAMP_JITTER_SECS)
                })
            })
    }

    fn is_meta_suppressed(&self, event_id: &EventId, meta: &CachedEventMeta) -> bool {
        if meta.kind_u16 != KIND_REQUEST_TO_VANISH
            && let Some(vanished_at) = self.vanished_at(&meta.pubkey)
            && meta.created_at <= vanished_at
        {
            return true;
        }
        if meta.kind_u16 == Kind::GiftWrap.as_u16()
            && meta.gift_wrap_recipients.iter().any(|pk| {
                self.vanished_at(pk).is_some_and(|v_at| {
                    meta.created_at <= v_at.saturating_add(NIP59_TIMESTAMP_JITTER_SECS)
                })
            })
        {
            return true;
        }
        if meta.kind_u16 != Kind::EventDeletion.as_u16() {
            if self.is_deleted_by(event_id, &meta.pubkey) {
                return true;
            }
            if let Some(ref coord) = meta.coord
                && let Some(deleted_at) = self.deleted_coord_at(coord)
                && meta.created_at <= deleted_at
            {
                return true;
            }
        }
        false
    }

    /// Promote any speculative tombstone that actively matched `event` into
    /// the protected trusted maps so subsequent speculative spam cannot evict it.
    fn promote_matched_tombstone(&mut self, event: &Event) {
        if event.kind.as_u16() != KIND_REQUEST_TO_VANISH
            && let Some(vanished_at) = self.speculative_vanished_authors.get(&event.pubkey).copied()
            && event.created_at.as_secs() <= vanished_at
        {
            self.insert_trusted_vanished_author(event.pubkey, vanished_at);
        }
        if event.kind == Kind::GiftWrap {
            let recipients: Vec<PublicKey> = event.tags.public_keys().collect();
            for pk in recipients {
                if let Some(v_at) = self.speculative_vanished_authors.get(&pk).copied()
                    && event.created_at.as_secs() <= v_at.saturating_add(NIP59_TIMESTAMP_JITTER_SECS)
                {
                    self.insert_trusted_vanished_author(pk, v_at);
                }
            }
        }
        if event.kind != Kind::EventDeletion {
            if self
                .speculative_deleted_ids
                .get(&event.id)
                .is_some_and(|s| s.contains(&event.pubkey))
            {
                self.insert_trusted_deleted_id(event.id, event.pubkey);
            }
            if let Some(coord) = event.coordinate() {
                let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
                if let Some(del_ts) = self.speculative_deleted_coords.get(&key).copied()
                    && event.created_at.as_secs() <= del_ts
                {
                    self.insert_trusted_deleted_coord(key, del_ts);
                }
            }
        }
    }

    fn is_suppressed(&self, event: &Event, now_secs: u64) -> Option<RejectedReason> {
        if nostrblue_protocol::event::is_event_expired_at(event, now_secs) {
            return Some(RejectedReason::Expired);
        }
        if self.is_vanished(event) {
            return Some(RejectedReason::Vanished);
        }
        if event.kind != Kind::EventDeletion && self.is_deleted_by(&event.id, &event.pubkey) {
            return Some(RejectedReason::Deleted);
        }
        if event.kind != Kind::EventDeletion
            && let Some(coord) = event.coordinate()
        {
            let key = (coord.kind.as_u16(), coord.public_key, coord.identifier);
            if let Some(deleted_at) = self.deleted_coord_at(&key)
                && event.created_at.as_secs() <= deleted_at
            {
                return Some(RejectedReason::Deleted);
            }
        }
        None
    }

    fn clear(&mut self) {
        self.trusted_deleted_ids.clear();
        self.speculative_deleted_ids.clear();
        self.speculative_by_author.clear();
        self.speculative_order.clear();
        self.trusted_deleted_coords.clear();
        self.speculative_deleted_coords.clear();
        self.speculative_coords_by_author.clear();
        self.speculative_coords_order.clear();
        self.trusted_vanished_authors.clear();
        self.speculative_vanished_authors.clear();
        self.speculative_vanished_order.clear();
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
    /// Bounded cache of event metadata verified to have NO NIP-40 `expiration`
    /// tag, allowing fast-path `check_id()` while still validating ID,
    /// coordinate, and author/GiftWrap vanish tombstones.
    non_expiring_ids: Mutex<LruCache<EventId, CachedEventMeta>>,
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

    fn is_self_author(pubkey: &PublicKey) -> bool {
        if dioxus::core::Runtime::try_current().is_none() {
            return false;
        }
        crate::stores::auth_store::get_pubkey()
            .and_then(|hex| PublicKey::parse(&hex).ok())
            .is_some_and(|me| me == *pubkey)
    }

    /// Hydrate NIP-09 `kind:5` and NIP-62 `kind:62` tombstones from the inner
    /// database in bounded `until`-cursor pages on boot without dropping
    /// events that share a page's boundary `created_at` second.
    pub async fn hydrate_from_inner(&self) {
        self.hydrate_from_inner_with_paging(HYDRATE_PAGE_SIZE, MAX_HYDRATE_PAGES)
            .await;
    }

    async fn hydrate_from_inner_with_paging(&self, page_size: usize, max_pages: usize) {
        let empty_ids = HashSet::new();
        let empty_coords = HashSet::new();
        let page_size = page_size.max(1);
        for kind in [Kind::EventDeletion, Kind::Custom(KIND_REQUEST_TO_VANISH)] {
            let mut until: Option<Timestamp> = None;
            let mut seen_ids: HashSet<EventId> = HashSet::new();
            for _ in 0..max_pages {
                let mut filter = Filter::new().kind(kind).limit(page_size);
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
                        if !seen_ids.insert(ev.id) {
                            continue;
                        }
                        let is_self = Self::is_self_author(&ev.pubkey);
                        if ev.kind == Kind::EventDeletion {
                            st.record_deletion_event(ev, is_self, &empty_ids, &empty_coords);
                        } else if ev.kind.as_u16() == KIND_REQUEST_TO_VANISH {
                            st.record_vanish_event(ev, is_self);
                        }
                    }
                }
                if count < page_size || oldest_ts == u64::MAX {
                    break;
                }
                // Drain ALL events sharing the boundary second `oldest_ts` before
                // stepping `until` back by 1 second so same-second events beyond
                // the page limit are never skipped.
                let boundary_filter = Filter::new()
                    .kind(kind)
                    .since(Timestamp::from(oldest_ts))
                    .until(Timestamp::from(oldest_ts));
                if let Ok(boundary_events) = self.inner.query(boundary_filter).await {
                    let mut st = self.policy.write().unwrap_or_else(|e| e.into_inner());
                    for ev in &boundary_events {
                        if !seen_ids.insert(ev.id) {
                            continue;
                        }
                        let is_self = Self::is_self_author(&ev.pubkey);
                        if ev.kind == Kind::EventDeletion {
                            st.record_deletion_event(ev, is_self, &empty_ids, &empty_coords);
                        } else if ev.kind.as_u16() == KIND_REQUEST_TO_VANISH {
                            st.record_vanish_event(ev, is_self);
                        }
                    }
                }
                if oldest_ts == 0 {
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
        let meta = self
            .non_expiring_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek(event_id)
            .cloned();
        let Some(meta) = meta else {
            return false;
        };
        let suppressed = self
            .policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_meta_suppressed(event_id, &meta);
        if suppressed {
            self.invalidate_non_expiring(event_id);
            return false;
        }
        true
    }

    /// Returns `true` when `event_id` is in the non-expiring cache, is a
    /// regular (non-replaceable, non-addressable) event whose row cannot be
    /// silently replaced by a different `EventId`, and is not suppressed by
    /// active NIP-09 / NIP-62 tombstones. Safe to satisfy `check_id` without
    /// hitting SQLite.
    #[inline]
    fn is_cached_non_expiring_regular(&self, event_id: &EventId) -> bool {
        let meta = self
            .non_expiring_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek(event_id)
            .cloned();
        let Some(meta) = meta else {
            return false;
        };
        if meta.coord.is_some() {
            return false;
        }
        let suppressed = self
            .policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_meta_suppressed(event_id, &meta);
        if suppressed {
            self.invalidate_non_expiring(event_id);
            return false;
        }
        true
    }

    #[inline]
    fn remember_non_expiring(&self, event: &Event) {
        if event.tags.expiration().is_none() {
            let meta = CachedEventMeta::from_event(event);
            self.non_expiring_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .put(event.id, meta);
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

    async fn apply_deletion_to_inner(
        &self,
        event: &Event,
    ) -> (HashSet<EventId>, HashSet<CoordKey>) {
        let deleter = event.pubkey;
        let del_ts = event.created_at.as_secs();
        let mut matched_ids = HashSet::new();
        let mut matched_coords = HashSet::new();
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
                            matched_ids.insert(target_id);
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
                        let coord_key = (
                            coord.kind.as_u16(),
                            coord.public_key,
                            coord.identifier.clone(),
                        );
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
                                    matched_coords.insert(coord_key.clone());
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
        (matched_ids, matched_coords)
    }

    async fn apply_vanish_to_inner(&self, event: &Event) -> bool {
        let mut purged_any = false;
        let f = Filter::new()
            .author(event.pubkey)
            .until(event.created_at);
        if let Ok(existing) = self.inner.query(f).await {
            for ev in existing {
                if ev.id != event.id && ev.kind.as_u16() != KIND_REQUEST_TO_VANISH {
                    purged_any = true;
                    self.invalidate_non_expiring(&ev.id);
                    let _ = self.inner.delete(Filter::new().id(ev.id)).await;
                }
            }
        }
        // NIP-62 parity: also purge `kind:1059` gift wraps `#p`-tagged to the
        // vanished pubkey within the NIP-59 ±2-day jitter window.
        let gw_until = Timestamp::from(
            event
                .created_at
                .as_secs()
                .saturating_add(NIP59_TIMESTAMP_JITTER_SECS),
        );
        let gw_filter = Filter::new()
            .kind(Kind::GiftWrap)
            .pubkey(event.pubkey)
            .until(gw_until);
        if let Ok(existing) = self.inner.query(gw_filter).await {
            for ev in existing {
                purged_any = true;
                self.invalidate_non_expiring(&ev.id);
                let _ = self.inner.delete(Filter::new().id(ev.id)).await;
            }
        }
        purged_any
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
            let suppressed = self
                .policy
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_suppressed(event, now_secs);
            if let Some(reason) = suppressed {
                if matches!(reason, RejectedReason::Deleted | RejectedReason::Vanished) {
                    self.policy
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .promote_matched_tombstone(event);
                }
                return Ok(SaveEventStatus::Rejected(reason));
            }
            crate::platform::timer::yield_frame_budget_send().await;
            let status = self.inner.save_event(event).await?;
            if status.is_success() {
                let is_self = Self::is_self_author(&event.pubkey);
                if event.kind == Kind::EventDeletion {
                    let (matched_ids, matched_coords) = self.apply_deletion_to_inner(event).await;
                    self.policy
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .record_deletion_event(event, is_self, &matched_ids, &matched_coords);
                } else if event.kind.as_u16() == KIND_REQUEST_TO_VANISH
                    && SqlitePolicyState::is_global_vanish(event)
                {
                    let purged_any = self.apply_vanish_to_inner(event).await;
                    self.policy
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .record_vanish_event(event, is_self || purged_any);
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
            // Fast path: regular (non-replaceable, non-addressable) non-expiring
            // events already verified in this session cannot be silently replaced
            // by another EventId, and deletion/vanish/delete/wipe paths invalidate
            // or suppress them. Avoids a synchronous main-thread SQLite transaction
            // on WASM for every multi-relay duplicate event.
            if self.is_cached_non_expiring_regular(event_id) {
                return Ok(DatabaseEventStatus::Saved);
            }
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
            crate::platform::timer::yield_frame_budget_send().await;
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

    #[tokio::test]
    async fn suppresses_gift_wraps_addressed_to_vanished_pubkey_and_checks_cache_fast_path() {
        let raw = UnfilteredStubDb::default();
        let alice = Keys::generate();
        let ephemeral_sender = Keys::generate();

        let gw_within_jitter = EventBuilder::new(Kind::GiftWrap, "ciphertext")
            .custom_created_at(Timestamp::from(2_000 + NIP59_TIMESTAMP_JITTER_SECS))
            .tag(Tag::public_key(alice.public_key()))
            .finalize(&ephemeral_sender)
            .unwrap();
        let gw_after_jitter = EventBuilder::new(Kind::GiftWrap, "fresh-after-vanish")
            .custom_created_at(Timestamp::from(2_000 + NIP59_TIMESTAMP_JITTER_SECS + 1))
            .tag(Tag::public_key(alice.public_key()))
            .finalize(&ephemeral_sender)
            .unwrap();

        let db = PolicySqliteDatabase::new(raw);
        assert!(db.save_event(&gw_within_jitter).await.unwrap().is_success());
        assert!(db.is_cached_non_expiring(&gw_within_jitter.id));

        // Vanish Alice globally at t=2000: GiftWrap addressed to Alice via `#p` must
        // be purged AND rejected on future saves, while post-jitter GiftWrap is allowed.
        let vanish = EventBuilder::new(Kind::Custom(62), "bye")
            .custom_created_at(Timestamp::from(2_000))
            .tag(Tag::custom("relay", ["ALL_RELAYS"]))
            .finalize(&alice)
            .unwrap();
        assert!(db.save_event(&vanish).await.unwrap().is_success());
        assert!(db.event_by_id(&gw_within_jitter.id).await.unwrap().is_none());
        assert_eq!(
            db.save_event(&gw_within_jitter).await.unwrap(),
            SaveEventStatus::Rejected(RejectedReason::Vanished)
        );
        assert!(db.save_event(&gw_after_jitter).await.unwrap().is_success());
        assert!(db.event_by_id(&gw_after_jitter.id).await.unwrap().is_some());

        // Fast-path `is_cached_non_expiring` must reject cached events once a
        // coordinate deletion or vanish watermark invalidates them.
        let bob = Keys::generate();
        let article = EventBuilder::new(Kind::LongFormTextNote, "v1")
            .tag(Tag::identifier("post-1"))
            .custom_created_at(Timestamp::from(5_000))
            .finalize(&bob)
            .unwrap();
        assert!(db.save_event(&article).await.unwrap().is_success());
        assert!(db.is_cached_non_expiring(&article.id));

        // Record coordinate tombstone directly in policy state (simulating hydrated
        // or out-of-order tombstone) and confirm `is_cached_non_expiring` and `check_id`
        // both honor it without returning stale `Saved`.
        {
            let mut st = db.policy.write().unwrap();
            st.insert_trusted_deleted_coord(
                (Kind::LongFormTextNote.as_u16(), bob.public_key(), "post-1".to_string()),
                5_000,
            );
        }
        assert!(
            !db.is_cached_non_expiring(&article.id),
            "cached non-expiring fast path must respect coordinate tombstones"
        );
        assert_eq!(
            db.check_id(&article.id).await.unwrap(),
            DatabaseEventStatus::Deleted
        );

        let note = EventBuilder::new(Kind::TextNote, "cached note")
            .custom_created_at(Timestamp::from(5_000))
            .finalize(&bob)
            .unwrap();
        assert!(db.save_event(&note).await.unwrap().is_success());
        assert!(db.is_cached_non_expiring(&note.id));
        {
            let mut st = db.policy.write().unwrap();
            st.insert_trusted_vanished_author(bob.public_key(), 5_000);
        }
        assert!(
            !db.is_cached_non_expiring(&note.id),
            "cached non-expiring fast path must respect vanish watermarks"
        );
        assert_eq!(
            db.check_id(&note.id).await.unwrap(),
            DatabaseEventStatus::Deleted
        );
    }

    #[test]
    fn speculative_cap_eviction_never_drops_active_trusted_tombstones() {
        let mut st = SqlitePolicyState::default();
        let victim_author = Keys::generate().public_key();
        let active_id = EventId::from_byte_array([0xAA; 32]);
        let active_coord = (Kind::LongFormTextNote.as_u16(), victim_author, "keep".to_string());
        st.insert_trusted_deleted_id(active_id, victim_author);
        st.insert_trusted_deleted_coord(active_coord.clone(), 1_000);
        st.insert_trusted_vanished_author(victim_author, 2_000);

        // Flood speculative maps past tiny caps with churn from remote authors.
        for i in 0..32u8 {
            let spammer = Keys::generate().public_key();
            let fake_id = EventId::from_byte_array([i; 32]);
            st.insert_speculative_deleted_id_with_caps(fake_id, spammer, 2, 4);
            st.insert_speculative_deleted_coord_with_caps(
                (Kind::LongFormTextNote.as_u16(), spammer, format!("d-{i}")),
                100 + u64::from(i),
                2,
                4,
            );
            st.insert_speculative_vanished_author_with_cap(spammer, 100 + u64::from(i), 4);
        }

        // Speculative sets remain strictly bounded while trusted active tombstones survive.
        assert!(st.speculative_deleted_ids.len() <= 4);
        assert!(st.speculative_deleted_coords.len() <= 4);
        assert!(st.speculative_vanished_authors.len() <= 4);
        assert!(st.is_deleted_by(&active_id, &victim_author));
        assert_eq!(st.deleted_coord_at(&active_coord), Some(1_000));
        assert_eq!(st.vanished_at(&victim_author), Some(2_000));
    }

    #[tokio::test]
    async fn hydrate_from_inner_does_not_drop_same_second_boundary_events() {
        let raw = UnfilteredStubDb::default();
        let alice = Keys::generate();

        // Create 5 distinct deletion events ALL at the exact same boundary second (t=1000)
        // plus 1 newer deletion at t=2000 and 1 older deletion at t=500.
        let mut target_ids = Vec::new();
        for i in 0..5u8 {
            let tid = EventId::from_byte_array([i + 1; 32]);
            target_ids.push(tid);
            let del = EventBuilder::new(Kind::EventDeletion, format!("del-{i}"))
                .custom_created_at(Timestamp::from(1_000))
                .tag(Tag::event(tid))
                .finalize(&alice)
                .unwrap();
            raw.save_event(&del).await.unwrap();
        }
        let newer_tid = EventId::from_byte_array([0xF1; 32]);
        let newer_del = EventBuilder::new(Kind::EventDeletion, "newer")
            .custom_created_at(Timestamp::from(2_000))
            .tag(Tag::event(newer_tid))
            .finalize(&alice)
            .unwrap();
        raw.save_event(&newer_del).await.unwrap();

        let older_tid = EventId::from_byte_array([0xF2; 32]);
        let older_del = EventBuilder::new(Kind::EventDeletion, "older")
            .custom_created_at(Timestamp::from(500))
            .tag(Tag::event(older_tid))
            .finalize(&alice)
            .unwrap();
        raw.save_event(&older_del).await.unwrap();

        let db = PolicySqliteDatabase::new(raw);
        // Use page_size=2 so page 1 straddles the t=1000 boundary second.
        db.hydrate_from_inner_with_paging(2, 10).await;

        let st = db.policy.read().unwrap();
        assert!(st.is_deleted_by(&newer_tid, &alice.public_key()));
        for tid in &target_ids {
            assert!(
                st.is_deleted_by(tid, &alice.public_key()),
                "same-second boundary deletion {tid} must not be dropped during hydration"
            );
        }
        assert!(st.is_deleted_by(&older_tid, &alice.public_key()));
    }

    #[tokio::test]
    async fn check_id_fast_path_skips_inner_for_regular_non_expiring_events_only() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Debug, Default)]
        struct CountingInnerDb {
            inner: UnfilteredStubDb,
            check_id_calls: AtomicUsize,
        }

        impl NostrDatabase for CountingInnerDb {
            fn backend(&self) -> &'static str {
                "counting-stub"
            }
            fn features(&self) -> Features {
                self.inner.features()
            }
            fn save_event<'a>(
                &'a self,
                event: &'a Event,
            ) -> Pin<Box<dyn Future<Output = Result<SaveEventStatus, DbError>> + Send + 'a>> {
                self.inner.save_event(event)
            }
            fn check_id<'a>(
                &'a self,
                event_id: &'a EventId,
            ) -> Pin<Box<dyn Future<Output = Result<DatabaseEventStatus, DbError>> + Send + 'a>> {
                self.check_id_calls.fetch_add(1, Ordering::SeqCst);
                self.inner.check_id(event_id)
            }
            fn event_by_id<'a>(
                &'a self,
                event_id: &'a EventId,
            ) -> Pin<Box<dyn Future<Output = Result<Option<Event>, DbError>> + Send + 'a>> {
                self.inner.event_by_id(event_id)
            }
            fn negentropy_items(
                &self,
                filter: Filter,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<(EventId, Timestamp)>, DbError>> + Send + '_>>
            {
                self.inner.negentropy_items(filter)
            }
            fn count(
                &self,
                filter: Filter,
            ) -> Pin<Box<dyn Future<Output = Result<usize, DbError>> + Send + '_>> {
                self.inner.count(filter)
            }
            fn query(
                &self,
                filter: Filter,
            ) -> Pin<Box<dyn Future<Output = Result<BTreeSet<Event>, DbError>> + Send + '_>> {
                self.inner.query(filter)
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

        let db = PolicySqliteDatabase::new(CountingInnerDb::default());
        let alice = Keys::generate();

        // 1. Regular non-expiring kind:1 note: cached in-memory so repeat check_id skips inner DB.
        let note = EventBuilder::new(Kind::TextNote, "regular note")
            .finalize(&alice)
            .unwrap();
        db.save_event(&note).await.unwrap();
        assert_eq!(
            db.check_id(&note.id).await.unwrap(),
            DatabaseEventStatus::Saved
        );
        assert_eq!(
            db.inner.check_id_calls.load(Ordering::SeqCst),
            0,
            "regular non-expiring event must hit in-memory check_id fast path"
        );

        // 2. Replaceable kind:0 event: must still consult inner DB so replacement semantics stay exact.
        let profile = EventBuilder::new(Kind::Metadata, "{}")
            .finalize(&alice)
            .unwrap();
        db.save_event(&profile).await.unwrap();
        assert_eq!(
            db.check_id(&profile.id).await.unwrap(),
            DatabaseEventStatus::Saved
        );
        assert_eq!(
            db.inner.check_id_calls.load(Ordering::SeqCst),
            1,
            "replaceable event must bypass regular-only check_id fast path"
        );

        // 3. Deleting the regular note invalidates the cache immediately.
        let del = EventBuilder::new(Kind::EventDeletion, "rm")
            .tag(Tag::event(note.id))
            .finalize(&alice)
            .unwrap();
        db.save_event(&del).await.unwrap();
        assert_ne!(
            db.check_id(&note.id).await.unwrap(),
            DatabaseEventStatus::Saved
        );
    }
}
