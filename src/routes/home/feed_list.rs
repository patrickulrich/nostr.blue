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

use crate::components::{ArticleCard, CardErrorBoundary, NoteCard};
use crate::hooks::{use_windowed_list_scoped, WindowConfig};
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr::event::Kind;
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
            && opt_rc_ptr_eq(&self.cached_muted_posts, &other.cached_muted_posts)
            && opt_rc_ptr_eq(&self.cached_blocked_users, &other.cached_blocked_users)
            && opt_rc_ptr_eq(&self.cached_muted_words, &other.cached_muted_words)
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
                    if event.kind == Kind::LongFormTextNote {
                        rsx! {
                            div {
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{idx}",
                                CardErrorBoundary {
                                    ArticleCard { event: event.clone() }
                                }
                            }
                        }
                    } else {
                        rsx! {
                            div {
                                key: "{event.id}",
                                class: "nb-virtual-item",
                                "data-virtual-index": "{idx}",
                                CardErrorBoundary {
                                    NoteCard {
                                        event: event.clone(),
                                        repost_info,
                                        repost_others_count,
                                        managed_counts: true,
                                        collapsible: true,
                                        cached_muted_posts: props.cached_muted_posts.clone(),
                                        cached_blocked_users: props.cached_blocked_users.clone(),
                                        cached_muted_words: props.cached_muted_words.clone(),
                                    }
                                }
                            }
                        }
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
