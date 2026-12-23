//! Isolated feed-list renderer for the home route (plan wave B2 + R3a).
//!
//! Why a child component: dioxus reactivity is per-scope — a signal read
//! anywhere in a component subscribes the *whole* component. With the list
//! inline in `Home` (a 2,400-line component), reading `interaction_counts`
//! in the render loop made every live-count / backfill write re-run Home's
//! entire scope. Extracting the list isolated Home; R3a goes further — the
//! counts signal is now *passed through unread* (handle-identity compare,
//! so this component still re-renders only when the items list changes)
//! and each NoteCard subscribes its own tiny counts-sync leaf to it. A
//! count write therefore re-renders only N tiny leaves, never this body,
//! Home, or any card body.
//!
//! Props are memoized with an `Rc::ptr_eq` fast path on the items list:
//! the feed state signal holds `Rc<Vec<FeedItem>>` and a new `Rc` is only
//! allocated when the list contents actually changed (wave B1's
//! write-skipping), so pointer equality is exact — an O(1) compare instead
//! of a deep compare of every event.

use crate::components::{
    ArticleCard, CardErrorBoundary, HighlightCard, NoteCard, NoteFollowReportBanner, PhotoCard,
    PollCard, RepostAttributionRow, VideoCard, VoiceMessageCard, ZapPollCard,
};
use crate::hooks::use_content_filter::use_content_filter_with_reposter;
use crate::hooks::{use_windowed_list_scoped, WindowConfig};
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr::event::Kind;
use nostr_sdk::prelude::{PublicKey, Timestamp};
use std::collections::HashSet;
use std::rc::Rc;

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

