//! Tracker for pubkeys / note ids that the native nostrdb has not seen yet.
//!
//! The notification dispatcher queues every event it relays (`queue_event` /
//! `queue_events_batch`); the drain started by `nostr_client::initialize_client`
//! folds the queue into the set of still-unknown ids and requests those from
//! the relays.
//!
//! [`UnknownIds`] is a *handle* onto a shared, interior-mutable core — not a
//! plain value. The drain `mem::take`s the handle out of `UNKNOWN_IDS` while
//! it awaits and swaps it back afterwards. With a plain value, every push that
//! landed in the meantime would sit in the replacement instance and be
//! discarded by that swap-back. Handles make the take/swap inert: the taken
//! copy and the `Default` replacement both reach the same core, and the queue
//! is only ever `mem::take`n — never swapped over while it is still receiving.
//! Tests use `UnknownIds::isolated` for a private core.

use super::queries;
use nostr::event::Event;
use std::sync::LazyLock;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use universal_time::Instant;

const MIN_SEND_INTERVAL: Duration = Duration::from_secs(2);
const MAX_SEND_WAIT: Duration = Duration::from_secs(6);
const NOTE_FETCH_CHUNK_SIZE: usize = 100;
const FAILED_ID_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_FAILED_IDS: usize = 2_048;

#[derive(Hash, Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnknownId {
    Pubkey([u8; 32]),
    NoteId([u8; 32]),
}

/// One drain's worth of work, split by how each half is fetched.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PendingFetch {
    /// Authors / `p` tags lacking a kind 0 in nostrdb.
    pub pubkeys: Vec<[u8; 32]>,
    /// `e` tags whose note is absent from nostrdb.
    pub note_ids: Vec<[u8; 32]>,
    /// Relay hints observed for missing `note_ids` (from `e`/`q` tags + HintIndex).
    pub note_hints: HashMap<[u8; 32], Vec<String>>,
}

/// The state behind an [`UnknownIds`] handle.
#[derive(Debug, Default)]
struct Core {
    ids: HashMap<UnknownId, HashSet<String>>,
    event_queue: Vec<Event>,
    first_updated: Option<Instant>,
    last_updated: Option<Instant>,
    /// Recently unfindable note IDs suppressed until `FAILED_ID_TTL` elapses
    /// so deleted/orphan `e` tags are not re-fetched on every tick.
    failed_note_ids: HashMap<[u8; 32], Instant>,
}

/// The process-wide core that `UNKNOWN_IDS` — and therefore every `Default`
/// handle — shares.
static GLOBAL_CORE: LazyLock<Arc<Mutex<Core>>> = LazyLock::new(|| Arc::new(Mutex::new(Core::default())));

/// A handle onto a shared tracker core (see the module docs).
#[derive(Clone)]
pub struct UnknownIds {
    core: Arc<Mutex<Core>>,
}

impl Default for UnknownIds {
    /// A handle onto the process-wide core, NOT a fresh tracker: the drain
    /// `mem::take`s the handle out of `UNKNOWN_IDS` and this is what it leaves
    /// behind, so it has to keep receiving the pushes that land while the
    /// drain runs.
    fn default() -> Self {
        Self {
            core: Arc::clone(&GLOBAL_CORE),
        }
    }
}

impl UnknownIds {
    pub fn new() -> Self {
        Self::default()
    }

    /// A tracker with a private core that nothing else shares.
    #[cfg(test)]
    fn isolated() -> Self {
        Self {
            core: Arc::new(Mutex::new(Core::default())),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// True only when nothing is queued AND nothing is waiting to be sent.
    pub fn is_empty(&self) -> bool {
        let core = self.lock();
        core.ids.is_empty() && core.event_queue.is_empty()
    }

    pub fn ready_to_send(&self) -> bool {
        self.ready_to_send_at(Instant::now())
    }

    fn ready_to_send_at(&self, now: Instant) -> bool {
        let core = self.lock();
        if core.ids.is_empty() {
            return false;
        }
        match (core.first_updated, core.last_updated) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(first), Some(last)) => {
                now.duration_since(last) >= MIN_SEND_INTERVAL
                    || now.duration_since(first) >= MAX_SEND_WAIT
            }
        }
    }

    fn is_failed_note_id(&self, note_id: &[u8; 32], now: Instant) -> bool {
        let mut core = self.lock();
        match core.failed_note_ids.get(note_id).copied() {
            Some(recorded_at) if now.duration_since(recorded_at) < FAILED_ID_TTL => true,
            Some(_) => {
                core.failed_note_ids.remove(note_id);
                false
            }
            None => false,
        }
    }

