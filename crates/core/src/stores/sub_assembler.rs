//! Coalescing filter assembler & true per-relay EOSE cursor planner.
//!
//! Keeps shared subscriptions lean by:
//! 1. Merging overlapping filter shapes (`(RelayUrl, kinds, tag_key)`) into
//!    minimal per-relay `Vec<Filter>` sets instead of opening one REQ per
//!    mounted component.
//! 2. Splitting newly added filter keys (authors / event IDs) into a separate
//!    un-cursored backfill filter alongside the cursored steady-state filter
//!    until EOSE, preventing new keys from being starved by an older relay EOSE
//!    cursor.
//! 3. Applying each relay's own EOSE cursor independently via
//!    [`crate::stores::subscription_coordinator::holder_cursor`] so one newly
//!    connected relay does not force every already-caught-up relay to replay
//!    its full backlog.
//!
//! All state here is pure `LazyLock<Mutex<...>>` (runtime-free) and is cleared
//! on logout and `CLIENT_GENERATION` bumps.

use nostrblue_protocol::CompactSortExt;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};

const MAX_ASSEMBLER_ENTRIES: usize = 256;
const MAX_IDS_PER_RELAY_KEY: usize = 2_048;

fn extend_bounded<T: Eq + std::hash::Hash>(
    set: &mut HashSet<T>,
    items: impl IntoIterator<Item = T>,
    cap: usize,
) {
    for item in items {
        if set.contains(&item) {
            continue;
        }
        if set.len() >= cap {
            let keep_target = cap / 2;
            let mut kept = 0usize;
            set.retain(|_| {
                let keep = kept < keep_target;
                if keep {
                    kept += 1;
                }
                keep
            });
        }
        set.insert(item);
    }
}

use nostr::event::{EventId, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::types::url::RelayUrl;
use nostr::types::Timestamp;

/// Canonical shape key for coalescing `#e` or author filters that share the
/// same kind set and limit on a given relay.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CoalesceShape {
    pub kinds: Vec<u16>,
    pub limit: Option<usize>,
}

impl CoalesceShape {
    #[allow(dead_code)]
    pub fn from_kinds(mut kinds: Vec<u16>, limit: Option<usize>) -> Self {
        kinds.sort_unstable();
        kinds.dedup();
        Self { kinds, limit }
    }
}

#[derive(Default)]
struct AssemblerState {
    generation: u64,
    /// Recency order of `(holder_id, RelayUrl)` keys for bounded LRU eviction (`E11`).
    lru_order: VecDeque<(String, RelayUrl)>,
    /// Per `(holder_id, RelayUrl)` keys that have already completed an EOSE
    /// backfill pass (authors or event IDs). Keys absent from this set are
    /// split into an un-cursored backfill filter when assembling targeted REQs.
    backfilled_authors: HashMap<(String, RelayUrl), HashSet<PublicKey>>,
    backfilled_events: HashMap<(String, RelayUrl), HashSet<EventId>>,
    /// Keys currently dispatched in an un-cursored backfill REQ awaiting EOSE
    /// on `(holder_id, RelayUrl)`. Promoted into `backfilled_*` ONLY when that
    /// relay actually sends EOSE (via [`confirm_eose_backfill`]), so a dropped
    /// or refused relay never starves newly added authors/events on reconnect.
    pending_backfill_authors: HashMap<(String, RelayUrl), HashSet<PublicKey>>,
    pending_backfill_events: HashMap<(String, RelayUrl), HashSet<EventId>>,
}

impl AssemblerState {
    fn touch_key(&mut self, key: &(String, RelayUrl)) {
        if let Some(pos) = self.lru_order.iter().position(|k| k == key) {
            self.lru_order.remove(pos);
        }
        self.lru_order.push_back(key.clone());
        while self.lru_order.len() > MAX_ASSEMBLER_ENTRIES {
            if let Some(evicted) = self.lru_order.pop_front() {
                self.backfilled_authors.remove(&evicted);
                self.backfilled_events.remove(&evicted);
                self.pending_backfill_authors.remove(&evicted);
                self.pending_backfill_events.remove(&evicted);
            }
        }
    }
}

