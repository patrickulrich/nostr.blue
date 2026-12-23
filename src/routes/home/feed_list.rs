//! Isolated feed-list renderer for the home route (plan wave B2 + R3a).
//!
//! Why a child component: dioxus reactivity is per-scope — a signal read
//! anywhere in a component subscribes the *whole* component. Extracting
//! [`FeedListBody`], isolating [`WindowSpacer`] leaves, and wrapping each card
//! in a memoized [`HomeFeedRow`] with O(1) pointer equality means:
//! - Spacer height adjustments after image/media loads re-render only the tiny
//!   spacer `<div>`, never `FeedListBody` or any mounted card.
//! - Window range shifts skip `CardErrorBoundary`, `ErrorBoundary`,
//!   `NonNoteFeedCardWrapper`, and `NoteCard` completely in O(1) for every
//!   surviving card in the overlapping window slice.

use crate::components::{
    ArticleCard, CardErrorBoundary, HighlightCard, NoteCard, NoteFollowReportBanner, PhotoCard,
    PollCard, RepostAttributionRow, VideoCard, VoiceMessageCard, ZapPollCard,
};
use crate::hooks::use_content_filter::use_content_filter_with_reposter;
use crate::hooks::{use_windowed_list_split, WindowConfig, WindowSlice};
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr::event::Kind;
use nostr_sdk::prelude::{PublicKey, Timestamp};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Props, Clone)]
pub struct FeedListBodyProps {
    /// The whole feed, newest first, shared with the signal's `Rc` (a
    /// parent render clones a refcount, not the events).
    pub items: Rc<Vec<FeedItem>>,
    pub cached_muted_posts: Option<Rc<HashSet<String>>>,
    pub cached_blocked_users: Option<Rc<HashSet<String>>>,
    pub cached_muted_words: Option<Rc<HashSet<String>>>,
    #[props(default = false)]
    pub show_reply_context: bool,
    #[props(default = false)]
    pub show_wot_cue: bool,
}

fn opt_rc_ptr_eq<T>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    }
}

// Hand-written instead of derived: all four `Rc` props are immutable snapshots
// only reallocated when their contents change, so O(1) `Rc::ptr_eq` avoids
// deep `HashSet` and `Vec<FeedItem>` comparisons on every parent render.
impl PartialEq for FeedListBodyProps {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.items, &other.items)
            && self.show_reply_context == other.show_reply_context
            && self.show_wot_cue == other.show_wot_cue
            && opt_rc_ptr_eq(&self.cached_muted_posts, &other.cached_muted_posts)
            && opt_rc_ptr_eq(&self.cached_blocked_users, &other.cached_blocked_users)
            && opt_rc_ptr_eq(&self.cached_muted_words, &other.cached_muted_words)
    }
}

/// Isolated spacer leaf so `top_spacer_px` / `bottom_spacer_px` updates after
/// ResizeObserver height batches never re-render `FeedListBody` or any card.
#[component]
fn WindowSpacer(slice: Memo<WindowSlice>, is_top: bool) -> Element {
    let s = *slice.read();
    let h = if is_top {
        s.top_spacer_px
    } else {
        s.bottom_spacer_px
    };
    if h <= 0.0 {
        return rsx! {};
    }
    rsx! {
        div {
            aria_hidden: "true",
            style: "height: {h:.0}px; overflow-anchor: none;",
        }
    }
}

/// Uniform wrapper for non-`NoteCard` kinds (articles, photos, videos, polls,
/// voice messages, highlights) so every Home card gets consistent mute/block
/// filtering (including blocked reposters), NIP-18 `RepostAttributionRow`
/// (with multi-reposter bundling), follow-authored NIP-56 report banners, and
/// viewport-engagement `data-event-id` anchoring.
#[component]
fn NonNoteFeedCardWrapper(
    event: Arc<nostr::event::Event>,
    repost_info: Option<(PublicKey, Timestamp)>,
    repost_others_count: usize,
    cached_muted_posts: Option<Rc<HashSet<String>>>,
    cached_blocked_users: Option<Rc<HashSet<String>>>,
    cached_muted_words: Option<Rc<HashSet<String>>>,
    #[props(default = "border-b border-border".to_string())] wrapper_class: String,
    children: Element,
) -> Element {
    let event_id_hex = event.id.to_hex();
    let author_hex = event.pubkey.to_hex();
    let reposter_hex = repost_info.map(|(pk, _)| pk.to_hex());
    let hashtags: Vec<String> = event
        .tags
        .iter()
        .filter_map(|t| {
            let s = t.as_slice();
            if s.first().map(String::as_str) == Some("t") {
                s.get(1).cloned()
            } else {
                None
            }
        })
        .collect();
    let filter = use_content_filter_with_reposter(
        event_id_hex.clone(),
        author_hex,
        reposter_hex,
        event.content.clone(),
        hashtags,
        cached_muted_posts,
        cached_blocked_users,
        cached_muted_words,
    );
    if filter.hidden() {
        let Some(reason) = filter.hidden_reason() else {
            return rsx! {};
        };
        return rsx! {
            div {
                class: "px-4 py-3 border-b border-border bg-muted/30 flex items-center justify-between gap-2 text-xs text-muted-foreground",
                span { "{reason.label()}" }
                if reason.allow_reveal() {
                    button {
                        r#type: "button",
                        class: "text-primary hover:underline font-medium cursor-pointer",
                        onclick: move |_| filter.show_anyway(),
                        "Show anyway"
                    }
                }
            }
        };
    }
    rsx! {
        div {
            class: "{wrapper_class}",
            "data-event-id": "{event_id_hex}",
            if let Some((reposter_pubkey, repost_ts)) = repost_info {
                RepostAttributionRow {
                    reposter_pubkey,
                    repost_timestamp: repost_ts,
                    repost_others_count,
                }
            }
            div { class: "px-3 pt-2 empty:hidden",
                NoteFollowReportBanner { event_id: event_id_hex.clone() }
            }
            {children}
        }
    }
}

