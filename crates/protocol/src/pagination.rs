use crate::sort::CompactSortExt;
use std::collections::HashMap;

use nostr::types::time::Timestamp;
use nostr::types::url::RelayUrl;

pub const GAP_THRESHOLD_SECS: u64 = 3600;
const MAX_FUTURE_SKEW_SECS: u64 = 120;

pub fn is_likely_future(ts: Timestamp) -> bool {
    ts.as_secs() > Timestamp::now().as_secs().saturating_add(MAX_FUTURE_SKEW_SECS)
}

pub fn is_likely_future_secs(secs: u64) -> bool {
    secs > Timestamp::now().as_secs().saturating_add(MAX_FUTURE_SKEW_SECS)
}

pub fn safe_cursor_from_timestamps(timestamps: &[u64]) -> Option<u64> {
    if timestamps.is_empty() {
        return None;
    }
    if timestamps.len() == 1 {
        return Some(timestamps[0].saturating_sub(1));
    }
    let mut sorted: Vec<u64> = timestamps.to_vec();
    sorted.sort_compact_by(|a, b| b.cmp(a));
    for i in 0..sorted.len() - 1 {
        if sorted[i].saturating_sub(sorted[i + 1]) >= GAP_THRESHOLD_SECS {
            return Some(sorted[i].saturating_sub(1));
        }
    }
    Some(sorted.last().copied().unwrap().saturating_sub(1))
}

/// Merge one backward page into an existing profile-tab event list.
///
/// Deduplicates by event id before appending: the inclusive-`until`
/// overlap (see [`BackwardPageCursor`]) re-serves the boundary second and
/// a misbehaving relay can echo already-loaded events — without the id
/// filter those render twice. Keeps the newest-first order and returns
/// how many events were actually appended: a page that appends nothing
/// is the pagination stop (the `BackwardPageCursor` non-advancing-page
/// rule applied at the display layer; a per-relay loading cursor
/// "treats that as the bottom").
pub fn merge_page_events(
    existing: Vec<nostr::event::Event>,
    incoming: Vec<nostr::event::Event>,
) -> (Vec<nostr::event::Event>, usize) {
    let mut seen: std::collections::HashSet<nostr::event::EventId> =
        existing.iter().map(|e| e.id).collect();
    let mut merged = existing;
    let mut appended = 0usize;
    for event in incoming {
        if seen.insert(event.id) {
            merged.push(event);
            appended += 1;
        }
    }
    merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    (merged, appended)
}

/// Backward-cursor clamp for profile pagination: the next page's `until`
/// is the deepest point reached so far — never newer than a previous
/// cursor (a regressing cursor re-fetches the same window forever) and
/// never newer than the last page's floor. Inclusive at `floor`:
/// same-second events are re-served and rejected by dedup
/// (NIP-67 tie-safe — see [`BackwardPageCursor::next_until`]).
///
/// Note: unlike [`safe_cursor_from_timestamps`], no gap heuristic — a
/// single author's timeline routinely has legitimate hour-long posting
/// gaps, and pinning the cursor above one re-serves the events below it.
pub fn clamped_cursor(old: Option<u64>, floor: Option<u64>) -> Option<u64> {
    match (old, floor) {
        (Some(old), Some(floor)) => Some(old.min(floor)),
        (Some(old), None) => Some(old),
        (None, floor) => floor,
    }
}

/// Backward-pagination cursor over raw (pre-classification) event
/// timestamps — a global-fetch port of the per-relay loading cursor.
///
/// `reached` is the running minimum `created_at` observed across pages.
/// The next page requests `until = reached` **inclusively**: the boundary
/// second is re-sent and rejected by dedup (NIP-67 tie-safe — stepping
/// below the boundary could skip events sharing the timestamp; the usual
/// overlap rule is the same: "until re-sends the boundary ts
/// (dupes rejected)").
///
/// A page that delivers nothing strictly older than `reached` makes no
/// progress and must end pagination instead of looping (the per-relay
/// cursor rule:
/// "a non-advancing page should end the relay, not re-loop"). This is the
/// guard against the pagination fixed point where a display-level gap
/// heuristic re-derived the same cursor forever and `load_more` re-issued
/// identical REQs on every scroll trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackwardPageCursor {
    reached: Option<u64>,
}