/// Clock-skew overlap (seconds) subtracted from a relay's recorded EOSE cursor
/// so events timestamped slightly behind the relay's EOSE clock aren't skipped.
const CURSOR_OVERLAP_SECS: u64 = 120;

static ASSEMBLER: LazyLock<Mutex<AssemblerState>> =
    LazyLock::new(|| Mutex::new(AssemblerState::default()));

fn lock_state() -> std::sync::MutexGuard<'static, AssemblerState> {
    let mut guard = ASSEMBLER.lock().unwrap_or_else(|e| e.into_inner());
    let cur_gen = crate::stores::nostr_client::client_generation();
    if guard.generation != cur_gen {
        guard.generation = cur_gen;
        guard.lru_order.clear();
        guard.backfilled_authors.clear();
        guard.backfilled_events.clear();
        guard.pending_backfill_authors.clear();
        guard.pending_backfill_events.clear();
    }
    guard
}

/// Reset all coalesced backfill tracking (called on logout / account switch).
pub fn clear_assembler_state() {
    let mut guard = ASSEMBLER.lock().unwrap_or_else(|e| e.into_inner());
    guard.lru_order.clear();
    guard.backfilled_authors.clear();
    guard.backfilled_events.clear();
    guard.pending_backfill_authors.clear();
    guard.pending_backfill_events.clear();
}

/// Promote any pending un-cursored backfill keys for `(holder_id, relay_url)`
/// into the confirmed backfilled sets once that relay actually emits EOSE.
pub fn confirm_eose_backfill(holder_id: &str, relay_url: &RelayUrl) {
    let mut guard = lock_state();
    let key = (holder_id.to_string(), relay_url.clone());
    let mut touched = false;
    if let Some(pending) = guard.pending_backfill_authors.remove(&key) {
        let target = guard.backfilled_authors.entry(key.clone()).or_default();
        extend_bounded(target, pending, MAX_IDS_PER_RELAY_KEY);
        touched = true;
    }
    if let Some(pending) = guard.pending_backfill_events.remove(&key) {
        let target = guard.backfilled_events.entry(key.clone()).or_default();
        extend_bounded(target, pending, MAX_IDS_PER_RELAY_KEY);
        touched = true;
    }
    if touched {
        guard.touch_key(&key);
    }
}

/// Drop pending un-cursored backfill keys for `(holder_id, relay_url)` without
/// promoting them into `backfilled_*` (used when a one-shot coalesced fetch
/// fails or a target relay disconnects before EOSE so pending sets never leak).
pub fn discard_pending_backfill(holder_id: &str, relay_url: &RelayUrl) {
    let mut guard = lock_state();
    let key = (holder_id.to_string(), relay_url.clone());
    guard.pending_backfill_authors.remove(&key);
    guard.pending_backfill_events.remove(&key);
}

/// Apply any learned per-relay max filter limit to `filter`.
fn apply_learned_limit(relay_url: &RelayUrl, mut filter: Filter) -> Filter {
    if let Some(max_lim) = crate::stores::relay::refusal::learned_max_limit(relay_url)
        && let Some(lim) = filter.limit
        && lim > 0
        && lim > max_lim
    {
        filter.limit = Some(max_lim);
    }
    filter
}

/// Mark `authors` as having been backfilled on `(holder_id, relay_url)` so
/// subsequent re-assemblies fold them into the relay's cursored steady-state
/// filter.
#[cfg(test)]
pub fn mark_authors_backfilled(
    holder_id: &str,
    relay_url: &RelayUrl,
    authors: impl IntoIterator<Item = PublicKey>,
) {
    let mut guard = lock_state();
    let set = guard
        .backfilled_authors
        .entry((holder_id.to_string(), relay_url.clone()))
        .or_default();
    set.extend(authors);
}

