use super::feed_epoch::{
    deepest_cursor, effective_cache_top, merge_and_cap, merge_and_cap_with, should_merge_paint,
    waits_for_signer,
};
use super::types::FeedType;
use super::wake_policy::{
    poll_drift_indicates_freeze, should_wake_reload, wake_min_interval, WAKE_FEED_STALE_SECS,
    WAKE_FREEZE_MIN_ELAPSED_MS, WAKE_MIN_INTERVAL_SECS, WAKE_POLL_INTERVAL_MS,
};
use crate::utils::FeedItem;
use nostr::event::{EventBuilder, FinalizeEvent};
use nostr_sdk::prelude::{Keys, Kind, Timestamp};

/// Normal visible-tab ticks (~30s) and hidden-tab throttle skew
/// (~60-90s for a 30s sleep) must never fire a freeze wake — only a
/// genuinely suspended tab exceeds the threshold.
#[test]
fn poll_drift_ignores_normal_ticks_and_hidden_throttle() {
    assert!(!poll_drift_indicates_freeze(WAKE_POLL_INTERVAL_MS as u64));
    assert!(!poll_drift_indicates_freeze(60_000));
    assert!(!poll_drift_indicates_freeze(90_000));
    assert!(!poll_drift_indicates_freeze(150_000));
}

/// A sleep that took ≥ WAKE_FREEZE_MIN_ELAPSED_MS of wall clock is
/// proof the tab was frozen (JS timers do not fire while suspended).
#[test]
fn poll_drift_wakes_on_frozen_tab() {
    assert!(poll_drift_indicates_freeze(WAKE_FREEZE_MIN_ELAPSED_MS));
    assert!(poll_drift_indicates_freeze(WAKE_FREEZE_MIN_ELAPSED_MS + 1));
    assert!(poll_drift_indicates_freeze(20 * 60_000));
}

#[test]
fn wake_reload_skips_hidden_document() {
    assert!(!should_wake_reload(
        true,
        Some(WAKE_FEED_STALE_SECS * 10),
        10_000,
        0,
        WAKE_MIN_INTERVAL_SECS
    ));
}

#[test]
fn wake_reload_skips_fresh_or_missing_feed() {
    assert!(!should_wake_reload(
        false,
        Some(0),
        10_000,
        0,
        WAKE_MIN_INTERVAL_SECS
    ));
    assert!(!should_wake_reload(
        false,
        Some(WAKE_FEED_STALE_SECS - 1),
        10_000,
        0,
        WAKE_MIN_INTERVAL_SECS
    ));
    assert!(!should_wake_reload(
        false,
        None,
        10_000,
        0,
        WAKE_MIN_INTERVAL_SECS
    ));
}

#[test]
fn wake_reload_rate_limits_rapid_returns() {
    let now = 10_000;
    let first = should_wake_reload(false, Some(600), now, 0, WAKE_MIN_INTERVAL_SECS);
    assert!(first, "stale feed + never woken must epoch");
    let second = should_wake_reload(
        false,
        Some(600),
        now + (WAKE_MIN_INTERVAL_SECS - 1),
        now,
        WAKE_MIN_INTERVAL_SECS,
    );
    assert!(
        !second,
        "second wake inside the grace window must be ignored"
    );
}

#[test]
fn wake_reload_accepts_stale_feed_after_grace_window() {
    let now = 10_000;
    assert!(should_wake_reload(
        false,
        Some(600),
        now,
        0,
        WAKE_MIN_INTERVAL_SECS
    ));
    assert!(should_wake_reload(
        false,
        Some(600),
        now + WAKE_MIN_INTERVAL_SECS,
        now,
        WAKE_MIN_INTERVAL_SECS
    ));
}

#[test]
fn wake_min_interval_escalates_on_unproductive_streaks() {
    assert_eq!(wake_min_interval(0), WAKE_MIN_INTERVAL_SECS);
    assert_eq!(wake_min_interval(1), WAKE_MIN_INTERVAL_SECS);
    assert_eq!(wake_min_interval(2), 5 * 60);
    assert_eq!(wake_min_interval(3), 5 * 60);
    assert_eq!(wake_min_interval(4), 15 * 60);
    assert_eq!(wake_min_interval(400), 15 * 60);
}

#[test]
fn wake_reload_honors_backoff_interval() {
    let now = 10_000;
    let interval = wake_min_interval(2);
    assert!(interval > WAKE_MIN_INTERVAL_SECS);
    assert!(!should_wake_reload(
        false,
        Some(600),
        now + WAKE_MIN_INTERVAL_SECS,
        now,
        interval
    ));
    assert!(should_wake_reload(
        false,
        Some(600),
        now + interval,
        now,
        interval
    ));
}

