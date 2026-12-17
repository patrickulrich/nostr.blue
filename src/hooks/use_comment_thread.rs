//! The comments on an event, as a viewer shows them: fetched once the
//! event is known, joined live by the ones that arrive, and counted.

use crate::hooks::{use_pinned_since, use_relay_subscription, use_stale_guard};
use crate::services::aggregation::get_counts_with_count_fallback;
use crate::stores::nostr_client;
use crate::utils::thread_tree::invalidate_thread_tree_cache;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, EventId, Filter, Kind};
use std::collections::HashMap;
use std::time::Duration;

/// The comments on an event, as a viewer shows them.
#[derive(Clone, Copy, PartialEq)]
pub struct CommentThread {
    /// The comments loaded so far, oldest first.
    pub comments: ReadSignal<Vec<NostrEvent>>,
    /// Why they could not be loaded, when none could.
    pub error: ReadSignal<Option<String>>,
    pub loading: ReadSignal<bool>,
    /// The replies the relays count for the event.
    pub total: ReadSignal<usize>,
    /// Load them again.
    pub refresh: Callback<()>,
    /// A comment made from this page, shown before the relays echo it.
    pub add: Callback<NostrEvent>,
}

impl CommentThread {
    /// How many comments are on the page.
    pub fn loaded(&self) -> usize {
        self.comments.read().len()
    }

    /// How many replies the event has: what the relays count, or what is
    /// on the page when that is more.
    pub fn known_total(&self) -> usize {
        (*self.total.read()).max(self.loaded())
    }

    /// Replies are counted, but none could be loaded.
    pub fn partial(&self) -> bool {
        self.loaded() == 0 && self.known_total() > 0
    }
}

/// Two loads of one thread as one list: by event id, the later load's
/// copy winning, oldest first.
pub fn merge_comments(existing: Vec<NostrEvent>, fetched: Vec<NostrEvent>) -> Vec<NostrEvent> {
    let mut by_id: HashMap<EventId, NostrEvent> =
        existing.into_iter().map(|event| (event.id, event)).collect();
    for event in fetched {
        by_id.insert(event.id, event);
    }
    let mut merged: Vec<NostrEvent> = by_id.into_values().collect();
    merged.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    merged
}

/// Whether `event` references `root_id` via a lowercase `e` or uppercase `E` tag.
fn event_targets_root(event: &NostrEvent, root_id: EventId) -> bool {
    let target_hex = root_id.to_hex();
    event.tags.iter().any(|tag| {
        matches!(tag.kind(), "e" | "E")
            && tag
                .content()
                .is_some_and(|val| val.eq_ignore_ascii_case(&target_hex))
    })
}