    fn record_failed_note_ids(&self, ids: impl IntoIterator<Item = [u8; 32]>, now: Instant) {
        let mut core = self.lock();
        core.failed_note_ids
            .retain(|_, recorded_at| now.duration_since(*recorded_at) < FAILED_ID_TTL);
        for id in ids {
            if !core.failed_note_ids.contains_key(&id) && core.failed_note_ids.len() >= MAX_FAILED_IDS
                && let Some(oldest) = core
                    .failed_note_ids
                    .iter()
                    .min_by_key(|(_, ts)| **ts)
                    .map(|(k, _)| *k)
            {
                core.failed_note_ids.remove(&oldest);
            }
            core.failed_note_ids.insert(id, now);
        }
    }

    /// Queue one event for the next drain.
    pub fn queue_event(&self, event: Event) {
        self.lock().event_queue.push(event);
    }

    /// Queue many events under one lock acquisition.
    pub fn queue_events(&self, events: impl IntoIterator<Item = Event>) {
        self.lock().event_queue.extend(events);
    }

    /// Takes everything currently queued. A push that lands afterwards goes
    /// into the fresh queue and is returned by the next take, so the queue is
    /// never swapped over while it is still receiving.
    fn take_queued(&self) -> Vec<Event> {
        std::mem::take(&mut self.lock().event_queue)
    }

    /// Folds the queue into the id set, re-taking until a take comes back
    /// empty so a push that lands mid-drain is folded in on the same pass.
    /// `is_known` stands in for the nostrdb lookups (pubkey → kind 0 present,
    /// note id → note present); it runs at most once per distinct id.
    pub async fn drain_queue<F, Fut>(&self, mut is_known: F)
    where
        F: FnMut(UnknownId) -> Fut,
        Fut: Future<Output = bool>,
    {
        // A backfill batch repeats the same authors across dozens of events.
        let mut checked: HashMap<UnknownId, bool> = HashMap::new();
        loop {
            let events = self.take_queued();
            if events.is_empty() {
                return;
            }
            for event in &events {
                self.fold_event(event, &mut is_known, &mut checked).await;
            }
        }
    }

    /// Drains the queue against nostrdb.
    pub async fn process_queued_events(&mut self) {
        self.drain_queue(ndb_is_known).await;
    }

    async fn fold_event<F, Fut>(
        &self,
        event: &Event,
        is_known: &mut F,
        checked: &mut HashMap<UnknownId, bool>,
    ) where
        F: FnMut(UnknownId) -> Fut,
        Fut: Future<Output = bool>,
    {
        self.add_if_unknown(
            UnknownId::Pubkey(event.pubkey.to_bytes()),
            None,
            is_known,
            checked,
        )
        .await;
        for tag in event.tags.iter() {
            let tag = tag.as_slice();
            if tag.len() < 2 {
                continue;
            }
            match tag[0].as_str() {
                "e" => {
                    if let Some(id) = decode_id(&tag[1]) {
                        let hint = tag.get(2).map(String::as_str);
                        self.add_if_unknown(UnknownId::NoteId(id), hint, is_known, checked)
                            .await;
                    }
                }
                "p" => {
                    if let Some(pubkey) = decode_id(&tag[1]) {
                        self.add_if_unknown(UnknownId::Pubkey(pubkey), None, is_known, checked)
                            .await;
                    }
                }
                _ => {}
            }
        }
    }

    async fn add_if_unknown<F, Fut>(
        &self,
        id: UnknownId,
        relay_hint: Option<&str>,
        is_known: &mut F,
        checked: &mut HashMap<UnknownId, bool>,
    ) where
        F: FnMut(UnknownId) -> Fut,
        Fut: Future<Output = bool>,
    {
        if let UnknownId::NoteId(note_bytes) = id
            && self.is_failed_note_id(&note_bytes, Instant::now())
        {
            return;
        }
        // No lock is held across the lookup; each distinct id is resolved once.
        let known = match checked.entry(id) {
            Entry::Occupied(seen) => *seen.get(),
            Entry::Vacant(unseen) => {
                let known = is_known(id).await;
                *unseen.insert(known)
            }
        };
        if known {
            return;
        }
        let mut core = self.lock();
        let hints = core.ids.entry(id).or_default();
        if let Some(hint) = relay_hint {
            hints.insert(hint.to_string());
        }
        mark_updated(&mut core);
    }