/// Uniform wrapper for non-`NoteCard` kinds (articles, photos, videos, polls,
/// voice messages, highlights) so every Home card gets consistent mute/block
/// filtering (including blocked reposters), NIP-18 `RepostAttributionRow`
/// (with multi-reposter bundling), follow-authored NIP-56 report banners, and
/// viewport-engagement `data-event-id` anchoring.
#[component]
fn NonNoteFeedCardWrapper(
    event: nostr::event::Event,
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

/// Render the feed list. Each card keeps its stable `key` so dioxus'
/// keyed reconciliation reuses component state across list mutations, is
/// isolated by [`CardErrorBoundary`], and uses sliding DOM windowing once the
/// list grows past 120 items so live DOM node count stays bounded.
#[component]
pub fn FeedListBody(props: FeedListBodyProps) -> Element {
    let list_id = use_hook(|| format!("nb-feed-list-{}", uuid::Uuid::new_v4()));
    let head_key = props.items.first().map(|item| item.event().id.to_hex());
    let window = use_windowed_list_scoped(
        props.items.len(),
        head_key,
        Some(list_id.clone()),
        WindowConfig::FEED,
    );
    let visible = &props.items[window.range()];
    rsx! {
        div { id: "{list_id}",
            if window.top_spacer_px > 0.0 {
                div {
                    aria_hidden: "true",
                    style: "height: {window.top_spacer_px:.0}px;",
                }
            }
            for (offset, feed_item) in visible.iter().enumerate() {
                {
                    let idx = window.start + offset;
                    let event = feed_item.event();
                    let repost_info = feed_item.repost_info();
                    let repost_others_count = feed_item.repost_others_count();
                    match event.kind {
                        Kind::LongFormTextNote => rsx! {
                            div {
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{idx}",
                                CardErrorBoundary {
                                    NonNoteFeedCardWrapper {
                                        event: event.clone(),
                                        repost_info,
                                        repost_others_count,
                                        cached_muted_posts: props.cached_muted_posts.clone(),
                                        cached_blocked_users: props.cached_blocked_users.clone(),
                                        cached_muted_words: props.cached_muted_words.clone(),
                                        wrapper_class: "border-b border-border".to_string(),
                                        div { class: "p-3",
                                            ArticleCard {
                                                event: event.clone(),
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
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{idx}",
                                CardErrorBoundary {
                                    NonNoteFeedCardWrapper {
                                        event: event.clone(),
                                        repost_info,
                                        repost_others_count,
                                        cached_muted_posts: props.cached_muted_posts.clone(),
                                        cached_blocked_users: props.cached_blocked_users.clone(),
                                        cached_muted_words: props.cached_muted_words.clone(),
                                        wrapper_class: "border-b border-border".to_string(),
                                        PhotoCard {
                                            event: event.clone(),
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
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{idx}",
                                CardErrorBoundary {
                                    NonNoteFeedCardWrapper {
                                        event: event.clone(),
                                        repost_info,
                                        repost_others_count,
                                        cached_muted_posts: props.cached_muted_posts.clone(),
                                        cached_blocked_users: props.cached_blocked_users.clone(),
                                        cached_muted_words: props.cached_muted_words.clone(),
                                        wrapper_class: "border-b border-border".to_string(),
                                        VideoCard { event: event.clone() }
                                    }
                                }
                            }
                        },
                        Kind::Poll => rsx! {
                            div {
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{idx}",
                                CardErrorBoundary {
                                    NonNoteFeedCardWrapper {
                                        event: event.clone(),
                                        repost_info,
                                        repost_others_count,
                                        cached_muted_posts: props.cached_muted_posts.clone(),
                                        cached_blocked_users: props.cached_blocked_users.clone(),
                                        cached_muted_words: props.cached_muted_words.clone(),
                                        wrapper_class: "border-b border-border".to_string(),
                                        PollCard { event: event.clone() }
                                    }
                                }
                            }
                        },
                        Kind::Custom(k)
                            if k == crate::utils::nips::zap_poll::KIND_ZAP_POLL =>
                        {
                            rsx! {
                                div {
                                    key: "{event.id}",
                                    class: "nb-virtual-item",
                                    "data-virtual-index": "{idx}",
                                    CardErrorBoundary {
                                        NonNoteFeedCardWrapper {
                                            event: event.clone(),
                                            repost_info,
                                            repost_others_count,
                                            cached_muted_posts: props.cached_muted_posts.clone(),
                                            cached_blocked_users: props.cached_blocked_users.clone(),
                                            cached_muted_words: props.cached_muted_words.clone(),
                                            wrapper_class: "border-b border-border".to_string(),
                                            ZapPollCard { event: event.clone() }
                                        }
                                    }
                                }
                            }
                        }
                        Kind::VoiceMessage | Kind::VoiceMessageReply => rsx! {
                            div {
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{idx}",
                                CardErrorBoundary {
                                    NonNoteFeedCardWrapper {
                                        event: event.clone(),
                                        repost_info,
                                        repost_others_count,
                                        cached_muted_posts: props.cached_muted_posts.clone(),
                                        cached_blocked_users: props.cached_blocked_users.clone(),
                                        cached_muted_words: props.cached_muted_words.clone(),
                                        wrapper_class: "border-b border-border".to_string(),
                                        VoiceMessageCard { event: event.clone() }
                                    }
                                }
                            }
                        },
                        Kind::Custom(9802) => rsx! {
                            div {
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{idx}",
                                CardErrorBoundary {
                                    NonNoteFeedCardWrapper {
                                        event: event.clone(),
                                        repost_info,
                                        repost_others_count,
                                        cached_muted_posts: props.cached_muted_posts.clone(),
                                        cached_blocked_users: props.cached_blocked_users.clone(),
                                        cached_muted_words: props.cached_muted_words.clone(),
                                        wrapper_class: "border-b border-border".to_string(),
                                        div { class: "p-3",
                                            HighlightCard {
                                                event: event.clone(),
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
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{idx}",
                                CardErrorBoundary {
                                    NoteCard {
                                        event: feed_item.event_arc(),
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
            }
            if window.bottom_spacer_px > 0.0 {
                div {
                    aria_hidden: "true",
                    style: "height: {window.bottom_spacer_px:.0}px;",
                }
            }
        }
    }
}
