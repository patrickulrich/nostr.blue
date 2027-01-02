//! Feed item types: the canonical `FeedItem` enum with composite interaction
//! collapsing, plus interaction-info structs.
//!
//! ## Design
//!
//! `FeedItem` is the single source of truth for "one row in a feed". It has
//! three variants:
//!
//! - `OriginalPost(Event)` — a plain kind-1 text note (or kind-1111 topic post)
//! - `Repost { original, reposted_by, repost_timestamp }` — a kind-6/16 repost;
//!   displays the original note with a "reposted by X" header
//! - `Composite { underlying, reposts, reactions, zaps, latest_interaction }` —
//!   a collapsed interaction cluster: the underlying note PLUS embedded
//!   reactions/zaps/reposts collected for it. Keyed by the underlying note's
//!   id so N reposts of one note show as one row.
//!
//! The `Composite` variant enables rendering a note with its interaction
//! counts pre-computed, bypassing the separate live-count subscription pass.
//! `NoteCard::precomputed_counts` already supports this — `interaction_summary()`
//! produces the values it expects.
//!
//! ## Backward compatibility
//!
//! `utils::repost::FeedItem` re-exports this type, so existing imports
//! (`use crate::utils::repost::FeedItem`) continue to work. The utility
//! functions (`process_events_to_feed_items`, etc.) in `utils/repost.rs`
//! construct only `OriginalPost` and `Repost`; `Composite` is built by the
//! feed orchestration layer when merging interaction events.

use nostrblue_protocol::CompactSortExt;
use nostr_sdk::prelude::{Event, PublicKey, Timestamp};
use std::sync::Arc;
#[cfg(test)]
use nostr::event::FinalizeEvent;

// ─── Interaction info structs ───────────────────────────────────────────────

/// Information about a single repost (kind 6/16) of an underlying note.
#[derive(Clone, Debug)]
pub struct RepostInfo {
    /// Public key of the user who reposted.
    pub by: PublicKey,
    /// When the repost was created.
    pub at: Timestamp,
}

// ─── FeedItem enum ───────────────────────────────────────────────────────────

/// Represents one row in a feed. The canonical feed item type.
///
/// See the module docs for the three-variant design rationale.
#[derive(Clone, Debug)]
pub enum FeedItem {
    /// A regular post from the feed (kind 1 text note or kind 1111 topic post).
    /// Wrapped in `Arc` so cloning feed lists/items is O(1).
    OriginalPost(Arc<Event>),
    /// A repost (kind 6 or 16) with the original event and repost metadata.
    Repost {
        /// The original event that was reposted.
        original: Arc<Event>,
        /// Public key of the user who reposted it.
        reposted_by: PublicKey,
        /// Timestamp when the repost was made.
        repost_timestamp: Timestamp,
    },
    /// A collapsed repost cluster: the underlying note plus deduplicated reposters.
    Composite {
        /// The underlying note being reposted.
        underlying: Arc<Event>,
        /// Reposts of this note (dedup by reposter pubkey).
        reposts: Vec<RepostInfo>,
        /// The most recent repost timestamp; drives sort ordering.
        latest_interaction: Timestamp,
    },
}

impl FeedItem {
    /// Construct an [`FeedItem::OriginalPost`] from an owned `Event` or `Arc<Event>`.
    pub fn original(event: impl Into<Arc<Event>>) -> Self {
        Self::OriginalPost(event.into())
    }

    /// Construct a [`FeedItem::Repost`] from an owned `Event` or `Arc<Event>`.
    pub fn repost(
        original: impl Into<Arc<Event>>,
        reposted_by: PublicKey,
        repost_timestamp: Timestamp,
    ) -> Self {
        Self::Repost {
            original: original.into(),
            reposted_by,
            repost_timestamp,
        }
    }

    /// Get the underlying/visible event (the note that should be rendered).
    pub fn event(&self) -> &Event {
        match self {
            FeedItem::OriginalPost(event) => event.as_ref(),
            FeedItem::Repost { original, .. } => original.as_ref(),
            FeedItem::Composite { underlying, .. } => underlying.as_ref(),
        }
    }

    /// O(1) `Arc` handle to the underlying/visible event (zero `Event` clone).
    pub fn event_arc(&self) -> Arc<Event> {
        match self {
            FeedItem::OriginalPost(event) => Arc::clone(event),
            FeedItem::Repost { original, .. } => Arc::clone(original),
            FeedItem::Composite { underlying, .. } => Arc::clone(underlying),
        }
    }

    /// Get the timestamp to use for feed sorting.
    ///
    /// - `OriginalPost`: the event's `created_at`.
    /// - `Repost`: the repost time (not the original's `created_at`) — matches
    ///   NIP-18 semantics.
    /// - `Composite`: `latest_interaction` (the most recent reaction/zap/repost).
    pub fn sort_timestamp(&self) -> Timestamp {
        match self {
            FeedItem::OriginalPost(event) => event.created_at,
            FeedItem::Repost {
                repost_timestamp, ..
            } => *repost_timestamp,
            FeedItem::Composite {
                latest_interaction, ..
            } => *latest_interaction,
        }
    }