fn post_at(secs: u64, content: &str) -> FeedItem {
    let keys = Keys::generate();
    let event = EventBuilder::new(Kind::TextNote, content)
        .custom_created_at(Timestamp::from(secs))
        .finalize(&keys)
        .expect("signed test note");
    FeedItem::original(event)
}

#[test]
fn effective_cache_top_lifts_to_rendered_top() {
    assert_eq!(effective_cache_top(Some(100), Some(200)), Some(200));
    assert_eq!(effective_cache_top(Some(300), Some(200)), Some(300));
    assert_eq!(effective_cache_top(Some(100), None), Some(100));
    assert_eq!(effective_cache_top(None, Some(200)), Some(200));
    assert_eq!(effective_cache_top(None, None), None);
}

#[test]
fn merge_paint_requires_same_feed_account_and_data() {
    assert!(should_merge_paint(false, false, true));
    assert!(!should_merge_paint(true, false, true), "feed switch replaces");
    assert!(
        !should_merge_paint(false, true, true),
        "account switch replaces"
    );
    assert!(!should_merge_paint(false, false, false), "nothing rendered");
}

#[test]
fn deepest_cursor_never_rewinds() {
    let rendered = vec![post_at(5000, "a"), post_at(4900, "b")];
    assert_eq!(deepest_cursor(None, &rendered), Some(4899));
    assert_eq!(deepest_cursor(Some(4000), &rendered), Some(4000));
    assert_eq!(deepest_cursor(Some(6000), &rendered), Some(4899));
    assert_eq!(deepest_cursor(Some(7), &[]), Some(7));
    assert_eq!(deepest_cursor(None, &[]), None);
}

#[test]
fn only_author_scoped_feeds_wait_for_the_signer() {
    assert!(waits_for_signer(&FeedType::Following));
    assert!(waits_for_signer(&FeedType::FollowingWithReplies));
    assert!(!waits_for_signer(&FeedType::Global));
    assert!(!waits_for_signer(&FeedType::RelayFeed {
        url: "wss://r.example".to_string(),
        name: "r".to_string(),
    }));
}

#[test]
fn merge_and_cap_keeps_accepted_items() {
    let rendered = vec![post_at(300, "accepted"), post_at(100, "rendered old")];
    let cached = vec![post_at(200, "cached only"), post_at(50, "cached deep")];
    let ts: Vec<u64> = merge_and_cap(cached, rendered)
        .iter()
        .map(|i| i.sort_timestamp().as_secs())
        .collect();
    assert_eq!(ts, vec![300, 200, 100, 50]);
}

#[test]
fn merge_and_cap_dedups_by_visible_id() {
    let shared = post_at(200, "same note");
    let merged = merge_and_cap_with(
        vec![shared.clone()],
        vec![shared, post_at(100, "other")],
        10,
    );
    assert_eq!(merged.len(), 2);
}

#[test]
fn merge_and_cap_drops_oldest_tail_beyond_cap() {
    let cached = vec![post_at(30, "c3"), post_at(20, "c2"), post_at(10, "c1")];
    let rendered = vec![post_at(40, "accepted"), post_at(5, "oldest")];
    let ts: Vec<u64> = merge_and_cap_with(cached, rendered, 4)
        .iter()
        .map(|i| i.sort_timestamp().as_secs())
        .collect();
    assert_eq!(ts, vec![40, 30, 20, 10]);
}

#[test]
fn open_feed_and_wot_toggle_classification() {
    use crate::feeds::definition::{FeedDefinition, FeedSource};

    assert!(!FeedType::Following.is_open_feed());
    assert!(!FeedType::Following.supports_wot_toggle());
    assert!(!FeedType::FollowingWithReplies.is_open_feed());
    assert!(FeedType::Global.is_open_feed());
    assert!(FeedType::Global.supports_wot_toggle());

    let relay_feed = FeedType::RelayFeed {
        url: "wss://relay.example".to_string(),
        name: "relay.example".to_string(),
    };
    assert!(relay_feed.is_open_feed());
    assert!(relay_feed.supports_wot_toggle());

    let relay_set = FeedType::RelaySetFeed {
        name: "My Relays".to_string(),
        urls: vec!["wss://r1.example".to_string()],
    };
    assert!(relay_set.is_open_feed());
    assert!(relay_set.supports_wot_toggle());

    let custom_global = FeedDefinition {
        id: "g".to_string(),
        name: "Global-ish".to_string(),
        sources: vec![FeedSource::Global],
        wot_only: false,
        ..FeedDefinition::default()
    };
    assert!(FeedType::Custom(Box::new(custom_global.clone())).is_open_feed());
    assert!(!FeedType::Custom(Box::new(custom_global)).supports_wot_toggle());

    let custom_following = FeedDefinition {
        id: "f".to_string(),
        name: "Follows".to_string(),
        sources: vec![FeedSource::Following],
        ..FeedDefinition::default()
    };
    assert!(!FeedType::Custom(Box::new(custom_following)).is_open_feed());
}

