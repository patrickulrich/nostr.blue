//! Feed subsystem: canonical feed item types, classification, ordering,
//! bounded list management, and repost hydration.
#![allow(dead_code)]

pub mod cache;
pub mod classify;
pub mod definition;
pub mod list;
pub mod ordering;
pub mod planner;
pub mod repost_hydration;
pub mod types;

#[allow(unused_imports)]
pub use cache::{
    clear_optimistic_feed_items, drain_optimistic_feed_items_matching, get_cached_item_count,
    load_cached_feed, load_feed_cursor, merge_feed_items, purge_author_optimistic,
    purge_deleted_optimistic, push_optimistic_feed_item, store_feed_items, FeedCacheKey,
    OPTIMISTIC_FEED_INSERTS,
};

#[allow(unused_imports)]
pub use classify::{
    classify_event, classify_event_dynamic, classify_events, classify_events_dynamic,
    DynamicFeedRules, FeedRules, RepliesMode,
};
#[allow(unused_imports)]
pub use definition::{
    FeedDefinition, FeedSortOrder, FeedSource, HomeContentTypes, HomeFeedSettings,
};
#[allow(unused_imports)]
pub use list::{FeedList, DEFAULT_FEED_CAP};
#[allow(unused_imports)]
pub use ordering::{cmp_feed_items, sort_feed_items};
#[allow(unused_imports)]
pub use types::{FeedItem, InteractionSummary, ReactionInfo, RepostInfo, ZapInfo};