    /// Get repost metadata if this is a repost.
    ///
    /// For `Composite`, returns the first reposter (if any) for rendering
    /// compatibility with `NoteCard`'s `repost_info` prop.
    pub fn repost_info(&self) -> Option<(PublicKey, Timestamp)> {
        match self {
            FeedItem::OriginalPost(_) => None,
            FeedItem::Repost {
                reposted_by,
                repost_timestamp,
                ..
            } => Some((*reposted_by, *repost_timestamp)),
            FeedItem::Composite { reposts, .. } => {
                reposts.first().map(|r| (r.by, r.at))
            }
        }
    }

    /// Number of additional reposters beyond the primary reposter shown in
    /// `repost_info()` (0 for `OriginalPost`/`Repost`, `reposts.len() - 1` for
    /// `Composite`).
    pub fn repost_others_count(&self) -> usize {
        match self {
            FeedItem::Composite { reposts, .. } => reposts.len().saturating_sub(1),
            _ => 0,
        }
    }

    /// Merge another repost of the same underlying event into `self`, upgrading
    /// a `Repost` to a `Composite` cluster so multiple reposts of one note
    /// render as a single card (`"Alice & N others reposted"`).
    ///
    /// Returns `true` if a new distinct reposter was added.
    pub fn merge_repost(&mut self, reposted_by: PublicKey, repost_timestamp: Timestamp) -> bool {
        match self {
            FeedItem::OriginalPost(_) => false,
            FeedItem::Repost {
                original,
                reposted_by: existing_by,
                repost_timestamp: existing_at,
            } => {
                if *existing_by == reposted_by {
                    if repost_timestamp > *existing_at {
                        *existing_at = repost_timestamp;
                    }
                    return false;
                }
                let mut reposts = vec![
                    RepostInfo {
                        by: *existing_by,
                        at: *existing_at,
                    },
                    RepostInfo {
                        by: reposted_by,
                        at: repost_timestamp,
                    },
                ];
                reposts.sort_compact_by_key(|r| std::cmp::Reverse(r.at));
                let latest = reposts[0].at;
                let underlying = original.clone();
                *self = FeedItem::Composite {
                    underlying,
                    reposts,
                    latest_interaction: latest,
                };
                true
            }
            FeedItem::Composite {
                reposts,
                latest_interaction,
                ..
            } => {
                if reposts.iter().any(|r| r.by == reposted_by) {
                    return false;
                }
                reposts.push(RepostInfo {
                    by: reposted_by,
                    at: repost_timestamp,
                });
                reposts.sort_compact_by_key(|r| std::cmp::Reverse(r.at));
                if repost_timestamp > *latest_interaction {
                    *latest_interaction = repost_timestamp;
                }
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr_sdk::prelude::{EventBuilder, Keys, Kind};

    fn make_text_note(content: &str) -> Event {
        let keys = Keys::generate();
        EventBuilder::new(Kind::TextNote, content)
            .finalize(&keys)
            .unwrap()
    }

    fn pk() -> PublicKey {
        Keys::generate().public_key()
    }

    #[test]
    fn original_post_accessors() {
        let event = make_text_note("hello");
        let item = FeedItem::original(event.clone());
        assert_eq!(item.event().id, event.id);
        assert_eq!(item.sort_timestamp(), event.created_at);
        assert!(item.repost_info().is_none());
    }

    #[test]
    fn repost_accessors() {
        let original = make_text_note("original");
        let reposter = pk();
        let ts = Timestamp::from(999);
        let item = FeedItem::repost(original.clone(), reposter, ts);
        assert_eq!(item.event().id, original.id);
        assert_eq!(item.sort_timestamp(), ts);
        let (by, at) = item.repost_info().unwrap();
        assert_eq!(by, reposter);
        assert_eq!(at, ts);
    }

    #[test]
    fn composite_sort_timestamp_uses_latest_interaction() {
        let event = make_text_note("underlying");
        let t2 = Timestamp::from(300);
        let item = FeedItem::Composite {
            underlying: Arc::new(event),
            reposts: vec![],
            latest_interaction: t2,
        };
        assert_eq!(item.sort_timestamp(), t2);
    }

    #[test]
    fn composite_repost_info_returns_first_reposter() {
        let event = make_text_note("underlying");
        let r1_by = pk();
        let r1_at = Timestamp::from(100);
        let item = FeedItem::Composite {
            underlying: Arc::new(event),
            reposts: vec![RepostInfo {
                by: r1_by,
                at: r1_at,
            }],
            latest_interaction: r1_at,
        };
        let (by, at) = item.repost_info().unwrap();
        assert_eq!(by, r1_by);
        assert_eq!(at, r1_at);
    }
}