    /// Takes everything waiting to be sent and resets the send debounce.
    /// `None` when nothing is pending.
    pub fn take_pending(&self) -> Option<PendingFetch> {
        let mut core = self.lock();
        if core.ids.is_empty() {
            return None;
        }
        let mut pending = PendingFetch::default();
        for (id, hints) in core.ids.drain() {
            match id {
                UnknownId::Pubkey(pubkey) => pending.pubkeys.push(pubkey),
                UnknownId::NoteId(note_id) => {
                    pending.note_ids.push(note_id);
                    let mut merged: Vec<String> = hints
                        .into_iter()
                        .filter(|h| !h.trim().is_empty())
                        .collect();
                    for indexed in crate::stores::relay::hint_index::hints_for_event_bytes(&note_id)
                    {
                        if !merged.contains(&indexed) {
                            merged.push(indexed);
                        }
                    }
                    if !merged.is_empty() {
                        pending.note_hints.insert(note_id, merged);
                    }
                }
            }
        }
        core.first_updated = None;
        core.last_updated = None;
        Some(pending)
    }

    /// Requests everything pending once, then clears it. No pool
    /// subscription is left open.
    ///
    /// `_client` is unused on purpose: the one-shot fetch acquires the
    /// *current* client itself, after the readiness gate (a client captured
    /// by the drain loop could predate a login rebuild). The parameter stays
    /// for the existing caller's signature.
    pub async fn send_and_clear(&mut self, _client: &nostr_sdk::client::Client) {
        let Some(pending) = self.take_pending() else {
            return;
        };

        // Kind 0 lives on DISCOVERY-only indexers that a plain REQ cannot
        // reach: hand the pubkeys to the batched profile pipeline instead.
        for pubkey in pending.pubkeys {
            crate::stores::profiles::queue_profile_request(hex::encode(pubkey));
        }

        // Note ids: use observed relay hints first (targeted ephemeral fetch),
        // then fall back to the pool facade for any remaining unhinted ids.
        if !pending.note_ids.is_empty() {
            let mut fetched_ids: HashSet<[u8; 32]> = HashSet::new();
            if !pending.note_hints.is_empty()
                && let Some(client) = crate::stores::nostr_client::get_client() {
                    let mut by_relay: HashMap<String, Vec<nostr::event::EventId>> = HashMap::new();
                    for (note_bytes, hints) in &pending.note_hints {
                        let ev_id = nostr::event::EventId::from_byte_array(*note_bytes);
                        for hint in hints.iter().take(2) {
                            let upgraded =
                                crate::utils::relay::upgrade_to_secure_relay_url(hint);
                            if crate::stores::relay::coverage::is_connectable_relay_url(&upgraded) {
                                by_relay.entry(upgraded).or_default().push(ev_id);
                            }
                        }
                    }
                    let relay_urls: Vec<String> = by_relay.keys().take(6).cloned().collect();
                    if !relay_urls.is_empty() {
                        let ephemeral = crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
                            &client,
                            &relay_urls,
                        )
                        .await;
                        let connected_norm: HashSet<String> = ephemeral
                            .connected
                            .iter()
                            .map(|u| crate::utils::relay::normalize_known_relay_url(u))
                            .collect();
                        let mut targets: Vec<(
                            nostr::types::url::RelayUrl,
                            Vec<nostr::filter::Filter>,
                        )> = Vec::new();
                        for url_str in &relay_urls {
                            let norm = crate::utils::relay::normalize_known_relay_url(url_str);
                            if !connected_norm.contains(&norm) {
                                continue;
                            }
                            if let (Ok(parsed), Some(ids)) =
                                (nostr::types::url::RelayUrl::parse(url_str), by_relay.get(url_str))
                            {
                                let filters: Vec<nostr::filter::Filter> = ids
                                    .chunks(NOTE_FETCH_CHUNK_SIZE)
                                    .map(|chunk| nostr::filter::Filter::new().ids(chunk.to_vec()))
                                    .collect();
                                targets.push((parsed, filters));
                            }
                        }
                        if !targets.is_empty()
                            && let Ok(events) = crate::stores::nostr_client::fetch_with_client(
                                &client,
                                crate::stores::nostr_client::FetchTarget::Targeted(targets),
                                crate::stores::nostr_client::FetchProfile::Fast,
                            )
                            .await
                            {
                                for ev in events {
                                    fetched_ids.insert(ev.id.to_bytes());
                                }
                            }
                        drop(ephemeral);
                    }
                }

            let remaining: Vec<nostr::event::EventId> = pending
                .note_ids
                .iter()
                .copied()
                .filter(|b| !fetched_ids.contains(b))
                .map(nostr::event::EventId::from_byte_array)
                .collect();
            if !remaining.is_empty() {
                let mut missing_after_ok: Vec<[u8; 32]> = Vec::new();
                for chunk in remaining.chunks(NOTE_FETCH_CHUNK_SIZE) {
                    let filter = nostr::filter::Filter::new().ids(chunk.to_vec());
                    match crate::stores::nostr_client::fetch(
                        filter,
                        crate::stores::nostr_client::FetchProfile::Fast,
                    )
                    .await
                    {
                        Ok(events) => {
                            for ev in events {
                                fetched_ids.insert(ev.id.to_bytes());
                            }
                            for id in chunk {
                                let raw = id.to_bytes();
                                if !fetched_ids.contains(&raw) {
                                    missing_after_ok.push(raw);
                                }
                            }
                        }
                        Err(e) => {
                            log::debug!(
                                "unknown-ids: backfill fetch for missing notes failed: {}",
                                e
                            );
                        }
                    }
                }
                if !missing_after_ok.is_empty() {
                    self.record_failed_note_ids(missing_after_ok, Instant::now());
                }
            }
        }
    }
}