impl BackwardPageCursor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear the session (feed switch / refresh re-arms pagination).
    pub fn reset(&mut self) {
        self.reached = None;
    }

    /// Oldest raw timestamp reached so far (for status display).
    pub fn reached(&self) -> Option<u64> {
        self.reached
    }

    /// The `until` bound for the next page: inclusive at `reached`, so the
    /// boundary second is re-requested and same-timestamp events (NIP-67
    /// ties) are never skipped. Dedup rejects the already-seen ones.
    pub fn next_until(&self) -> Option<u64> {
        self.reached
    }

    /// Fold one page's raw floor (min `created_at` of the fetched events,
    /// pre-classification) and report whether the page advanced.
    ///
    /// `request_bound` is the `until` this page was asked with: a
    /// misbehaving relay answering above the bound must never move the
    /// cursor up, so the floor is clamped to it.
    ///
    /// Returns `true` when the page delivered at least one event strictly
    /// older than everything previously observed (`false` = empty raw page
    /// or a non-advancing echo page → settle the window).
    pub fn fold_page(&mut self, page_floor: Option<u64>, request_bound: Option<u64>) -> bool {
        self.fold_page_with_density(page_floor, request_bound, false)
    }

    /// Fold one union page with dense-second awareness (`E11`): when
    /// `at_limit` is `true` and `floor == current` (a full page of events
    /// sharing the exact boundary second `current`), step `reached` back to
    /// `current - 1` so union pagination walks past a burst second instead of
    /// prematurely settling as exhausted.
    pub fn fold_page_with_density(
        &mut self,
        page_floor: Option<u64>,
        request_bound: Option<u64>,
        at_limit: bool,
    ) -> bool {
        let Some(floor) = page_floor else {
            return false;
        };
        let floor = match request_bound {
            Some(bound) => floor.min(bound),
            None => floor,
        };
        match self.reached {
            None => {
                self.reached = Some(floor);
                true
            }
            Some(current) if floor < current => {
                self.reached = Some(floor);
                true
            }
            Some(current) if at_limit && floor == current && current > 0 => {
                self.reached = Some(current - 1);
                true
            }
            Some(_) => false,
        }
    }
}

/// Consecutive stalled (non-EOSE) folds before a relay is retired.
/// Three strikes × the W1 page deadline (~10s) ≈ a typical
/// silence-watchdog tolerance: a network blip keeps the window open, a
/// permanently dead relay cannot pin `exhausted` forever. Retirement is
/// no longer permanent — see [`STALL_RETIRE_COOLDOWN_SECS`].
const STALL_STRIKE_OUT: u8 = 3;

/// How long a strike-out retirement lasts before the relay is
/// re-admitted by planning. The strike heuristic measures OUR page
/// deadline, not relay liveness: a relay that EOSEs just past the
/// deadline (routine for 100-event pages against 400-author filters)
/// takes one strike per page and would otherwise be excluded for the
/// whole session, silently dropping its (possibly unique) events. On
/// re-admission the relay keeps its `reached` floor, so it resumes
/// from its own depth instead of re-walking from the global bound.
pub const STALL_RETIRE_COOLDOWN_SECS: u64 = 120;

/// Per-relay paging position: how far back one relay has actually
/// delivered, and whether it has bottomed out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RelayCursor {
    /// Oldest raw `created_at` this relay has delivered across settled
    /// pages (the reached floor moves only on a clean EOSE — deliveries on a
    /// stalled page never move it).
    reached: Option<u64>,
    /// Set once the relay answered an empty or non-advancing page with a
    /// clean EOSE: nothing strictly older is reachable on it. Also set
    /// by strike-out (see [`STALL_STRIKE_OUT`]) after repeated stalls.
    done: bool,
    /// Wall-clock seconds at strike-out retirement (`None` for genuine
    /// EOSE exhaustion, which must never re-arm). Used by
    /// [`RelayCursorSet::rearm_retired`] to re-admit retired relays
    /// after [`STALL_RETIRE_COOLDOWN_SECS`].
    retired_at: Option<u64>,
    /// Consecutive stalled folds (device evidence: 11 straight
    /// `advanced=false, done=7/8` folds against one dead relay). Reset
    /// to zero by any settled page.
    stall_strikes: u8,
}

/// Per-relay backward-pagination cursors — a pull-model port of
/// the per-relay loading cursor for the home feed.
///
/// Where [`BackwardPageCursor`] keeps one global floor for the union
/// fetch, `RelayCursorSet` lets every relay walk its own timeline: a
/// relay is next asked just below **its own** oldest delivery, so a
/// sparse relay stops re-serving the window a denser relay already paged
/// past (the ~40% duplicate work seen in live logs).
///
/// Two deliberate deviations from the classic per-relay pager:
/// - **Inclusive overlap**: the next page asks `until = reached` (not
///   `reached - 1`) so events sharing the boundary second are re-sent
///   and dedup rejects the seen ones — NIP-67 tie-safe, same rule as
///   [`BackwardPageCursor::next_until`]. A relay whose next page holds
///   nothing *strictly older* is done either way.
/// - **No armed/requested split**: pages are pulled synchronously per
///   `load_more` trigger, so there is no parked REQ to re-arm — the
///   `until` for a relay's next page is derived from `reached` on
///   demand. A relay that has never delivered (or churned into the
///   pool mid-session) arms at the caller's global bound instead.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayCursorSet {
    cursors: HashMap<RelayUrl, RelayCursor>,
}