/// Mark `#e` event IDs as having been backfilled on `(holder_id, relay_url)`.
#[cfg(test)]
pub fn mark_events_backfilled(
    holder_id: &str,
    relay_url: &RelayUrl,
    ids: impl IntoIterator<Item = EventId>,
) {
    let mut guard = lock_state();
    let set = guard
        .backfilled_events
        .entry((holder_id.to_string(), relay_url.clone()))
        .or_default();
    set.extend(ids);
}

/// Build per-relay targeted filters applying each relay's **own** EOSE cursor
/// independently.
///
/// For each `(relay_url, base_filter)`:
/// - If `relay_url` already has a recorded EOSE cursor for `holder_id`, we
///   apply that relay's cursor (clamped to `>= fallback_since` when provided)
///   to `base_filter` — and if `base_filter` carries authors that were NOT yet
///   backfilled on `(holder_id, relay_url)`, those new authors are split into a
///   sibling un-cursored backfill filter using `fallback_since` so newly
///   followed authors are never starved by an older relay cursor.
/// - If `relay_url` has no EOSE cursor yet, `base_filter` uses `fallback_since`
///   directly (without resetting other relays' cursors!).
pub fn build_per_relay_cursored_targets(
    holder_id: &str,
    relay_filters: Vec<(RelayUrl, Filter)>,
    fallback_since: Option<Timestamp>,
) -> Vec<(RelayUrl, Vec<Filter>)> {
    let mut by_relay: HashMap<RelayUrl, Vec<Filter>> = HashMap::new();
    let mut state = lock_state();

    for (relay_url, base_filter) in relay_filters {
        let base_filter = apply_learned_limit(&relay_url, base_filter);
        let cursor = crate::stores::subscription_coordinator::holder_cursor(holder_id, &relay_url);
        let entry = by_relay.entry(relay_url.clone()).or_default();
        let key = (holder_id.to_string(), relay_url.clone());

        match cursor {
            Some(cursor_secs) => {
                // Keep each relay's own EOSE cursor independently (with overlap
                // for clock skew) — NEVER clamp a slower relay upward to a
                // faster relay's `fallback_since`.
                let effective_since =
                    Timestamp::from(cursor_secs.saturating_sub(CURSOR_OVERLAP_SECS));
                if let Some(ref authors) = base_filter.authors
                    && !authors.is_empty()
                {
                    let mut cursored_authors = Vec::new();
                    let mut new_authors = Vec::new();
                    {
                        let backfilled = state.backfilled_authors.get(&key);
                        for &pk in authors {
                            if backfilled.is_some_and(|set| set.contains(&pk)) {
                                cursored_authors.push(pk);
                            } else {
                                new_authors.push(pk);
                            }
                        }
                    }
                    if !cursored_authors.is_empty() {
                        let mut f = base_filter.clone();
                        f.authors = Some(cursored_authors.into_iter().collect());
                        f = f.since(effective_since);
                        entry.push(f);
                    }
                    if !new_authors.is_empty() {
                        state.touch_key(&key);
                        let pending = state.pending_backfill_authors.entry(key).or_default();
                        extend_bounded(pending, new_authors.iter().copied(), MAX_IDS_PER_RELAY_KEY);
                        let mut f = base_filter;
                        f.authors = Some(new_authors.into_iter().collect());
                        if let Some(fb) = fallback_since {
                            f = f.since(fb);
                        }
                        entry.push(f);
                    }
                } else {
                    entry.push(base_filter.since(effective_since));
                }
            }
            None => {
                if let Some(ref authors) = base_filter.authors {
                    state.touch_key(&key);
                    let pending = state.pending_backfill_authors.entry(key).or_default();
                    extend_bounded(pending, authors.iter().copied(), MAX_IDS_PER_RELAY_KEY);
                }
                let f = match fallback_since {
                    Some(fb) => base_filter.since(fb),
                    None => base_filter,
                };
                entry.push(f);
            }
        }
    }

    let mut out: Vec<(RelayUrl, Vec<Filter>)> = by_relay
        .into_iter()
        .filter(|(_, filters)| !filters.is_empty())
        .collect();
    out.sort_compact_by(|(a, _), (b, _)| a.cmp(b));
    out
}