fn decode_id(hex_id: &str) -> Option<[u8; 32]> {
    let decoded = hex::decode(hex_id).ok()?;
    let id: [u8; 32] = decoded.try_into().ok()?;
    Some(id)
}

fn mark_updated(core: &mut Core) {
    let now = Instant::now();
    if core.first_updated.is_none() {
        core.first_updated = Some(now);
    }
    core.last_updated = Some(now);
}

/// The production resolver: nostrdb already holds this kind 0 / note.
async fn ndb_is_known(id: UnknownId) -> bool {
    match id {
        UnknownId::Pubkey(pubkey) => matches!(queries::get_profile(pubkey).await, Ok(Some(_))),
        UnknownId::NoteId(note_id) => {
            matches!(queries::get_note_data_by_id(note_id).await, Ok(Some(_)))
        }
    }
}

pub static UNKNOWN_IDS: LazyLock<Mutex<UnknownIds>> = LazyLock::new(|| Mutex::new(UnknownIds::new()));

pub fn queue_event(event: Event) {
    UNKNOWN_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .queue_event(event);
}

/// Queue many events under one lock acquisition (see `cache_events_batch`
/// for why the notification dispatcher batches during backfill floods).
pub fn queue_events_batch(events: Vec<Event>) {
    UNKNOWN_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .queue_events(events);
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventId, Kind, Signature, Tag};
    use nostr::key::PublicKey;
    use nostr::types::Timestamp;

    fn bytes(last: u8) -> [u8; 32] {
        let mut b = [0u8; 32];
        b[31] = last;
        b
    }

    /// A kind-1 event by `author` whose `e` / `p` tags reference the given ids.
    fn note(author: [u8; 32], e_tags: &[[u8; 32]], p_tags: &[[u8; 32]], nonce: u8) -> Event {
        let mut tags: Vec<Tag> = Vec::new();
        for id in e_tags {
            tags.push(Tag::parse(vec!["e".to_string(), hex::encode(id)]).expect("e tag"));
        }
        for pk in p_tags {
            tags.push(Tag::parse(vec!["p".to_string(), hex::encode(pk)]).expect("p tag"));
        }
        Event::new(
            EventId::from_byte_array(bytes(nonce)),
            PublicKey::from_byte_array(author),
            Timestamp::from_secs(1_700_000_000),
            Kind::TextNote,
            tags,
            String::new(),
            Signature::from_slice(&[0u8; 64]).expect("dummy signature"),
        )
    }

    fn sorted(mut v: Vec<[u8; 32]>) -> Vec<[u8; 32]> {
        v.sort();
        v
    }

    fn authors(batch: &[Event]) -> Vec<[u8; 32]> {
        batch.iter().map(|e| e.pubkey.to_bytes()).collect()
    }

    #[test]
    fn is_empty_is_true_only_when_ids_and_queue_are_both_empty() {
        let ids = UnknownIds::isolated();
        assert!(ids.is_empty());

        // Queue-only counts as non-empty. The drain is gated on
        // `!is_empty()`; a queue-only state used to read as empty, so the
        // queue was never processed.
        ids.queue_event(note(bytes(1), &[], &[], 1));
        assert!(!ids.is_empty());

        // Queue folded into ids: still non-empty, and held back by the
        // send debounce.
        futures::executor::block_on(ids.drain_queue(|_| std::future::ready(false)));
        assert!(ids.lock().event_queue.is_empty());
        assert!(!ids.is_empty());
        assert!(!ids.ready_to_send());

        let pending = ids.take_pending().expect("pending batch");
        assert_eq!(sorted(pending.pubkeys), vec![bytes(1)]);
        assert!(pending.note_ids.is_empty());
        assert!(ids.is_empty());
    }

    #[test]
    fn drain_folds_in_a_push_that_lands_mid_drain() {
        let (a, b, reply) = (bytes(1), bytes(2), bytes(3));
        let ids = UnknownIds::isolated();
        ids.queue_event(note(a, &[], &[], 1));

        // While the drain resolves `a`, the dispatcher flushes a second
        // event into the same tracker.
        let pusher = ids.clone();
        let late = note(b, &[reply], &[a], 2);
        futures::executor::block_on(ids.drain_queue(move |id| {
            let pusher = pusher.clone();
            let late = late.clone();
            async move {
                if id == UnknownId::Pubkey(a) {
                    pusher.queue_event(late);
                }
                false
            }
        }));

        assert!(ids.lock().event_queue.is_empty(), "queue fully drained");
        let pending = ids.take_pending().expect("pending batch");
        assert_eq!(sorted(pending.pubkeys), vec![a, b]);
        assert_eq!(pending.note_ids, vec![reply]);
        assert!(ids.is_empty());
    }

    #[test]
    fn take_queued_leaves_a_fresh_queue_for_concurrent_pushes() {
        let ids = UnknownIds::isolated();
        ids.queue_event(note(bytes(1), &[], &[], 1));
        let first = ids.take_queued();

        // Lands after the take — like a push during the drain's awaits.
        ids.queue_event(note(bytes(2), &[], &[], 2));
        let second = ids.take_queued();
        assert!(ids.take_queued().is_empty());

        assert_eq!(authors(&first), vec![bytes(1)]);
        assert_eq!(authors(&second), vec![bytes(2)]);
    }

    #[test]
    fn default_handle_shares_the_core_so_the_drains_take_and_swap_are_inert() {
        // Mirrors `nostr_client::initialize_client`: the handle is
        // `mem::take`n out of the static (leaving a `Default` behind) and
        // swapped back at the end.
        let mut slot = UnknownIds::default();
        let mut taken = std::mem::take(&mut slot);
        slot.queue_event(note(bytes(1), &[], &[], 1)); // lands mid-drain
        assert!(
            !taken.is_empty(),
            "the taken handle must see pushes to the slot"
        );
        assert_eq!(taken.take_queued().len(), 1);

        std::mem::swap(&mut slot, &mut taken);
        assert!(slot.is_empty());
        assert!(taken.is_empty());
    }

    #[test]
    fn ready_to_send_respects_max_send_wait_under_continuous_arrivals() {
        let ids = UnknownIds::isolated();
        ids.queue_event(note(bytes(1), &[], &[], 1));
        futures::executor::block_on(ids.drain_queue(|_| std::future::ready(false)));
        assert!(!ids.ready_to_send());

        // Simulate continuous arrivals resetting `last_updated` to `later` while
        // `first_updated` has already exceeded `MAX_SEND_WAIT`.
        let first = Instant::now();
        let later = first + MAX_SEND_WAIT + Duration::from_secs(1);
        {
            let mut core = ids.lock();
            core.first_updated = Some(first);
            core.last_updated = Some(later);
        }
        assert!(
            ids.ready_to_send_at(later),
            "MAX_SEND_WAIT ceiling must prevent starvation when arrivals keep resetting last_updated"
        );
    }

    #[test]
    fn failed_note_ids_are_suppressed_within_ttl() {
        let ids = UnknownIds::isolated();
        let dead = bytes(42);
        let live = bytes(43);
        let now = Instant::now();
        ids.record_failed_note_ids([dead], now);

        ids.queue_event(note(bytes(1), &[dead, live], &[], 1));
        futures::executor::block_on(ids.drain_queue(|_| std::future::ready(false)));

        let pending = ids.take_pending().expect("pending batch");
        assert!(
            !pending.note_ids.contains(&dead),
            "recently failed note ID must stay suppressed during TTL"
        );
        assert!(pending.note_ids.contains(&live));

        // After TTL expiry, the note ID becomes eligible again.
        assert!(!ids.is_failed_note_id(&dead, now + FAILED_ID_TTL + Duration::from_secs(1)));
    }
}