#[derive(Props, Clone)]
pub(super) struct HomeFeedRowProps {
    pub(super) idx: usize,
    pub(super) event: Arc<nostr::event::Event>,
    pub(super) repost_info: Option<(PublicKey, Timestamp)>,
    pub(super) repost_others_count: usize,
    pub(super) cached_muted_posts: Option<Rc<HashSet<String>>>,
    pub(super) cached_blocked_users: Option<Rc<HashSet<String>>>,
    pub(super) cached_muted_words: Option<Rc<HashSet<String>>>,
    pub(super) show_reply_context: bool,
    pub(super) show_wot_cue: bool,
}

impl PartialEq for HomeFeedRowProps {
    fn eq(&self, other: &Self) -> bool {
        self.idx == other.idx
            && (Arc::ptr_eq(&self.event, &other.event) || self.event.id == other.event.id)
            && self.repost_info == other.repost_info
            && self.repost_others_count == other.repost_others_count
            && self.show_reply_context == other.show_reply_context
            && self.show_wot_cue == other.show_wot_cue
            && opt_rc_ptr_eq(&self.cached_muted_posts, &other.cached_muted_posts)
            && opt_rc_ptr_eq(&self.cached_blocked_users, &other.cached_blocked_users)
            && opt_rc_ptr_eq(&self.cached_muted_words, &other.cached_muted_words)
    }
}