/// The comments on the event `root` names, once it is known: the kind-1111
/// comments and the kind-1 replies that name it. They are fetched when
/// the root becomes known and each time the viewer asks again, and a
/// reply that names the root from then on joins the thread live.
pub fn use_comment_thread(root: impl Into<ReadSignal<Option<EventId>>>) -> CommentThread {
    let root = root.into();
    let mut comments = use_signal(Vec::<NostrEvent>::new);
    let mut error = use_signal(|| None::<String>);
    let mut loading = use_signal(|| false);
    let mut total = use_signal(|| 0usize);
    let mut last_root = use_signal(|| None::<EventId>);
    let stale = use_stale_guard();

    let load = use_callback(move |event_id: EventId| {
        let token = stale.bump();
        spawn(async move {
            if comments.read().is_empty() {
                loading.set(true);
            }
            error.set(None);
            let counts = get_counts_with_count_fallback(&event_id, Duration::from_secs(10)).await;
            if stale.is_stale(token) {
                return;
            }
            total.with_mut(|known| *known = (*known).max(counts.replies));

            let filter_lower = Filter::new()
                .kinds([Kind::Comment, Kind::TextNote])
                .event(event_id)
                .limit(500);
            let filter_upper = Filter::new()
                .kind(Kind::Comment)
                .custom_tag(nostr::filter::SingleLetterTag::UPPERCASE_E, event_id.to_hex())
                .limit(500);
            let (res_lower, res_upper) = futures::future::join(
                nostr_client::fetch_events_aggregated(filter_lower, Duration::from_secs(10)),
                nostr_client::fetch_events_aggregated(filter_upper, Duration::from_secs(10)),
            )
            .await;
            if stale.is_stale(token) {
                return;
            }
            match (res_lower, res_upper) {
                (Ok(mut lower), Ok(upper)) => {
                    lower.extend(upper);
                    invalidate_thread_tree_cache(&event_id);
                    let merged = merge_comments(comments.read().clone(), lower);
                    comments.set(merged);
                }
                (Ok(fetched), Err(e)) | (Err(e), Ok(fetched)) => {
                    log::warn!(
                        "Partial comment fetch failure for {}: {}",
                        event_id.to_hex(),
                        e
                    );
                    invalidate_thread_tree_cache(&event_id);
                    let merged = merge_comments(comments.read().clone(), fetched);
                    comments.set(merged);
                }
                (Err(e), Err(_)) => {
                    log::error!("Failed to fetch the comments of {}: {}", event_id.to_hex(), e);
                    if comments.read().is_empty() {
                        error.set(Some(format!("Failed to load comments: {}", e)));
                    }
                }
            }
            loading.set(false);
        });
    });

    use_effect(move || {
        let current_root = *root.read();
        if *last_root.peek() != current_root {
            let _ = stale.bump();
            last_root.set(current_root);
            comments.set(Vec::new());
            error.set(None);
            total.set(0);
            loading.set(current_root.is_some());
        }
        if let Some(event_id) = current_root {
            load.call(event_id);
        }
    });

    let add = use_callback(move |event: NostrEvent| {
        let already_loaded = comments.read().iter().any(|loaded| loaded.id == event.id);
        if already_loaded {
            return;
        }
        // The tree that was built from the thread is not the one to show now.
        if let Some(event_id) = *root.peek() {
            invalidate_thread_tree_cache(&event_id);
        }
        error.set(None);
        let merged = merge_comments(comments.read().clone(), vec![event]);
        comments.set(merged);
        total.with_mut(|known| *known = known.saturating_add(1));
    });

    let current_root = *root.read();
    let pinned_since = use_pinned_since(current_root);
    let live_filter_lower = current_root.map(|event_id| {
        Filter::new()
            .kinds([Kind::Comment, Kind::TextNote])
            .event(event_id)
            .since(pinned_since)
            .limit(0)
    });
    use_relay_subscription(live_filter_lower, move |event: &nostr::event::Event| {
        if let Some(active_root) = *root.peek()
            && event_targets_root(event, active_root)
        {
            add.call(event.clone());
        }
    });
    let live_filter_upper = current_root.map(|event_id| {
        Filter::new()
            .kind(Kind::Comment)
            .custom_tag(nostr::filter::SingleLetterTag::UPPERCASE_E, event_id.to_hex())
            .since(pinned_since)
            .limit(0)
    });
    use_relay_subscription(live_filter_upper, move |event: &nostr::event::Event| {
        if let Some(active_root) = *root.peek()
            && event_targets_root(event, active_root)
        {
            add.call(event.clone());
        }
    });

    let refresh = use_callback(move |(): ()| {
        if let Some(event_id) = *root.peek() {
            load.call(event_id);
        }
    });

    CommentThread {
        comments: comments.into(),
        error: error.into(),
        loading: loading.into(),
        total: total.into(),
        refresh,
        add,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr_sdk::prelude::{Keys, Timestamp};

    fn comment_at(secs: u64, content: &str) -> NostrEvent {
        EventBuilder::new(Kind::Comment, content)
            .custom_created_at(Timestamp::from(secs))
            .finalize(&Keys::generate())
            .expect("signed test comment")
    }

    /// A reload replaces what it brings back, keeps the rest, and the
    /// list stays oldest first.
    #[test]
    fn a_reload_merges_by_id_oldest_first() {
        let first = comment_at(100, "first");
        let second = comment_at(200, "second");
        let mut again = comment_at(100, "first, as the relays have it now");
        again.id = first.id;
        let merged = merge_comments(vec![second.clone(), first.clone()], vec![again.clone()]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, first.id);
        assert_eq!(merged[0].content, "first, as the relays have it now");
        assert_eq!(merged[1].id, second.id);
    }

    /// A comment shown before the relays echo it is not shown twice when
    /// they do.
    #[test]
    fn an_echo_of_a_loaded_comment_changes_nothing() {
        let first = comment_at(100, "first");
        let merged = merge_comments(vec![first.clone()], vec![first.clone()]);
        assert_eq!(merged.len(), 1);
    }
}