/// Coalesce multiple `#e` subscription requests sharing the same `CoalesceShape`
/// on each relay into minimal per-relay filters, splitting newly added event
/// IDs into an un-cursored backfill filter when the relay already has a cursor.
#[allow(dead_code)]
pub fn coalesce_event_tag_filters(
    holder_id: &str,
    requests: Vec<(RelayUrl, CoalesceShape, EventId)>,
    fallback_since: Option<Timestamp>,
) -> Vec<(RelayUrl, Vec<Filter>)> {
    let mut grouped: HashMap<(RelayUrl, CoalesceShape), BTreeSet<EventId>> = HashMap::new();
    for (url, shape, eid) in requests {
        grouped.entry((url, shape)).or_default().insert(eid);
    }

    let mut by_relay: HashMap<RelayUrl, Vec<Filter>> = HashMap::new();
    let mut state = lock_state();

    for ((relay_url, shape), ids) in grouped {
        let cursor = crate::stores::subscription_coordinator::holder_cursor(holder_id, &relay_url);
        let kinds: Vec<Kind> = shape.kinds.iter().copied().map(Kind::from).collect();
        let entry = by_relay.entry(relay_url.clone()).or_default();
        let key = (holder_id.to_string(), relay_url.clone());

        match cursor {
            Some(cursor_secs) => {
                let mut cursored_ids = Vec::new();
                let mut fresh_ids = Vec::new();
                {
                    let backfilled = state.backfilled_events.get(&key);
                    for id in ids {
                        if backfilled.is_some_and(|set| set.contains(&id)) {
                            cursored_ids.push(id);
                        } else {
                            fresh_ids.push(id);
                        }
                    }
                }
                if !cursored_ids.is_empty() {
                    let mut f = Filter::new()
                        .kinds(kinds.clone())
                        .events(cursored_ids)
                        .since(Timestamp::from(cursor_secs.saturating_sub(CURSOR_OVERLAP_SECS)));
                    if let Some(lim) = shape.limit {
                        f = f.limit(lim);
                    }
                    entry.push(apply_learned_limit(&relay_url, f));
                }
                if !fresh_ids.is_empty() {
                    state.touch_key(&key);
                    let pending = state.pending_backfill_events.entry(key).or_default();
                    extend_bounded(pending, fresh_ids.iter().copied(), MAX_IDS_PER_RELAY_KEY);
                    let mut f = Filter::new().kinds(kinds).events(fresh_ids);
                    if let Some(fb) = fallback_since {
                        f = f.since(fb);
                    }
                    if let Some(lim) = shape.limit {
                        f = f.limit(lim);
                    }
                    entry.push(apply_learned_limit(&relay_url, f));
                }
            }
            None => {
                state.touch_key(&key);
                let pending = state.pending_backfill_events.entry(key).or_default();
                extend_bounded(pending, ids.iter().copied(), MAX_IDS_PER_RELAY_KEY);
                let mut f = Filter::new().kinds(kinds).events(ids);
                if let Some(fb) = fallback_since {
                    f = f.since(fb);
                }
                if let Some(lim) = shape.limit {
                    f = f.limit(lim);
                }
                entry.push(apply_learned_limit(&relay_url, f));
            }
        }
    }

    let mut out: Vec<(RelayUrl, Vec<Filter>)> = by_relay
        .into_iter()
        .filter(|(_, filters)| !filters.is_empty())
        .collect();
    out.sort_compact_by(|(a, _), (b, _)| a.cmp(b));
    out
}