#[test]
fn accepts_own_optimistic_post_respects_feed_type_and_replies() {
    use crate::feeds::definition::{FeedDefinition, FeedSource, HomeContentTypes};
    use nostr::event::Tag;

    let keys = Keys::generate();
    let me_hex = keys.public_key().to_hex();
    let home_types = HomeContentTypes::default();
    let root_note = EventBuilder::new(Kind::TextNote, "hello world")
        .finalize(&keys)
        .expect("root note");
    let reply_target = EventBuilder::new(Kind::TextNote, "parent")
        .finalize(&keys)
        .expect("parent note");
    let reply_note = EventBuilder::new(Kind::TextNote, "reply text")
        .tag(Tag::event(reply_target.id))
        .finalize(&keys)
        .expect("reply note");

    assert!(FeedType::Following.accepts_own_optimistic_post(&root_note, home_types, &me_hex));
    assert!(!FeedType::Following.accepts_own_optimistic_post(&reply_note, home_types, &me_hex));
    assert!(
        FeedType::FollowingWithReplies.accepts_own_optimistic_post(&root_note, home_types, &me_hex)
    );
    assert!(FeedType::FollowingWithReplies.accepts_own_optimistic_post(
        &reply_note,
        home_types,
        &me_hex
    ));
    assert!(FeedType::Global.accepts_own_optimistic_post(&root_note, home_types, &me_hex));

    let relay_feed = FeedType::RelayFeed {
        url: "wss://relay.example".to_string(),
        name: "relay.example".to_string(),
    };
    assert!(!relay_feed.accepts_own_optimistic_post(&root_note, home_types, &me_hex));

    let custom_hashtag = FeedDefinition {
        id: "h".to_string(),
        name: "Bitcoin".to_string(),
        sources: vec![FeedSource::Hashtags {
            tags: vec!["bitcoin".to_string()],
        }],
        ..FeedDefinition::default()
    };
    assert!(
        !FeedType::Custom(Box::new(custom_hashtag))
            .accepts_own_optimistic_post(&root_note, home_types, &me_hex)
    );
}

#[test]
fn cache_key_versions_by_wot_and_custom_definition() {
    use super::feed_epoch::cache_key_for_feed;
    use crate::feeds::definition::{FeedDefinition, FeedSource, HomeContentTypes};

    let ht = HomeContentTypes::default();
    let global_off = cache_key_for_feed(&FeedType::Global, "pk1", ht, false);
    let global_on = cache_key_for_feed(&FeedType::Global, "pk1", ht, true);
    assert_ne!(
        global_off, global_on,
        "WoT toggle must partition Global cache key"
    );

    let mut def1 = FeedDefinition {
        id: "same-id".to_string(),
        name: "News".to_string(),
        sources: vec![FeedSource::Global],
        ..FeedDefinition::default()
    };
    let mut def2 = def1.clone();
    def1.wot_only = false;
    def2.wot_only = true;
    let k1 = cache_key_for_feed(&FeedType::Custom(Box::new(def1)), "pk1", ht, false);
    let k2 = cache_key_for_feed(&FeedType::Custom(Box::new(def2)), "pk1", ht, false);
    assert_ne!(k1, k2, "editing custom feed rules must bust cached page");
}

#[test]
fn split_initial_visible_and_buffer_caps_only_near_top() {
    use super::feed_epoch::{split_initial_visible_and_buffer, INITIAL_FEED_TARGET};

    let items: Vec<FeedItem> = (0..60)
        .rev()
        .map(|i| post_at(10_000 + i * 10, &format!("n{i}")))
        .collect();

    let (visible, overflow) =
        split_initial_visible_and_buffer(items.clone(), INITIAL_FEED_TARGET, false);
    assert_eq!(visible.len(), INITIAL_FEED_TARGET);
    assert_eq!(overflow.len(), 60 - INITIAL_FEED_TARGET);
    assert!(
        visible.last().unwrap().sort_timestamp() > overflow.first().unwrap().sort_timestamp(),
        "visible head must remain strictly newer than buffered overflow"
    );

    // When the user has already scrolled down, never shrink visible items.
    let (all_visible, empty_overflow) =
        split_initial_visible_and_buffer(items, INITIAL_FEED_TARGET, true);
    assert_eq!(all_visible.len(), 60);
    assert!(empty_overflow.is_empty());
}

