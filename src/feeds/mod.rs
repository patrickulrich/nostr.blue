//! Feed subsystem: canonical feed item types, classification, ordering,
//! bounded list management, and repost hydration.
#![allow(dead_code)]

pub mod classify;
pub mod list;
pub mod ordering;
pub mod repost_hydration;
pub mod types;

#[allow(unused_imports)]
pub use classify::{classify_event, classify_events, FeedRules, RepliesMode};
#[allow(unused_imports)]
pub use list::{FeedList, DEFAULT_FEED_CAP};
#[allow(unused_imports)]
pub use ordering::{cmp_feed_items, sort_feed_items};
#[allow(unused_imports)]
pub use types::{FeedItem, InteractionSummary, ReactionInfo, RepostInfo, ZapInfo};