#[cfg(any(test, feature = "test-support"))]
pub static SUB_ASSEMBLER_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::key::Keys;

    #[test]
    fn per_relay_cursors_stay_independent_and_split_new_authors() {
        let _lock = SUB_ASSEMBLER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        clear_assembler_state();
        let holder = "test:sub_assembler:authors";
        let r1 = RelayUrl::parse("wss://r1.example.com").unwrap();
        let r2 = RelayUrl::parse("wss://r2.example.com").unwrap();
        let a1 = Keys::generate().public_key();
        let a2 = Keys::generate().public_key();

        // Mark r1 as EOSE'd at t=5000 with author a1 already backfilled; r2 has no cursor.
        crate::stores::subscription_coordinator::record_holder_eose(holder, r1.clone(), 5_000);
        mark_authors_backfilled(holder, &r1, [a1]);

        let targets = build_per_relay_cursored_targets(
            holder,
            vec![
                (
                    r1.clone(),
                    Filter::new().kind(Kind::TextNote).authors([a1, a2]),
                ),
                (r2.clone(), Filter::new().kind(Kind::TextNote).author(a1)),
            ],
            Some(Timestamp::from(1_000)),
        );

        assert_eq!(targets.len(), 2);
        let (_, r1_filters) = targets.iter().find(|(u, _)| u == &r1).unwrap();
        assert_eq!(
            r1_filters.len(),
            2,
            "r1 must split cursored a1 (since=4880) and fresh a2 (since=1000)"
        );
        assert!(r1_filters.iter().any(|f| {
            f.since == Some(Timestamp::from(5_000 - CURSOR_OVERLAP_SECS))
                && f.authors.as_ref().is_some_and(|s| s.contains(&a1) && !s.contains(&a2))
        }));
        assert!(r1_filters.iter().any(|f| {
            f.since == Some(Timestamp::from(1_000))
                && f.authors.as_ref().is_some_and(|s| s.contains(&a2) && !s.contains(&a1))
        }));

        // Before r1 EOSEs again, a2 must STILL be treated as un-backfilled (not starved).
        let targets_before_eose = build_per_relay_cursored_targets(
            holder,
            vec![(
                r1.clone(),
                Filter::new().kind(Kind::TextNote).authors([a1, a2]),
            )],
            Some(Timestamp::from(1_000)),
        );
        assert_eq!(targets_before_eose[0].1.len(), 2);

        // Once r1 emits EOSE, pending backfill promotes a2 into cursored set.
        crate::stores::subscription_coordinator::record_holder_eose(holder, r1.clone(), 5_500);
        let targets_after_eose = build_per_relay_cursored_targets(
            holder,
            vec![(
                r1.clone(),
                Filter::new().kind(Kind::TextNote).authors([a1, a2]),
            )],
            Some(Timestamp::from(1_000)),
        );
        assert_eq!(targets_after_eose[0].1.len(), 1);
        assert_eq!(
            targets_after_eose[0].1[0].since,
            Some(Timestamp::from(5_500 - CURSOR_OVERLAP_SECS))
        );

        // r2 has no cursor -> gets fallback_since=1000 without affecting r1's cursor.
        let (_, r2_filters) = targets.iter().find(|(u, _)| u == &r2).unwrap();
        assert_eq!(r2_filters.len(), 1);
        assert_eq!(r2_filters[0].since, Some(Timestamp::from(1_000)));
    }

    #[test]
    fn coalesces_event_tag_filters_and_splits_fresh_ids() {
        let _lock = SUB_ASSEMBLER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        clear_assembler_state();
        let holder = "test:sub_assembler:events";
        let r1 = RelayUrl::parse("wss://r1.example.com").unwrap();
        let e1 = EventId::from_byte_array([1u8; 32]);
        let e2 = EventId::from_byte_array([2u8; 32]);
        let e3 = EventId::from_byte_array([3u8; 32]);

        crate::stores::subscription_coordinator::record_holder_eose(holder, r1.clone(), 9_000);
        mark_events_backfilled(holder, &r1, [e1, e2]);

        let shape = CoalesceShape::from_kinds(vec![1018], Some(0));
        let assembled = coalesce_event_tag_filters(
            holder,
            vec![
                (r1.clone(), shape.clone(), e1),
                (r1.clone(), shape.clone(), e2),
                (r1.clone(), shape, e3),
            ],
            None,
        );
        assert_eq!(assembled.len(), 1);
        let filters = &assembled[0].1;
        assert_eq!(filters.len(), 2, "must coalesce e1+e2 under cursor and keep fresh e3 un-cursored");
        assert!(filters.iter().any(|f| f.since == Some(Timestamp::from(9_000 - CURSOR_OVERLAP_SECS))));
        assert!(filters.iter().any(|f| f.since.is_none()));
    }

    #[test]
    fn event_tag_backfill_drains_on_eose_or_discard_and_stays_bounded() {
        let _lock = SUB_ASSEMBLER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        clear_assembler_state();
        let holder = "polls:votes";
        let r1 = RelayUrl::parse("wss://r1.example.com").unwrap();
        let shape = CoalesceShape::from_kinds(vec![1018], Some(500));

        // Simulate flooding more than MAX_IDS_PER_RELAY_KEY distinct poll IDs without EOSE.
        let mut reqs = Vec::new();
        for i in 0..(MAX_IDS_PER_RELAY_KEY + 250) {
            let mut bytes = [0u8; 32];
            bytes[..8].copy_from_slice(&(i as u64).to_be_bytes());
            reqs.push((r1.clone(), shape.clone(), EventId::from_byte_array(bytes)));
        }
        let _ = coalesce_event_tag_filters(holder, reqs, None);
        {
            let st = lock_state();
            let key = (holder.to_string(), r1.clone());
            let pending_len = st
                .pending_backfill_events
                .get(&key)
                .map_or(0, HashSet::len);
            assert!(
                pending_len <= MAX_IDS_PER_RELAY_KEY,
                "pending_backfill_events must stay bounded at <= {MAX_IDS_PER_RELAY_KEY}, got {pending_len}"
            );
            assert!(
                st.lru_order.contains(&key),
                "coalesce_event_tag_filters must register key in LRU order"
            );
        }

        // Discarding on failed fetch drains pending without promoting into backfilled_events.
        discard_pending_backfill(holder, &r1);
        {
            let st = lock_state();
            let key = (holder.to_string(), r1.clone());
            assert!(!st.pending_backfill_events.contains_key(&key));
            assert!(!st.backfilled_events.contains_key(&key));
        }

        // A subsequent successful pass + EOSE cursor drains pending and promotes to cursored.
        let p1 = EventId::from_byte_array([0xAA; 32]);
        let p2 = EventId::from_byte_array([0xBB; 32]);
        let _ = coalesce_event_tag_filters(holder, vec![(r1.clone(), shape.clone(), p1)], None);
        crate::stores::subscription_coordinator::record_holder_eose(holder, r1.clone(), 12_000);
        {
            let st = lock_state();
            let key = (holder.to_string(), r1.clone());
            assert!(!st.pending_backfill_events.contains_key(&key));
            assert!(st.backfilled_events.get(&key).is_some_and(|s| s.contains(&p1)));
        }
        let next = coalesce_event_tag_filters(
            holder,
            vec![
                (r1.clone(), shape.clone(), p1),
                (r1.clone(), shape, p2),
            ],
            None,
        );
        assert_eq!(next[0].1.len(), 2);
        assert!(next[0]
            .1
            .iter()
            .any(|f| f.since == Some(Timestamp::from(12_000 - CURSOR_OVERLAP_SECS))));
        assert!(next[0].1.iter().any(|f| f.since.is_none()));
        discard_pending_backfill(holder, &r1);
    }
}