#[test]
fn split_reveal_batch_drains_buffer_without_loss_or_duplicates() {
    use super::pagination::{compute_has_more, split_reveal_batch, PAGE_REVEAL_SIZE};
    use crate::feeds::definition::FeedSortOrder;
    use std::collections::HashSet;

    let rendered = [post_at(5000, "rendered-1"), post_at(4990, "rendered-2")];
    let existing_ids: HashSet<_> = rendered.iter().map(|i| i.event().id).collect();

    let mut buffered: Vec<FeedItem> = (0..45)
        .rev()
        .map(|i| post_at(4000 + i * 10, &format!("buf-{i}")))
        .collect();
    // Inject a duplicate of an already-rendered item to verify dedup.
    buffered.push(rendered[0].clone());

    let (page1, rem1) = split_reveal_batch(
        buffered,
        Vec::new(),
        &existing_ids,
        PAGE_REVEAL_SIZE,
        FeedSortOrder::Chronological,
    );
    assert_eq!(page1.len(), PAGE_REVEAL_SIZE);
    assert_eq!(rem1.len(), 25);
    assert!(compute_has_more(true, rem1.len()), "has_more must stay true while buffered_older is non-empty");

    let mut seen = existing_ids;
    seen.extend(page1.iter().map(|i| i.event().id));

    let (page2, rem2) = split_reveal_batch(
        rem1,
        Vec::new(),
        &seen,
        PAGE_REVEAL_SIZE,
        FeedSortOrder::Chronological,
    );
    assert_eq!(page2.len(), PAGE_REVEAL_SIZE);
    assert_eq!(rem2.len(), 5);
    seen.extend(page2.iter().map(|i| i.event().id));

    let (page3, rem3) = split_reveal_batch(
        rem2,
        Vec::new(),
        &seen,
        PAGE_REVEAL_SIZE,
        FeedSortOrder::Chronological,
    );
    assert_eq!(page3.len(), 5);
    assert!(rem3.is_empty());
    assert!(!compute_has_more(true, rem3.len()), "has_more becomes false only when relays exhausted AND buffer drained");
    assert!(compute_has_more(false, 0), "has_more stays true while relays are not exhausted");
}

#[test]
fn home_feed_row_and_note_card_props_use_o1_event_id_and_rc_ptr_eq() {
    use super::feed_list::HomeFeedRowProps;
    use crate::components::note_card::NoteCardProps;
    use std::collections::HashSet;
    use std::rc::Rc;
    use std::sync::Arc;

    let item = post_at(9000, "hello memo");
    let ev1 = item.event_arc();
    // Separate Arc holding a cloned identical Event (like non-Home routes pass).
    let ev2 = Arc::new((*ev1).clone());
    assert!(!Arc::ptr_eq(&ev1, &ev2));

    let muted_a = Some(Rc::new(HashSet::from(["a".to_string()])));
    let muted_a_clone = muted_a.clone();
    let muted_b = Some(Rc::new(HashSet::from(["a".to_string()])));

    let row1 = HomeFeedRowProps {
        idx: 3,
        event: Arc::clone(&ev1),
        repost_info: None,
        repost_others_count: 0,
        cached_muted_posts: muted_a.clone(),
        cached_blocked_users: None,
        cached_muted_words: None,
        show_reply_context: false,
        show_wot_cue: false,
    };
    let row2 = HomeFeedRowProps {
        event: Arc::clone(&ev2),
        cached_muted_posts: muted_a_clone.clone(),
        ..row1.clone()
    };
    assert!(
        row1 == row2,
        "equal EventId + same Rc mute cache must compare equal"
    );

    let row_swapped_rc = HomeFeedRowProps {
        cached_muted_posts: muted_b.clone(),
        ..row1.clone()
    };
    assert!(
        row1 != row_swapped_rc,
        "new Rc allocation from use_mute_block_cache must invalidate memoization in O(1)"
    );

    let card1 = NoteCardProps {
        event: Arc::clone(&ev1),
        repost_info: None,
        repost_others_count: 0,
        precomputed_counts: None,
        managed_counts: true,
        collapsible: true,
        show_reply_context: false,
        show_wot_cue: false,
        cached_muted_posts: muted_a,
        cached_blocked_users: None,
        cached_muted_words: None,
        on_reply: None,
        root_event: None,
    };
    let card2 = NoteCardProps {
        event: ev2,
        cached_muted_posts: muted_a_clone,
        ..card1.clone()
    };
    assert!(card1 == card2);
    let card_swapped = NoteCardProps {
        cached_muted_posts: muted_b,
        ..card1
    };
    assert!(card2 != card_swapped);
}