impl RelayCursorSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear the session (feed switch / refresh re-arms pagination).
    pub fn reset(&mut self) {
        self.cursors.clear();
    }

    /// Re-admit relays retired by strike-out once their cooldown has
    /// elapsed. Genuine EOSE exhaustion (`done` with no `retired_at`)
    /// is permanent until [`RelayCursorSet::reset`]. Strikes are
    /// cleared but `reached` is preserved, so the re-admitted relay
    /// resumes from its own depth instead of re-walking the window
    /// from the global bound. Returns how many relays were re-admitted
    /// (for logging).
    pub fn rearm_retired(&mut self, now_secs: u64, cooldown_secs: u64) -> usize {
        let mut re_armed = 0;
        for cursor in self.cursors.values_mut() {
            if !cursor.done {
                continue;
            }
            let Some(retired_at) = cursor.retired_at else {
                continue; // genuine exhaustion: never re-arm
            };
            if now_secs.saturating_sub(retired_at) >= cooldown_secs {
                cursor.done = false;
                cursor.retired_at = None;
                cursor.stall_strikes = 0;
                re_armed += 1;
            }
        }
        re_armed
    }

    /// Drop entries for relays that left the connected snapshot. The
    /// pool churns constantly (relays go to sleep and reconnect); stale
    /// entries would otherwise pin `deepest_reached` and `exhausted`
    /// against relays no page will ever ask again.
    pub fn retain_live(&mut self, live: &[RelayUrl]) {
        self.cursors.retain(|url, _| live.contains(url));
    }

    /// True once this relay answered an empty or non-advancing page
    /// with a clean EOSE — nothing older to ask it for.
    pub fn is_done(&self, url: &RelayUrl) -> bool {
        self.cursors.get(url).is_some_and(|c| c.done)
    }

    /// The `until` bound for this relay's next page: **inclusive** at
    /// its own `reached` (boundary second re-sent, dedup rejects). A
    /// relay that has never delivered arms at the global bound (the
    /// initial load's floor for the first page, the current deepest
    /// point for a relay that churned in mid-session); `None` only when
    /// even the global bound is unknown (unbounded first page).
    pub fn until_for(&self, url: &RelayUrl, global_bound: Option<u64>) -> Option<u64> {
        match self.cursors.get(url) {
            Some(c) => c.reached.or(global_bound),
            None => global_bound,
        }
    }

    /// Fold one relay's page and report whether it advanced.
    ///
    /// * `floor` — min raw `created_at` this relay delivered on the
    ///   page (`None` = empty page).
    /// * `request_bound` — the `until` this page carried; a
    ///   misbehaving relay answering above the bound must never move
    ///   the cursor up.
    /// * `settled` — the page ended with a clean EOSE. `false` = the
    ///   relay stalled (CLOSE notice, silent past the deadline,
    ///   disconnected, or the subscribe failed): its deliveries still
    ///   surface in the page union, but the cursor never moves on a
    ///   stalled page and the relay is **never** marked done on a single
    ///   stall — a silent relay must not be mistaken for an empty one
    ///   (stalled relays are "kept, retry on advance").
    ///   Repeated stalls accumulate [`STALL_STRIKE_OUT`] strikes and then
    ///   retire the relay for the session — the backward-pager
    ///   rule that the window settles once every
    ///   relay is "done **or stalled**" — without this, one dead relay
    ///   pins `exhausted` false forever and `load_more` spins (observed
    ///   11 consecutive non-advancing folds at `done=7/8`).
    pub fn fold_page(
        &mut self,
        url: &RelayUrl,
        floor: Option<u64>,
        request_bound: Option<u64>,
        settled: bool,
        handshake_slow: bool,
    ) -> bool {
        self.fold_page_with_density(url, floor, request_bound, settled, handshake_slow, false)
    }

    /// Fold one relay's page with dense-second awareness.
    ///
    /// When `at_limit` is `true` and `floor == current` (a full page of events
    /// sharing the exact boundary second `current`), step `reached` back to
    /// `current - 1` so pagination walks past a dense burst second instead of
    /// prematurely retiring the relay. Short echo pages (`at_limit == false`)
    /// still terminate cleanly as before.
    pub fn fold_page_with_density(
        &mut self,
        url: &RelayUrl,
        floor: Option<u64>,
        request_bound: Option<u64>,
        settled: bool,
        handshake_slow: bool,
        at_limit: bool,
    ) -> bool {
        let cursor = self.cursors.entry(url.clone()).or_default();
        if !settled {
            // R3 review: a completed subscribe handshake that consumed
            // >2/3 of the page deadline leaves the collect loop an
            // ε-second window — an empty page from it says nothing about
            // relay liveness, so the stall strike is withheld (neither
            // incremented nor reset: the page is not strike evidence in
            // either direction). Slow-but-delivering relays otherwise
            // cycled retire → 120s re-admit → retire. A subscribe that
            // TIMED OUT stays strike-eligible (the half-open case W1
            // targets — see fetching.rs).
            if handshake_slow {
                return false;
            }
            cursor.stall_strikes = cursor.stall_strikes.saturating_add(1);
            if cursor.stall_strikes >= STALL_STRIKE_OUT && !cursor.done {
                cursor.done = true;
                cursor.retired_at = Some(Timestamp::now().as_secs());
                log::info!(
                    "Relay {} retired after {} consecutive stalled pages (strike-out; re-admitted after {}s cooldown)",
                    url,
                    cursor.stall_strikes,
                    STALL_RETIRE_COOLDOWN_SECS
                );
            }
            return false;
        }
        cursor.stall_strikes = 0;
        let Some(raw_floor) = floor else {
            // Empty page at EOSE is the gap-proof stop: `until`+`limit`
            // skips gaps, so "nothing matched" means nothing older
            // exists on this relay.
            cursor.done = true;
            return false;
        };
        let floor = match request_bound {
            Some(bound) => raw_floor.min(bound),
            None => raw_floor,
        };
        match cursor.reached {
            None => {
                cursor.reached = Some(floor);
                true
            }
            Some(current) if floor < current => {
                cursor.reached = Some(floor);
                true
            }
            Some(current) if at_limit && floor == current && current > 0 => {
                cursor.reached = Some(current - 1);
                true
            }
            // Echo page (nothing strictly older than already reached —
            // with the inclusive overlap this includes pure-boundary
            // duplicates): end the relay instead of re-looping.
            Some(_) => {
                cursor.done = true;
                false
            }
        }
    }

    /// Oldest raw timestamp any relay has delivered (for status display
    /// and as the global bound for newly armed relays). Relays that
    /// never delivered don't hold it back.
    pub fn deepest_reached(&self) -> Option<u64> {
        self.cursors.values().filter_map(|c| c.reached).min()
    }

    /// True when every live relay has bottomed out. **Stalled relays do
    /// not count**: exhaustion requires answered-empty relays, so a
    /// network hiccup keeps the window open and the sentinel keeps
    /// retrying instead of permanently settling the feed (the
    /// non-advancing echo case is what actually ends sessions). The one
    /// exception is strike-out (see [`STALL_STRIKE_OUT`]): a relay that
    /// stalled that many times consecutively counts as done here, so a
    /// dead relay settles the window as "stopped early" instead of
    /// spinning `load_more` forever (the backward-pager rule:
    /// exhausted = every relay done **or stalled**).
    pub fn exhausted(&self, live: &[RelayUrl]) -> bool {
        !live.is_empty() && live.iter().all(|url| self.is_done(url))
    }

    /// How many live relays are done (logging only).
    pub fn done_count(&self, live: &[RelayUrl]) -> usize {
        live.iter().filter(|url| self.is_done(url)).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_cursor_empty() {
        assert_eq!(safe_cursor_from_timestamps(&[]), None);
    }

    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::prelude::Keys;

    fn note(keys: &Keys, secs: u64, content: &str) -> nostr::event::Event {
        EventBuilder::new(Kind::TextNote, content)
            .custom_created_at(Timestamp::from(secs))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn merge_page_events_appends_and_keeps_newest_first() {
        let keys = Keys::generate();
        let a = note(&keys, 1000, "a");
        let b = note(&keys, 900, "b");
        let c = note(&keys, 800, "c");
        let (merged, appended) = merge_page_events(vec![a], vec![c, b]);
        assert_eq!(appended, 2);
        assert_eq!(merged.len(), 3);
        let ts: Vec<u64> = merged.iter().map(|e| e.created_at.as_secs()).collect();
        assert_eq!(ts, vec![1000, 900, 800]);
    }

    #[test]
    fn merge_page_events_rejects_boundary_overlap() {
        let keys = Keys::generate();
        let a = note(&keys, 1000, "a");
        let b = note(&keys, 900, "b");
        // Inclusive-`until` overlap re-serves `a`; only `c` is new.
        let c = note(&keys, 800, "c");
        let (merged, appended) = merge_page_events(vec![a.clone(), b], vec![a, c]);
        assert_eq!(appended, 1);
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn merge_page_events_pure_echo_appends_nothing() {
        let keys = Keys::generate();
        let a = note(&keys, 1000, "a");
        let b = note(&keys, 900, "b");
        let (merged, appended) = merge_page_events(vec![a.clone(), b.clone()], vec![a, b]);
        assert_eq!(appended, 0, "non-advancing page appends nothing");
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn clamped_cursor_never_regresses() {
        // Page floor above the current cursor (echo / misbehaving relay):
        // the cursor must not climb back up.
        assert_eq!(clamped_cursor(Some(800), Some(900)), Some(800));
    }

    #[test]
    fn clamped_cursor_advances_to_page_floor() {
        assert_eq!(clamped_cursor(Some(800), Some(500)), Some(500));
    }

    #[test]
    fn clamped_cursor_seeds_from_either_side() {
        assert_eq!(clamped_cursor(None, Some(500)), Some(500));
        assert_eq!(clamped_cursor(Some(800), None), Some(800));
        assert_eq!(clamped_cursor(None, None), None);
    }

    #[test]
    fn safe_cursor_single() {
        assert_eq!(safe_cursor_from_timestamps(&[1000]), Some(999));
    }

    #[test]
    fn safe_cursor_tight_cluster() {
        assert_eq!(
            safe_cursor_from_timestamps(&[1000, 990, 980]),
            Some(979)
        );
    }

    #[test]
    fn safe_cursor_outlier_ignored() {
        let now = 1_000_000;
        assert_eq!(
            safe_cursor_from_timestamps(&[now, now - 100, now - 50_000]),
            Some(now - 100 - 1)
        );
    }

    #[test]
    fn safe_cursor_two_clusters() {
        let now = 1_000_000;
        assert_eq!(
            safe_cursor_from_timestamps(&[now, now - 100, now - 30_000, now - 30_100]),
            Some(now - 100 - 1)
        );
    }

    #[test]
    fn safe_cursor_no_gap() {
        let now = 1_000_000;
        assert_eq!(
            safe_cursor_from_timestamps(&[now, now - 100, now - 200]),
            Some(now - 200 - 1)
        );
    }

    #[test]
    fn backward_cursor_empty_page_does_not_advance() {
        let mut c = BackwardPageCursor::new();
        assert!(!c.fold_page(None, Some(1_000)));
        assert_eq!(c.next_until(), None);
    }

    #[test]
    fn backward_cursor_first_page_sets_reached() {
        let mut c = BackwardPageCursor::new();
        assert!(c.fold_page(Some(800), Some(1_000)));
        assert_eq!(c.reached(), Some(800));
        // Inclusive overlap: the next page re-asks AT the floor, not below.
        assert_eq!(c.next_until(), Some(800));
    }

    #[test]
    fn backward_cursor_strictly_older_page_advances() {
        let mut c = BackwardPageCursor::new();
        assert!(c.fold_page(Some(800), Some(1_000)));
        assert!(c.fold_page(Some(500), Some(800)));
        assert_eq!(c.next_until(), Some(500));
    }

    #[test]
    fn backward_cursor_non_advancing_page_settles() {
        let mut c = BackwardPageCursor::new();
        assert!(c.fold_page(Some(800), Some(1_000)));
        // Echo page: floor at/above the running floor (nothing strictly older).
        assert!(!c.fold_page(Some(800), Some(800)));
        assert!(!c.fold_page(Some(900), Some(800)));
        // Cursor unchanged by the echo pages.
        assert_eq!(c.next_until(), Some(800));
    }

    #[test]
    fn backward_cursor_clamps_floors_above_request_bound() {
        let mut c = BackwardPageCursor::new();
        assert!(c.fold_page(Some(800), Some(1_000)));
        // Misbehaving relay answers above the asked bound: clamp, never climb.
        assert!(!c.fold_page(Some(950), Some(800)));
        assert_eq!(c.next_until(), Some(800));
    }

    #[test]
    fn backward_cursor_unbounded_first_page_uses_floor_verbatim() {
        let mut c = BackwardPageCursor::new();
        assert!(c.fold_page(Some(123), None));
        assert_eq!(c.next_until(), Some(123));
    }

    #[test]
    fn backward_cursor_reset_rearms_session() {
        let mut c = BackwardPageCursor::new();
        assert!(c.fold_page(Some(800), Some(1_000)));
        c.reset();
        assert_eq!(c.next_until(), None);
        // A fresh session starts from the next page's floor.
        assert!(c.fold_page(Some(900), Some(1_000)));
        assert_eq!(c.next_until(), Some(900));
    }

    // ── RelayCursorSet: per-relay loading-cursor semantics ──

    fn url(name: &str) -> RelayUrl {
        RelayUrl::parse(name).unwrap()
    }

    /// "unarmedRelayIsNotRequestedAndSitsAtTheFloor" — a relay that has
    /// never delivered arms at the global bound.
    #[test]
    fn relay_cursors_first_arm_uses_global_bound() {
        let cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(1_000));
        assert_eq!(cursors.until_for(&a, None), None);
        assert!(!cursors.is_done(&a));
    }

    /// "firstAdvanceRequestsTheFloorThenSubsequentPagesStepBelowReached",
    /// with our inclusive-overlap deviation: the next page re-asks AT
    /// the reached floor (boundary second re-sent, dedup rejects), not
    /// `reached - 1`.
    #[test]
    fn relay_cursors_next_until_is_inclusive_at_reached() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(800));
    }

    #[test]
    fn relay_cursor_steps_past_dense_single_second_when_at_limit() {
        let a = RelayUrl::parse("wss://a.example.com").unwrap();
        let mut cursors = RelayCursorSet::default();
        assert!(cursors.fold_page_with_density(&a, Some(800), Some(1_000), true, false, true));
        // Full page all at t=800: step past to 799 instead of terminating.
        assert!(cursors.fold_page_with_density(&a, Some(800), Some(800), true, false, true));
        assert!(!cursors.is_done(&a));
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(799));
        // Subsequent short echo at 799 terminates cleanly.
        assert!(!cursors.fold_page_with_density(&a, Some(799), Some(799), true, false, false));
        assert!(cursors.is_done(&a));
    }

    /// "emptyPageMarksRelayDoneAndBlocksFurtherAdvance".
    #[test]
    fn relay_cursors_empty_settled_page_marks_done() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        // Empty page at EOSE: done, and by definition not an advance.
        assert!(!cursors.fold_page(&a, None, Some(800), true, false));
        assert!(cursors.is_done(&a));
        // A done relay stays done; folding another empty page is a no-op.
        assert!(!cursors.fold_page(&a, None, Some(800), true, false));
        assert!(cursors.is_done(&a));
    }

    /// "aPageThatDoesNotStepOlderEndsTheRelayInsteadOfLooping" — the
    /// guard against the pagination fixed point, per relay.
    #[test]
    fn relay_cursors_non_advancing_page_ends_relay() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        // Echo page: floor at/above the reached floor (with the
        // inclusive overlap this is the pure-boundary-duplicate case).
        assert!(!cursors.fold_page(&a, Some(800), Some(800), true, false));
        assert!(!cursors.fold_page(&a, Some(900), Some(800), true, false));
        assert!(cursors.is_done(&a));
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(800));
    }

    /// "relaysAreTrackedIndependently" + "deepestReachedIsNullWhenNoRelays".
    #[test]
    fn relay_cursors_relays_tracked_independently() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        let b = url("wss://b.relay");
        assert!(cursors.fold_page(&a, Some(500), Some(1_000), true, false));
        // B never delivered: deepest is A's floor, B arms at the bound.
        assert_eq!(cursors.deepest_reached(), Some(500));
        assert_eq!(cursors.until_for(&b, Some(1_000)), Some(1_000));
        // B advancing does not disturb A's cursor.
        assert!(cursors.fold_page(&b, Some(300), Some(1_000), true, false));
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(500));
        assert_eq!(cursors.until_for(&b, Some(1_000)), Some(300));
        assert_eq!(cursors.deepest_reached(), Some(300));
    }

    #[test]
    fn relay_cursors_deepest_reached_none_when_nothing_delivered() {
        let cursors = RelayCursorSet::new();
        assert_eq!(cursors.deepest_reached(), None);
    }

    /// Stalled semantics: a page that ends without a clean
    /// EOSE (CLOSE notice, silence, disconnect, failed subscribe) never
    /// moves the cursor and never ends the relay on its own — "kept,
    /// retry" — until three consecutive stalls retire it (strike-out).
    #[test]
    fn relay_cursors_stalled_page_neither_advances_nor_ends() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        // Stalled page that still delivered events: union keeps them,
        // but `reached` must not move (the reached floor moves in
        // onEOSE only) and the relay must stay retryable.
        assert!(!cursors.fold_page(&a, Some(500), Some(800), false, false));
        assert!(!cursors.is_done(&a));
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(800));
        // An entirely silent stalled page likewise ends nothing.
        assert!(!cursors.fold_page(&a, None, Some(800), false, false));
        assert!(!cursors.is_done(&a));
        // The relay resumes normally on its next settled page.
        assert!(cursors.fold_page(&a, Some(500), Some(800), true, false));
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(500));
    }

    /// Relay churn: entries for relays outside the connected snapshot
    /// are pruned; churned-in relays arm at the global bound.
    #[test]
    fn relay_cursors_retain_live_prunes_churned_relays() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        let b = url("wss://b.relay");
        assert!(cursors.fold_page(&a, Some(500), Some(1_000), true, false));
        assert!(cursors.fold_page(&b, Some(600), Some(1_000), true, false));
        cursors.retain_live(std::slice::from_ref(&a));
        // B gone: its floor no longer pins deepest, and it re-arms at
        // the global bound if it churns back in.
        assert_eq!(cursors.deepest_reached(), Some(500));
        assert_eq!(cursors.until_for(&b, Some(700)), Some(700));
    }

    /// Exhaustion needs every live relay answered-empty (or retired by
    /// strike-out); transient stalls keep the window open.
    #[test]
    fn relay_cursors_exhausted_requires_all_live_done() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        let b = url("wss://b.relay");
        let live = vec![a.clone(), b.clone()];
        assert!(!cursors.exhausted(&live));
        // A bottoms out; B still paging.
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        // A's empty page marks it done (and is not an advance).
        assert!(!cursors.fold_page(&a, None, Some(800), true, false));
        assert_eq!(cursors.done_count(&live), 1);
        assert!(!cursors.exhausted(&live));
        // B stalls once (not done, strike 1/3) — still not exhausted.
        assert!(!cursors.fold_page(&b, None, Some(1_000), false, false));
        assert!(!cursors.exhausted(&live));
        // B answers empty at EOSE — now the window is settled.
        assert!(!cursors.fold_page(&b, None, Some(1_000), true, false));
        assert!(cursors.exhausted(&live));
    }

    /// 3c-1 strike-out: three consecutive stalled folds retire the relay
    /// for the session so one dead relay cannot pin `exhausted` false
    /// forever (device evidence: 11 straight `advanced=false, done=7/8`
    /// folds). The pager settles the window once every
    /// relay is "done or stalled".
    #[test]
    fn relay_cursors_stalled_strike_out_retires_relay() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        let b = url("wss://b.relay");
        let live = vec![a.clone(), b.clone()];
        // Both deliver once, then A bottoms out with a clean empty page.
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        assert!(!cursors.fold_page(&a, None, Some(800), true, false));
        // B stalls: strikes 1 and 2 keep it retryable…
        assert!(!cursors.fold_page(&b, None, Some(1_000), false, false));
        assert!(!cursors.fold_page(&b, Some(500), Some(1_000), false, false));
        assert!(!cursors.is_done(&b));
        assert!(!cursors.exhausted(&live));
        // …strike 3 retires it and the window settles as "stopped early".
        assert!(!cursors.fold_page(&b, None, Some(1_000), false, false));
        assert!(cursors.is_done(&b));
        assert!(cursors.exhausted(&live));
        assert_eq!(cursors.done_count(&live), 2);
        // A retired relay is excluded from future plans: folding again
        // (a late EOSE for a page already in flight) stays done.
        assert!(!cursors.fold_page(&b, None, Some(1_000), false, false));
        assert!(cursors.is_done(&b));
    }

    /// Strike-out retirement is not permanent: after the cooldown a
    /// retired relay is re-admitted with its strikes cleared and its
    /// `reached` floor preserved, so it resumes from its own depth.
    /// Genuine EOSE exhaustion never re-arms.
    #[test]
    fn relay_cursors_rearm_retired_after_cooldown() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        let b = url("wss://b.relay");
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        assert!(cursors.fold_page(&b, Some(600), Some(1_000), true, false));
        // Retire A by strike-out (stamps the real wall clock).
        for _ in 0..3 {
            assert!(!cursors.fold_page(&a, None, Some(800), false, false));
        }
        assert!(cursors.is_done(&a));
        let t1 = Timestamp::now().as_secs();
        // B bottoms out genuinely (empty EOSE page): done, not retired.
        assert!(!cursors.fold_page(&b, None, Some(600), true, false));
        assert!(cursors.is_done(&b));
        // Before the cooldown nothing re-arms (retired_at ∈ [t0, t1], so
        // t1 + cooldown - 1 is strictly inside every possible window).
        assert_eq!(
            cursors.rearm_retired(t1 + STALL_RETIRE_COOLDOWN_SECS - 1, STALL_RETIRE_COOLDOWN_SECS),
            0
        );
        assert!(cursors.is_done(&a));
        assert!(cursors.is_done(&b));
        // After the cooldown: A (strike-out) re-arms, B (EOSE) does not.
        assert_eq!(
            cursors.rearm_retired(t1 + STALL_RETIRE_COOLDOWN_SECS, STALL_RETIRE_COOLDOWN_SECS),
            1
        );
        assert!(!cursors.is_done(&a));
        assert!(cursors.is_done(&b));
        // A kept its floor (resumes at 800, not the global bound) and
        // can deliver a deeper page again.
        assert_eq!(cursors.until_for(&a, Some(500)), Some(800));
        assert!(cursors.fold_page(&a, Some(500), Some(800), true, false));
    }

    /// Strike-out counts CONSECUTIVE stalls: any settled page — even an
    /// empty one that marks the relay done anyway, or a delivering page
    /// that resets the counter — breaks the streak.
    #[test]
    fn relay_cursors_settled_page_resets_strike_counter() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        // Two stalls, then a delivering settled page resets the streak.
        assert!(!cursors.fold_page(&a, None, Some(800), false, false));
        assert!(!cursors.fold_page(&a, None, Some(800), false, false));
        assert!(cursors.fold_page(&a, Some(500), Some(800), true, false));
        assert!(!cursors.is_done(&a));
        // Two more stalls are still under the threshold.
        assert!(!cursors.fold_page(&a, None, Some(500), false, false));
        assert!(!cursors.fold_page(&a, None, Some(500), false, false));
        assert!(!cursors.is_done(&a));
        // The relay recovers instead of being retired.
        assert!(cursors.fold_page(&a, Some(300), Some(500), true, false));
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(300));
    }

    #[test]
    fn relay_cursors_exhausted_empty_live_set_is_false() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        // Empty first page settles the relay (done, not advanced).
        assert!(!cursors.fold_page(&a, None, Some(1_000), true, false));
        assert!(cursors.is_done(&a));
        // The caller guards "no connected relays" before consulting
        // exhaustion (vacuous truth would settle a live network blip).
        assert!(!cursors.exhausted(&[]));
    }

    /// R3 review: a COMPLETED handshake that consumed >2/3 of the page
    /// deadline leaves the collect loop an ε-second window — an empty
    /// unsettled page from it is not liveness evidence, so the stall
    /// strike is withheld (neither incremented nor reset) and the relay
    /// cannot strike out from slow handshakes alone.
    #[test]
    fn relay_cursors_slow_handshake_withholds_stall_strike() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        // Seed a floor so the relay is armed.
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        // Any number of slow-handshake stalls never accumulates strikes.
        for _ in 0..10 {
            assert!(!cursors.fold_page(&a, None, Some(800), false, true));
        }
        assert!(!cursors.is_done(&a), "slow handshakes alone never retire");
        // A genuinely stalled page (fast handshake, ε-collect silence)
        // still strikes and retires after STALL_STRIKE_OUT rounds.
        for _ in 0..STALL_STRIKE_OUT {
            assert!(!cursors.fold_page(&a, None, Some(800), false, false));
        }
        assert!(cursors.is_done(&a));
        // Slow-handshake pages do not RESET an existing strike streak
        // either: the streak above must still reach retirement without a
        // reset sneaking in via the withheld path.
    }

    /// The withheld path must not reset a strike streak it interrupted.
    #[test]
    fn relay_cursors_slow_handshake_does_not_reset_strike_streak() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        // One genuine stall, a slow-handshake page in between, then the
        // remaining strikes: if the slow page reset the streak, the relay
        // would not retire here.
        for i in 0..STALL_STRIKE_OUT {
            if i == 1 {
                assert!(!cursors.fold_page(&a, None, Some(800), false, true));
            }
            assert!(!cursors.fold_page(&a, None, Some(800), false, false));
        }
        assert!(cursors.is_done(&a));
    }

    /// Misbehaving relay answering above the asked bound is clamped and
    /// ends the relay rather than climbing the cursor (same rule as
    /// `BackwardPageCursor`).
    #[test]
    fn relay_cursors_clamps_floors_above_request_bound() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        assert!(!cursors.fold_page(&a, Some(950), Some(800), true, false));
        assert!(cursors.is_done(&a));
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(800));
    }

    /// An unbounded first page (no global bound known) uses the floor
    /// verbatim — mirrors `BackwardPageCursor`'s rule.
    #[test]
    fn relay_cursors_unbounded_first_page_uses_floor_verbatim() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert!(cursors.fold_page(&a, Some(123), None, true, false));
        assert_eq!(cursors.until_for(&a, None), Some(123));
    }

    #[test]
    fn relay_cursors_reset_rearms_session() {
        let mut cursors = RelayCursorSet::new();
        let a = url("wss://a.relay");
        assert!(cursors.fold_page(&a, Some(800), Some(1_000), true, false));
        cursors.reset();
        assert!(!cursors.is_done(&a));
        assert_eq!(cursors.deepest_reached(), None);
        // Fresh session arms at the global bound again.
        assert_eq!(cursors.until_for(&a, Some(1_000)), Some(1_000));
    }
}