/// Memoized Home feed row sitting OUTSIDE `CardErrorBoundary` so Dioxus's LIS
/// keyed differ skips `CardErrorBoundary`, `ErrorBoundary`,
/// `NonNoteFeedCardWrapper`, and `NoteCard` in O(1) for every surviving card
/// when the sliding DOM window shifts.
#[component]
fn HomeFeedRow(props: HomeFeedRowProps) -> Element {
    let event = props.event;
    let idx = props.idx;
    let repost_info = props.repost_info;
    let repost_others_count = props.repost_others_count;
    match event.kind {
        Kind::LongFormTextNote => rsx! {
            div {
                class: "nb-virtual-item",
                "data-virtual-index": "{idx}",
                CardErrorBoundary {
                    NonNoteFeedCardWrapper {
                        event: Arc::clone(&event),
                        repost_info,
                        repost_others_count,
                        cached_muted_posts: props.cached_muted_posts.clone(),
                        cached_blocked_users: props.cached_blocked_users.clone(),
                        cached_muted_words: props.cached_muted_words.clone(),
                        wrapper_class: "border-b border-border".to_string(),
                        div { class: "p-3",
                            ArticleCard {
                                event: (*event).clone(),
                                show_wot_cue: props.show_wot_cue,
                                show_report_banner: false,
                            }
                        }
                    }
                }
            }
        },
        Kind::Custom(20) => rsx! {
            div {
                class: "nb-virtual-item",
                "data-virtual-index": "{idx}",
                CardErrorBoundary {
                    NonNoteFeedCardWrapper {
                        event: Arc::clone(&event),
                        repost_info,
                        repost_others_count,
                        cached_muted_posts: props.cached_muted_posts.clone(),
                        cached_blocked_users: props.cached_blocked_users.clone(),
                        cached_muted_words: props.cached_muted_words.clone(),
                        wrapper_class: "border-b border-border".to_string(),
                        PhotoCard {
                            event: (*event).clone(),
                            show_wot_cue: props.show_wot_cue,
                            show_report_banner: false,
                        }
                    }
                }
            }
        },
        Kind::Custom(21)
        | Kind::Custom(22)
        | Kind::Custom(34235)
        | Kind::Custom(34236) => rsx! {
            div {
                class: "nb-virtual-item",
                "data-virtual-index": "{idx}",
                CardErrorBoundary {
                    NonNoteFeedCardWrapper {
                        event: Arc::clone(&event),
                        repost_info,
                        repost_others_count,
                        cached_muted_posts: props.cached_muted_posts.clone(),
                        cached_blocked_users: props.cached_blocked_users.clone(),
                        cached_muted_words: props.cached_muted_words.clone(),
                        wrapper_class: "border-b border-border".to_string(),
                        VideoCard { event: (*event).clone() }
                    }
                }
            }
        },
        Kind::Poll => rsx! {
            div {
                class: "nb-virtual-item",
                "data-virtual-index": "{idx}",
                CardErrorBoundary {
                    NonNoteFeedCardWrapper {
                        event: Arc::clone(&event),
                        repost_info,
                        repost_others_count,
                        cached_muted_posts: props.cached_muted_posts.clone(),
                        cached_blocked_users: props.cached_blocked_users.clone(),
                        cached_muted_words: props.cached_muted_words.clone(),
                        wrapper_class: "border-b border-border".to_string(),
                        PollCard { event: (*event).clone() }
                    }
                }
            }
        },
        Kind::Custom(k) if k == crate::utils::nips::zap_poll::KIND_ZAP_POLL => rsx! {
            div {
                class: "nb-virtual-item",
                "data-virtual-index": "{idx}",
                CardErrorBoundary {
                    NonNoteFeedCardWrapper {
                        event: Arc::clone(&event),
                        repost_info,
                        repost_others_count,
                        cached_muted_posts: props.cached_muted_posts.clone(),
                        cached_blocked_users: props.cached_blocked_users.clone(),
                        cached_muted_words: props.cached_muted_words.clone(),
                        wrapper_class: "border-b border-border".to_string(),
                        ZapPollCard { event: (*event).clone() }
                    }
                }
            }
        },
        Kind::VoiceMessage | Kind::VoiceMessageReply => rsx! {
            div {
                class: "nb-virtual-item",
                "data-virtual-index": "{idx}",
                CardErrorBoundary {
                    NonNoteFeedCardWrapper {
                        event: Arc::clone(&event),
                        repost_info,
                        repost_others_count,
                        cached_muted_posts: props.cached_muted_posts.clone(),
                        cached_blocked_users: props.cached_blocked_users.clone(),
                        cached_muted_words: props.cached_muted_words.clone(),
                        wrapper_class: "border-b border-border".to_string(),
                        VoiceMessageCard { event: (*event).clone() }
                    }
                }
            }
        },
        Kind::Custom(9802) => rsx! {
            div {
                class: "nb-virtual-item",
                "data-virtual-index": "{idx}",
                CardErrorBoundary {
                    NonNoteFeedCardWrapper {
                        event: Arc::clone(&event),
                        repost_info,
                        repost_others_count,
                        cached_muted_posts: props.cached_muted_posts.clone(),
                        cached_blocked_users: props.cached_blocked_users.clone(),
                        cached_muted_words: props.cached_muted_words.clone(),
                        wrapper_class: "border-b border-border".to_string(),
                        div { class: "p-3",
                            HighlightCard {
                                event: (*event).clone(),
                                show_report_banner: false,
                                show_wot_cue: props.show_wot_cue,
                            }
                        }
                    }
                }
            }
        },
        _ => rsx! {
            div {
                class: "nb-virtual-item",
                "data-virtual-index": "{idx}",
                CardErrorBoundary {
                    NoteCard {
                        event,
                        repost_info,
                        repost_others_count,
                        managed_counts: true,
                        collapsible: true,
                        show_reply_context: props.show_reply_context,
                        show_wot_cue: props.show_wot_cue,
                        cached_muted_posts: props.cached_muted_posts.clone(),
                        cached_blocked_users: props.cached_blocked_users.clone(),
                        cached_muted_words: props.cached_muted_words.clone(),
                    }
                }
            }
        },
    }
}

/// Render the feed list. Each card keeps its stable `key` so Dioxus's keyed
/// reconciliation reuses component state across list mutations, is isolated by
/// [`CardErrorBoundary`] inside [`HomeFeedRow`], and uses tight sliding DOM
/// windowing ([`WindowConfig::HOME_FEED`]) with isolated spacer leaves and
/// `overflow-anchor: none` so live DOM node count stays bounded (`<= 34`).
#[component]
pub fn FeedListBody(props: FeedListBodyProps) -> Element {
    let list_id = use_hook(|| format!("nb-feed-list-{}", uuid::Uuid::new_v4()));
    let head_key = props.items.first().map(|item| item.event().id.to_hex());
    let window = use_windowed_list_split(
        props.items.len(),
        head_key,
        Some(list_id.clone()),
        WindowConfig::HOME_FEED,
    );
    let range = window.clamped_range(props.items.len());
    let start = range.start;
    let visible = &props.items[range];
    rsx! {
        div {
            id: "{list_id}",
            style: "overflow-anchor: none;",
            WindowSpacer { slice: window.slice, is_top: true }
            for (offset, feed_item) in visible.iter().enumerate() {
                HomeFeedRow {
                    key: "{feed_item.event().id}",
                    idx: start + offset,
                    event: feed_item.event_arc(),
                    repost_info: feed_item.repost_info(),
                    repost_others_count: feed_item.repost_others_count(),
                    cached_muted_posts: props.cached_muted_posts.clone(),
                    cached_blocked_users: props.cached_blocked_users.clone(),
                    cached_muted_words: props.cached_muted_words.clone(),
                    show_reply_context: props.show_reply_context,
                    show_wot_cue: props.show_wot_cue,
                }
            }
            WindowSpacer { slice: window.slice, is_top: false }
        }
    }
}
