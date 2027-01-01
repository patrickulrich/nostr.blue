use crate::feeds::classify::{DynamicFeedRules, FeedRules};
use crate::feeds::definition::{FeedDefinition, FeedSortOrder, HomeContentTypes};
use crate::hooks::UserList;
use dioxus::prelude::*;

/// Session-persisted active Home feed so navigating to a note or profile and
/// pressing Back restores both the selected feed and `HOME_SCROLL_ANCHOR`.
/// Cleared on logout in `stores/account_reset.rs`.
pub static ACTIVE_HOME_FEED: GlobalSignal<FeedType> = Signal::global(|| FeedType::Following);

/// Session-persisted 1-tap Web of Trust filter for open Home feeds (`Global`,
/// `RelayFeed`, `RelaySetFeed`). Cleared on logout in `stores/account_reset.rs`.
pub static HOME_OPEN_FEED_WOT_ONLY: GlobalSignal<bool> = Signal::global(|| false);

/// Reset session-scoped Home feed state on logout / account switch.
pub fn reset_home_feed_session() {
    *ACTIVE_HOME_FEED.write() = FeedType::Following;
    *HOME_OPEN_FEED_WOT_ONLY.write() = false;
}

#[derive(Clone, PartialEq, Debug)]
pub enum FeedType {
    Following,
    FollowingWithReplies,
    Global,
    PeopleList(Box<UserList>),
    RelayFeed {
        url: String,
        name: String,
    },
    RelaySetFeed {
        name: String,
        urls: Vec<String>,
    },
    Custom(Box<FeedDefinition>),
}

impl FeedType {
    pub fn label(&self) -> String {
        use crate::stores::ui::i18n::tr;
        match self {
            FeedType::Following => tr("feed.following"),
            FeedType::FollowingWithReplies => tr("feed.following_replies"),
            FeedType::Global => tr("feed.global"),
            FeedType::PeopleList(list) => list.name.clone(),
            FeedType::RelayFeed { name, .. } => name.clone(),
            FeedType::RelaySetFeed { name, .. } => name.clone(),
            FeedType::Custom(def) => {
                if def.icon.trim().is_empty() {
                    def.name.clone()
                } else {
                    format!("{} {}", def.icon, def.name)
                }
            }
        }
    }

    pub fn is_relay_feed(&self) -> bool {
        matches!(self, FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. })
    }

    pub fn is_custom(&self) -> bool {
        matches!(self, FeedType::Custom(_))
    }

    /// True for open/discovery feeds where cards should surface subtle O(1)
    /// Web-of-Trust micro-cues for authors the viewer doesn't directly follow.
    pub fn is_open_feed(&self) -> bool {
        match self {
            FeedType::Global | FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. } => true,
            FeedType::Custom(def) => def.is_open_broadcast(),
            FeedType::Following | FeedType::FollowingWithReplies | FeedType::PeopleList(_) => false,
        }
    }

    /// True when the header exposes the 1-tap `WoT` filter toggle (Global &
    /// Relay feeds; Custom Feeds manage WoT inside their own `FeedDefinition`).
    pub fn supports_wot_toggle(&self) -> bool {
        matches!(
            self,
            FeedType::Global | FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. }
        )
    }

    pub fn sort_order(&self) -> FeedSortOrder {
        match self {
            FeedType::Custom(def) => def.sort_order,
            _ => FeedSortOrder::Chronological,
        }
    }

    /// True when this feed is DVM-backed and should preserve the DVM's rank
    /// ordering rather than re-sorting chronologically.
    pub fn preserves_dvm_rank(&self) -> bool {
        match self {
            FeedType::Custom(def) => {
                def.has_dvm_source() && def.sort_order != FeedSortOrder::Engagement
            }
            _ => false,
        }
    }

    pub fn relay_urls(&self) -> Vec<String> {
        match self {
            FeedType::RelayFeed { url, .. } => vec![url.clone()],
            FeedType::RelaySetFeed { urls, .. } => urls.clone(),
            FeedType::Custom(def) => def.explicit_relay_urls(),
            _ => Vec::new(),
        }
    }

    /// Classification rules for this feed surface — the single source of
    /// truth shared by initial load, pagination, streaming, and the
    /// real-time callbacks (`feeds::classify`).
    pub fn feed_rules(&self) -> FeedRules {
        match self {
            FeedType::Following => FeedRules::FOLLOWING,
            FeedType::FollowingWithReplies => FeedRules::FOLLOWING_WITH_REPLIES,
            FeedType::Custom(def) => {
                if def.include_replies {
                    FeedRules::FOLLOWING_WITH_REPLIES
                } else {
                    FeedRules::FOLLOWING
                }
            }
            // Broadcast surfaces: kind-1 replies stay (no thread context to
            // drop them from), kind-1111 comments only as topic posts.
            FeedType::Global
            | FeedType::PeopleList(_)
            | FeedType::RelayFeed { .. }
            | FeedType::RelaySetFeed { .. } => FeedRules::BROADCAST,
        }
    }

    /// Dynamic classification rules honoring the open-feed `WoT only` toggle on
    /// Global and Relay feeds.
    pub fn dynamic_rules_with_wot(
        &self,
        home_types: HomeContentTypes,
        open_wot_only: bool,
    ) -> DynamicFeedRules {
        match self {
            FeedType::Custom(def) => DynamicFeedRules::from_definition(def),
            _ => {
                let mut rules = DynamicFeedRules::for_home(self.feed_rules(), home_types);
                if self.supports_wot_toggle() {
                    rules.wot_only = open_wot_only;
                }
                rules
            }
        }
    }

    /// Whether an optimistic newly published post by `viewer_pubkey_hex` should
    /// be prepended immediately into this feed surface.
    pub fn accepts_own_optimistic_post(
        &self,
        event: &nostr::event::Event,
        home_types: HomeContentTypes,
        viewer_pubkey_hex: &str,
    ) -> bool {
        match self {
            FeedType::Following | FeedType::FollowingWithReplies | FeedType::Global => {
                let rules = DynamicFeedRules::for_home(self.feed_rules(), home_types);
                crate::feeds::classify::classify_event_dynamic(event, &rules).is_some()
            }
            FeedType::Custom(def) => {
                crate::feeds::definition::accepts_own_optimistic_post(def, event, viewer_pubkey_hex)
            }
            FeedType::PeopleList(_)
            | FeedType::RelayFeed { .. }
            | FeedType::RelaySetFeed { .. } => false,
        }
    }

    /// Whether cards in this feed should render the compact `"Replying to @name"`
    /// parent context header (true for reply-bearing feeds).
    pub fn shows_reply_context(&self) -> bool {
        match self {
            FeedType::Following => false,
            FeedType::FollowingWithReplies
            | FeedType::Global
            | FeedType::PeopleList(_)
            | FeedType::RelayFeed { .. }
            | FeedType::RelaySetFeed { .. } => true,
            FeedType::Custom(def) => def.shows_reply_context(),
        }
    }
}
