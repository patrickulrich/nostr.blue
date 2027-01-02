use nostrblue_protocol::CompactSortExt;
use crate::hooks::{FeedPage, Paint};
use crate::stores::nostr_client::{self, stream_events_immediate, FollowedAuthors};
use crate::utils::debounced_collector::DebouncedCollector;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp};
use std::cell::RefCell;
use std::collections::HashSet;
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

pub const PAGE_SIZE: usize = 50;
pub const SPARSE_KEEP_MIN: usize = 10;
pub const SPARSE_MAX_ROUNDS: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FeedType {
    Following,
    Global,
}

impl FeedType {
    pub fn label(&self) -> &'static str {
        match self {
            FeedType::Following => "Following",
            FeedType::Global => "Global",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PollTab {
    Open,
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PollFeedParams {
    pub feed_type: FeedType,
    pub tab: PollTab,
}

#[derive(Clone, Copy)]
pub struct PollFeedSide {
    pub followed: Signal<Option<Vec<PublicKey>>>,
}

/// Event kinds listed on the polls feed.
pub fn poll_kinds() -> Vec<Kind> {
    vec![
        Kind::Poll,
        Kind::Custom(crate::utils::nips::zap_poll::KIND_ZAP_POLL),
    ]
}

/// Whether a poll event is currently open at `now_secs`.
///
/// For NIP-88 polls (`Kind::Poll`), reads `"endsAt"` via `utils::event::tag_value`
/// and parses it as `u64`: open when absent, unparseable, or `>= now_secs`.
/// For zap polls (`KIND_ZAP_POLL`), delegates to `ZapPoll::from_event` (open
/// when unparseable).
pub fn is_open(event: &Event, now_secs: u64) -> bool {
    if event.kind == Kind::Custom(crate::utils::nips::zap_poll::KIND_ZAP_POLL) {
        return crate::utils::nips::zap_poll::ZapPoll::from_event(event)
            .is_none_or(|poll| poll.is_open(now_secs));
    }
    match crate::utils::event::tag_value(event, "endsAt").and_then(|v| v.parse::<u64>().ok()) {
        Some(ends_at) => ends_at >= now_secs,
        None => true,
    }
}

/// Whether `event` belongs on `tab` at `now_secs`.
pub fn keep(event: &Event, tab: PollTab, now_secs: u64) -> bool {
    match tab {
        PollTab::Open => is_open(event, now_secs),
        PollTab::Closed => !is_open(event, now_secs),
    }
}

/// Deduplication identity for polls in `use_paginated_feed`.
pub fn feed_key(event: &Event) -> EventId {
    event.id
}

pub(crate) enum FollowingPrecheck {
    NotAuthenticated,
    Empty(FeedPage<Event>),
    Authors(Vec<PublicKey>),
}

pub(crate) fn following_page_precheck(followed: FollowedAuthors) -> FollowingPrecheck {
    match followed {
        FollowedAuthors::Unauthenticated => FollowingPrecheck::NotAuthenticated,
        FollowedAuthors::Empty => {
            FollowingPrecheck::Empty(FeedPage::ending_at(Vec::new(), |_| 0, Some(false)))
        }
        FollowedAuthors::Ready(authors) => FollowingPrecheck::Authors(authors),
    }
}

pub(crate) fn raw_page_cursor(raw: &[Event]) -> Option<u64> {
    raw.iter().map(|e| e.created_at.as_secs()).min()
}

struct RawPage {
    events: Vec<Event>,
    full: bool,
}

async fn fill_sparse_page<Fut>(
    first: RawPage,
    keep_min: usize,
    max_rounds: usize,
    keep: impl Fn(&Event) -> bool,
    mut on_batch: impl FnMut(Vec<Event>),
    mut fetch_raw: impl FnMut(Option<u64>) -> Fut,
) -> Result<FeedPage<Event>, String>
where
    Fut: Future<Output = Result<RawPage, String>>,
{
    let mut seen: HashSet<EventId> = HashSet::new();
    let mut kept: Vec<Event> = Vec::new();
    for event in &first.events {
        if keep(event) && seen.insert(event.id) {
            kept.push(event.clone());
        }
    }

    let mut raw_seen: HashSet<EventId> = first.events.iter().map(|e| e.id).collect();
    let mut oldest_cursor = raw_page_cursor(&first.events);
    let mut last_raw_full = first.full;
    let mut rounds = 1usize;

    while kept.len() < keep_min && last_raw_full && rounds < max_rounds {
        let Some(cursor) = oldest_cursor else {
            break;
        };
        if cursor == 0 {
            last_raw_full = false;
            break;
        }
        rounds += 1;
        match fetch_raw(Some(cursor)).await {
            Ok(raw) => {
                let mut new_raw = 0usize;
                for event in &raw.events {
                    if raw_seen.insert(event.id) {
                        new_raw += 1;
                    }
                }
                if let Some(c) = raw_page_cursor(&raw.events) {
                    oldest_cursor = Some(cursor.min(c));
                }
                last_raw_full = raw.full && !raw.events.is_empty() && new_raw > 0;
                let mut round_kept = Vec::new();
                for event in raw.events {
                    if keep(&event) && seen.insert(event.id) {
                        round_kept.push(event);
                    }
                }
                if !round_kept.is_empty() {
                    kept.extend(round_kept.iter().cloned());
                    on_batch(round_kept);
                }
            }
            Err(e) => {
                if !kept.is_empty() {
                    kept.sort_compact_by_key(|ev| std::cmp::Reverse(ev.created_at));
                    return Ok(FeedPage::ending_at(kept, |ev| ev.created_at.as_secs(), Some(true))
                        .with_next(oldest_cursor));
                }
                return Err(e);
            }
        }
    }

    kept.sort_compact_by_key(|ev| std::cmp::Reverse(ev.created_at));
    Ok(
        FeedPage::ending_at(kept, |ev| ev.created_at.as_secs(), Some(last_raw_full))
            .with_next(oldest_cursor),
    )
}

async fn load_following_polls(
    authors: Vec<PublicKey>,
    until: Option<u64>,
) -> Result<RawPage, String> {
    if authors.is_empty() {
        return Ok(RawPage {
            events: Vec::new(),
            full: false,
        });
    }
    let mut filter = Filter::new()
        .kinds(poll_kinds())
        .authors(authors)
        .limit(PAGE_SIZE);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts.saturating_sub(1)));
    }
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch polls: {}", e))?;
    let mut event_vec: Vec<Event> = events.into_iter().collect();
    let full = event_vec.len() >= PAGE_SIZE;
    event_vec.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(RawPage {
        events: event_vec,
        full,
    })
}

async fn load_global_polls(until: Option<u64>) -> Result<RawPage, String> {
    let mut filter = Filter::new().kinds(poll_kinds()).limit(PAGE_SIZE);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts.saturating_sub(1)));
    }
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch polls: {}", e))?;
    let mut event_vec: Vec<Event> = events.into_iter().collect();
    let full = event_vec.len() >= PAGE_SIZE;
    event_vec.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(RawPage {
        events: event_vec,
        full,
    })
}

async fn fetch_raw_page(
    authors: Option<Vec<PublicKey>>,
    until: Option<u64>,
) -> Result<RawPage, String> {
    match authors {
        Some(authors) => load_following_polls(authors, until).await,
        None => load_global_polls(until).await,
    }
}

/// Fetch one page of the polls feed (first page streams immediately; later
/// pages use inclusive `until` with sparse-page walking for the Open/Closed
/// filter).
pub async fn page(
    params: PollFeedParams,
    until: Option<u64>,
    paint: Paint<Event>,
    mut side: PollFeedSide,
) -> Result<FeedPage<Event>, String> {
    let now_secs = crate::platform::timestamp::now_secs();
    let authors = match params.feed_type {
        FeedType::Following => {
            let followed = nostr_client::fetch_followed_pubkeys().await?;
            match following_page_precheck(followed) {
                FollowingPrecheck::NotAuthenticated => {
                    paint.if_current(|| side.followed.set(None));
                    return Err(
                        "Not authenticated. Please sign in to view your following feed."
                            .to_string(),
                    );
                }
                FollowingPrecheck::Empty(empty_page) => {
                    paint.if_current(|| side.followed.set(Some(Vec::new())));
                    return Ok(empty_page);
                }
                FollowingPrecheck::Authors(authors) => Some(authors),
            }
        }
        FeedType::Global => None,
    };

    let authors_for_side = authors.clone();
    let result = if until.is_none() {
        let mut filter = Filter::new().kinds(poll_kinds()).limit(PAGE_SIZE);
        if let Some(ref authors) = authors {
            filter = filter.authors(authors.clone());
        }
        let mut raw_seen: HashSet<EventId> = HashSet::new();
        let mut raw_events: Vec<Event> = Vec::new();
        let accumulated: Rc<RefCell<Vec<Event>>> = Rc::new(RefCell::new(Vec::new()));
        let collector = DebouncedCollector::<Event>::new(50);

        let count = stream_events_immediate(filter, Duration::from_secs(10), |event| {
            if raw_seen.insert(event.id) {
                raw_events.push(event.clone());
                if keep(&event, params.tab, now_secs) {
                    let acc = accumulated.clone();
                    let paint_cb = paint.clone();
                    collector.extend([event], move |batch| {
                        let mut list = acc.borrow_mut();
                        list.extend(batch);
                        list.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
                        paint_cb.call(list.clone());
                    });
                }
            }
        })
        .await
        .map_err(|e| format!("Failed to fetch polls: {}", e))?;

        let tail = collector.drain();
        if !tail.is_empty() {
            let mut list = accumulated.borrow_mut();
            list.extend(tail);
            list.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            paint.call(list.clone());
        }

        let first = RawPage {
            events: raw_events,
            full: count >= PAGE_SIZE,
        };
        let acc_for_sparse = accumulated.clone();
        let paint_for_sparse = paint.clone();
        fill_sparse_page(
            first,
            SPARSE_KEEP_MIN,
            SPARSE_MAX_ROUNDS,
            |e| keep(e, params.tab, now_secs),
            move |round_kept| {
                let mut list = acc_for_sparse.borrow_mut();
                list.extend(round_kept);
                list.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
                paint_for_sparse.call(list.clone());
            },
            move |next_until| fetch_raw_page(authors.clone(), next_until),
        )
        .await
    } else {
        let first = fetch_raw_page(authors.clone(), until).await?;
        let paint_for_sparse = paint.clone();
        fill_sparse_page(
            first,
            SPARSE_KEEP_MIN,
            SPARSE_MAX_ROUNDS,
            |e| keep(e, params.tab, now_secs),
            move |round_kept| {
                paint_for_sparse.call(round_kept);
            },
            move |next_until| fetch_raw_page(authors.clone(), next_until),
        )
        .await
    };
    if result.is_ok()
        && let Some(authors) = authors_for_side {
            paint.if_current(|| side.followed.set(Some(authors)));
        }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys, Tag};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn make_poll(keys: &Keys, content: &str, created_at: u64, ends_at: Option<&str>) -> Event {
        let mut builder = EventBuilder::new(Kind::Poll, content)
            .custom_created_at(Timestamp::from(created_at));
        if let Some(ts) = ends_at {
            builder = builder.tag(Tag::custom("endsAt", [ts]));
        }
        builder.finalize(keys).unwrap()
    }

    /// P1: `is_open` handles future, past, equal, missing, and non-numeric `endsAt`.
    #[test]
    fn p1_is_open_boundary_cases() {
        let keys = Keys::generate();
        let now = 1_700_000_000u64;
        assert!(is_open(&make_poll(&keys, "future", 10, Some("1700000001")), now));
        assert!(!is_open(&make_poll(&keys, "past", 10, Some("1699999999")), now));
        assert!(is_open(&make_poll(&keys, "equal", 10, Some("1700000000")), now));
        assert!(is_open(&make_poll(&keys, "missing", 10, None), now));
        assert!(is_open(&make_poll(&keys, "bad", 10, Some("not-a-number")), now));
    }

    /// P2: `keep` routes open polls to `Open` and closed polls to `Closed`.
    #[test]
    fn p2_keep_matches_open_and_closed_tabs() {
        let keys = Keys::generate();
        let now = 1_700_000_000u64;
        let open = make_poll(&keys, "open", 10, Some("1700000500"));
        let closed = make_poll(&keys, "closed", 10, Some("1699999500"));

        assert!(keep(&open, PollTab::Open, now));
        assert!(!keep(&open, PollTab::Closed, now));
        assert!(!keep(&closed, PollTab::Open, now));
        assert!(keep(&closed, PollTab::Closed, now));
    }

    /// P3: `poll_kinds()` returns `[Kind::Poll, Kind::Custom(KIND_ZAP_POLL)]` and `feed_key` returns `event.id`.
    #[test]
    fn p3_poll_kinds_and_feed_key() {
        let keys = Keys::generate();
        let poll = make_poll(&keys, "q", 10, None);
        assert_eq!(
            poll_kinds(),
            vec![
                Kind::Poll,
                Kind::Custom(crate::utils::nips::zap_poll::KIND_ZAP_POLL),
            ]
        );
        assert_eq!(feed_key(&poll), poll.id);
    }

    /// P4: `fill_sparse_page` walks follow-up rounds, stops on short page / max
    /// rounds / `keep_min`, deduplicates newest-first, and returns partial page on
    /// round-2 error after kept items.
    #[tokio::test]
    async fn p4_fill_sparse_page_cases() {
        let keys = Keys::generate();
        let now = 1_000u64;

        // 1. Full raw page keeping 0 requests next round; short round 2 ends feed.
        let r1 = RawPage {
            events: vec![make_poll(&keys, "open-1", 500, Some("2000"))],
            full: true,
        };
        let closed_2 = make_poll(&keys, "closed-2", 400, Some("100"));
        let calls = Arc::new(AtomicUsize::new(0));
        let batches = Rc::new(RefCell::new(Vec::<usize>::new()));
        let batches_ref = batches.clone();
        let c = calls.clone();
        let closed_2_clone = closed_2.clone();
        let page = fill_sparse_page(
            r1,
            SPARSE_KEEP_MIN,
            SPARSE_MAX_ROUNDS,
            |e| keep(e, PollTab::Closed, now),
            move |b| batches_ref.borrow_mut().push(b.len()),
            move |_cursor| {
                let c = c.clone();
                let ev = closed_2_clone.clone();
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(RawPage {
                        events: vec![ev],
                        full: false,
                    })
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(*batches.borrow(), vec![1]);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, closed_2.id);
        assert_eq!(page.more, Some(false));
        assert_eq!(page.next, Some(400));

        // 2. Three full rounds keeping 0 stop after 3 rounds with items=[] and more=Some(true).
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let k2 = keys.clone();
        let page = fill_sparse_page(
            RawPage {
                events: vec![make_poll(&keys, "o1", 900, Some("2000"))],
                full: true,
            },
            SPARSE_KEEP_MIN,
            SPARSE_MAX_ROUNDS,
            |e| keep(e, PollTab::Closed, now),
            |_| {},
            move |cursor| {
                let c = c.clone();
                let k2 = k2.clone();
                async move {
                    let n = c.fetch_add(1, Ordering::SeqCst);
                    let ts = cursor.unwrap() - 100 - n as u64;
                    Ok(RawPage {
                        events: vec![make_poll(&k2, &format!("o-next-{n}"), ts, Some("2000"))],
                        full: true,
                    })
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(page.items.is_empty());
        assert_eq!(page.more, Some(true));
        assert!(page.next.is_some());

        // 3. Page keeping >= 10 makes 0 follow-up fetches and returns newest-first.
        let ten: Vec<Event> = (0..10u64)
            .map(|i| make_poll(&keys, &format!("c-{i}"), 100 + i, Some("50")))
            .collect();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let page = fill_sparse_page(
            RawPage {
                events: ten,
                full: true,
            },
            SPARSE_KEEP_MIN,
            SPARSE_MAX_ROUNDS,
            |e| keep(e, PollTab::Closed, now),
            |_| {},
            move |_| {
                let c = c.clone();
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(RawPage {
                        events: Vec::new(),
                        full: false,
                    })
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(page.items.len(), 10);
        assert_eq!(page.items[0].created_at.as_secs(), 109);
        assert_eq!(page.items[9].created_at.as_secs(), 100);

        // 4. Round-2 Err after kept items returns partial page with last good raw cursor.
        let kept_r1 = make_poll(&keys, "kept-r1", 500, Some("100"));
        let page = fill_sparse_page(
            RawPage {
                events: vec![kept_r1.clone()],
                full: true,
            },
            SPARSE_KEEP_MIN,
            SPARSE_MAX_ROUNDS,
            |e| keep(e, PollTab::Closed, now),
            |_| {},
            |_| async { Err("relay down".to_string()) },
        )
        .await
        .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, kept_r1.id);
        assert_eq!(page.next, Some(500));
        assert_eq!(page.more, Some(true));
    }

    /// P5: `following_page_precheck` maps all three `FollowedAuthors` states.
    #[test]
    fn p5_following_page_precheck_cases() {
        assert!(matches!(
            following_page_precheck(FollowedAuthors::Unauthenticated),
            FollowingPrecheck::NotAuthenticated
        ));
        match following_page_precheck(FollowedAuthors::Empty) {
            FollowingPrecheck::Empty(page) => {
                assert!(page.items.is_empty());
                assert_eq!(page.more, Some(false));
            }
            _ => panic!("expected Empty"),
        }
        let pk = Keys::generate().public_key();
        match following_page_precheck(FollowedAuthors::Ready(vec![pk])) {
            FollowingPrecheck::Authors(authors) => assert_eq!(authors, vec![pk]),
            _ => panic!("expected Authors"),
        }
    }

    /// P6: `raw_page_cursor` returns minimum `created_at` or `None` on empty slice.
    #[test]
    fn p6_raw_page_cursor_cases() {
        let keys = Keys::generate();
        let events = vec![
            make_poll(&keys, "a", 300, None),
            make_poll(&keys, "b", 100, None),
            make_poll(&keys, "c", 200, None),
        ];
        assert_eq!(raw_page_cursor(&events), Some(100));
        assert_eq!(raw_page_cursor(&[]), None);
    }

    /// P7: Two kept events sharing the oldest `created_at` at a page boundary
    /// are each returned once across inclusive-`until` rounds.
    #[tokio::test]
    async fn p7_boundary_same_second_events_deduplicated_across_rounds() {
        let keys = Keys::generate();
        let now = 1_000u64;
        let boundary_a = make_poll(&keys, "boundary-a", 500, Some("100"));
        let boundary_b = make_poll(&keys, "boundary-b", 500, Some("100"));
        let older = make_poll(&keys, "older", 400, Some("100"));

        let r1 = RawPage {
            events: vec![boundary_a.clone(), boundary_b.clone()],
            full: true,
        };
        let r2_events = vec![boundary_a.clone(), boundary_b.clone(), older.clone()];
        let page = fill_sparse_page(
            r1,
            SPARSE_KEEP_MIN,
            SPARSE_MAX_ROUNDS,
            |e| keep(e, PollTab::Closed, now),
            |_| {},
            move |_| {
                let evs = r2_events.clone();
                async move {
                    Ok(RawPage {
                        events: evs,
                        full: false,
                    })
                }
            },
        )
        .await
        .unwrap();
        let ids: Vec<EventId> = page.items.iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&boundary_a.id));
        assert!(ids.contains(&boundary_b.id));
        assert!(ids.contains(&older.id));
    }
}
