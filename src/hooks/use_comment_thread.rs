//! The comments on an event (or addressable coordinate), as a viewer shows them:
//! fetched in parallel with NIP-45 counts via DB-first + relay merge once relays
//! are ready, joined live by ONE coalesced `AutoMulti` subscription, filtered for
//! NIP-09 deletions / NIP-62 vanishes, and ready for thread-tree rendering.

use nostrblue_protocol::CompactSortExt;
use crate::hooks::use_stale_guard;
use crate::services::aggregation::get_counts_with_count_fallback;
use crate::stores::{event_cache, nostr_client, subscription_manager};
use crate::utils::thread_tree::invalidate_thread_tree_cache;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Coordinate, Event as NostrEvent, EventId, Filter, Kind, SingleLetterTag, Timestamp};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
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

fn is_comment_visible(event: &NostrEvent) -> bool {
    !event_cache::is_event_deleted_peek(&event.id, &event.pubkey)
        && !event_cache::is_author_vanished_peek(&event.pubkey, event.created_at.as_secs())
}

/// Two loads of one thread as one list: by event id, the later load's
/// copy winning, oldest first, excluding NIP-09 deleted and NIP-62 vanished
/// events.
pub fn merge_comments(existing: Vec<NostrEvent>, fetched: Vec<NostrEvent>) -> Vec<NostrEvent> {
    let mut by_id: HashMap<EventId, NostrEvent> = existing
        .into_iter()
        .filter(is_comment_visible)
        .map(|event| (event.id, event))
        .collect();
    for event in fetched {
        if is_comment_visible(&event) {
            by_id.insert(event.id, event);
        }
    }
    let mut merged: Vec<NostrEvent> = by_id.into_values().collect();
    merged.sort_compact_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    merged
}

/// Whether `event` references `root_id` (via `e`/`E`) or `coord_kpi` (via `a`/`A`).
fn event_targets_root(
    event: &NostrEvent,
    root_id: Option<EventId>,
    coord_kpi: Option<&str>,
) -> bool {
    let target_hex = root_id.map(|id| id.to_hex());
    event.tags.iter().any(|tag| match tag.kind() {
        "e" | "E" => target_hex.as_deref().is_some_and(|hex| {
            tag.content()
                .is_some_and(|val| val.eq_ignore_ascii_case(hex))
        }),
        "a" | "A" => coord_kpi.is_some_and(|kpi| {
            tag.content()
                .is_some_and(|val| val.eq_ignore_ascii_case(kpi))
        }),
        _ => false,
    })
}

fn build_comment_filters(
    root_id: Option<EventId>,
    coord_kpi: Option<&str>,
    since: Option<Timestamp>,
    limit: usize,
) -> Vec<Filter> {
    let mut filters = Vec::new();
    if let Some(event_id) = root_id {
        let mut f_lower = Filter::new()
            .kinds([Kind::Comment, Kind::TextNote])
            .event(event_id)
            .limit(limit);
        let mut f_upper = Filter::new()
            .kind(Kind::Comment)
            .custom_tag(SingleLetterTag::UPPERCASE_E, event_id.to_hex())
            .limit(limit);
        if let Some(ts) = since {
            f_lower = f_lower.since(ts);
            f_upper = f_upper.since(ts);
        }
        filters.push(f_lower);
        filters.push(f_upper);
    }
    if let Some(kpi) = coord_kpi {
        let mut f_a_lower = Filter::new()
            .kinds([Kind::Comment, Kind::TextNote])
            .custom_tag(SingleLetterTag::LOWERCASE_A, kpi)
            .limit(limit);
        let mut f_a_upper = Filter::new()
            .kind(Kind::Comment)
            .custom_tag(SingleLetterTag::UPPERCASE_A, kpi)
            .limit(limit);
        if let Some(ts) = since {
            f_a_lower = f_a_lower.since(ts);
            f_a_upper = f_a_upper.since(ts);
        }
        filters.push(f_a_lower);
        filters.push(f_a_upper);
    }
    filters
}

/// The comments on the event `root` names, once it is known: the kind-1111
/// comments and the kind-1 replies that name it.
pub fn use_comment_thread(root: impl Into<ReadSignal<Option<EventId>>>) -> CommentThread {
    let empty_coord: Signal<Option<Coordinate>> = use_signal(|| None);
    use_comment_thread_for_coordinate(root, empty_coord)
}

/// Like [`use_comment_thread`], and additionally matches NIP-22 `#A`/`#a`
/// coordinate comments for addressable events (Articles, Calendar Events,
/// Radio Stations, Places, etc.).
pub fn use_comment_thread_for_coordinate(
    root: impl Into<ReadSignal<Option<EventId>>>,
    coordinate: impl Into<ReadSignal<Option<Coordinate>>>,
) -> CommentThread {
    let root = root.into();
    let coordinate = coordinate.into();
    let mut comments = use_signal(Vec::<NostrEvent>::new);
    let mut error = use_signal(|| None::<String>);
    let mut loading = use_signal(|| false);
    let mut total = use_signal(|| 0usize);
    let mut last_target = use_signal(|| (None::<EventId>, None::<String>));
    let stale = use_stale_guard();
    let live_stale = use_stale_guard();
    let active_live_sub: Rc<RefCell<Option<subscription_manager::SpawnedSubscription>>> =
        use_hook(|| Rc::new(RefCell::new(None)));

    let load = use_callback(move |(event_id, coord_kpi): (Option<EventId>, Option<String>)| {
        if event_id.is_none() && coord_kpi.is_none() {
            return;
        }
        let token = stale.bump();
        spawn(async move {
            if comments.peek().is_empty() {
                loading.set(true);
            }
            error.set(None);

            let filters = build_comment_filters(event_id, coord_kpi.as_deref(), None, 500);

            // Run NIP-45 count fallback in PARALLEL with DB+relay comment fetch
            // so slow count relays never block comment loading.
            let count_fut = async move {
                match event_id {
                    Some(eid) => Some(get_counts_with_count_fallback(&eid, Duration::from_secs(8)).await),
                    None => None,
                }
            };
            let fetch_futs = filters
                .into_iter()
                .map(|f| nostr_client::fetch_events_db_merge(f, Duration::from_secs(10)));
            let (counts_opt, fetch_results) =
                futures::future::join(count_fut, futures::future::join_all(fetch_futs)).await;

            if stale.is_stale(token) {
                return;
            }
            if let Some(counts) = counts_opt {
                total.with_mut(|known| *known = (*known).max(counts.replies));
            }

            let mut combined = Vec::new();
            let mut any_ok = false;
            let mut first_err: Option<String> = None;
            for res in fetch_results {
                match res {
                    Ok(evs) => {
                        any_ok = true;
                        combined.extend(evs);
                    }
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                }
            }

            if any_ok {
                if let Some(eid) = event_id {
                    invalidate_thread_tree_cache(&eid);
                }
                let merged = merge_comments(comments.peek().clone(), combined);
                comments.set(merged);
            } else if let Some(e) = first_err {
                log::error!("Failed to fetch comments: {}", e);
                if comments.peek().is_empty() {
                    error.set(Some(format!("Failed to load comments: {}", e)));
                }
            }
            loading.set(false);
        });
    });

    let add = use_callback(move |event: NostrEvent| {
        if !is_comment_visible(&event) {
            return;
        }
        let already_loaded = comments.peek().iter().any(|loaded| loaded.id == event.id);
        if already_loaded {
            return;
        }
        if let Some(event_id) = *root.peek() {
            invalidate_thread_tree_cache(&event_id);
        }
        error.set(None);
        let merged = merge_comments(comments.peek().clone(), vec![event]);
        comments.set(merged);
        total.with_mut(|known| *known = known.saturating_add(1));
    });

    // Fetch effect: resets when target changes and loads once client/relays are ready
    // (or reloads after client rebuilds). Signals MUST be read inside `use_effect` so
    // Dioxus's `ReactiveContext` re-runs the effect when readiness flips `false -> true`.
    use_effect(move || {
        let current_root = *root.read();
        let current_coord = coordinate.read().as_ref().map(|c| c.to_string());
        let _client = nostr_client::NOSTR_CLIENT.read();
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let network_ready = client_ready && (!has_signer || relays_applied);
        let target_key = (current_root, current_coord.clone());
        let target_changed = *last_target.peek() != target_key;
        if target_changed {
            let _ = stale.bump();
            last_target.set(target_key.clone());
            comments.set(Vec::new());
            error.set(None);
            total.set(0);
            loading.set(current_root.is_some() || current_coord.is_some());
        }
        if network_ready && (current_root.is_some() || current_coord.is_some()) {
            load.call(target_key);
        }
    });

    // Single coalesced `AutoMulti` live subscription routed via NotificationDispatcher.
    {
        let sub_slot = Rc::clone(&active_live_sub);
        use_effect(move || {
            let current_root = *root.read();
            let current_coord = coordinate.read().as_ref().map(|c| c.to_string());
            let _client = nostr_client::NOSTR_CLIENT.read();
            let ready = *nostr_client::CLIENT_INITIALIZED.read()
                && (!*nostr_client::HAS_SIGNER.read()
                    || *crate::stores::relay::USER_RELAYS_APPLIED.read());
            let token = live_stale.bump();
            let prev = sub_slot.borrow_mut().take();
            if let Some(prev_guard) = prev {
                crate::platform::spawn::spawn_cleanup_catch_unwind(
                    "comment_thread_live_close",
                    async move {
                        prev_guard.shutdown().await;
                    },
                );
            }
            if !ready || (current_root.is_none() && current_coord.is_none()) {
                return;
            }
            let filters = build_comment_filters(
                current_root,
                current_coord.as_deref(),
                Some(Timestamp::from(crate::platform::timestamp::now_secs())),
                0,
            );
            if filters.is_empty() {
                return;
            }
            let holder_id = format!(
                "comments:{}",
                current_root
                    .map(|id| id.to_hex())
                    .or_else(|| current_coord.clone())
                    .unwrap_or_default()
            );
            let sub_slot_spawn = Rc::clone(&sub_slot);
            spawn(async move {
                let Some(client) = nostr_client::get_client() else {
                    return;
                };
                match subscription_manager::spawn_subscription_with_holder(
                    client,
                    subscription_manager::SubTarget::AutoMulti(filters),
                    None,
                    holder_id,
                    subscription_manager::stale_check(move || live_stale.is_stale(token)),
                    subscription_manager::on_event(move |event: &NostrEvent| {
                        let active_root = *root.peek();
                        let active_coord = coordinate.peek().as_ref().map(|c| c.to_string());
                        if event_targets_root(event, active_root, active_coord.as_deref()) {
                            add.call(event.clone());
                        }
                    }),
                )
                .await
                {
                    Ok(guard) => {
                        if live_stale.is_stale(token) {
                            guard.shutdown().await;
                            return;
                        }
                        let old = sub_slot_spawn.borrow_mut().replace(guard);
                        if let Some(old_guard) = old {
                            old_guard.shutdown().await;
                        }
                    }
                    Err(e) => {
                        log::debug!("use_comment_thread live subscribe failed: {e}");
                    }
                }
            });
        });
    }

    {
        let sub_slot = Rc::clone(&active_live_sub);
        use_drop(move || {
            let _ = live_stale.bump();
            if let Some(guard) = sub_slot.borrow_mut().take() {
                crate::platform::spawn::spawn_cleanup_catch_unwind(
                    "comment_thread_drop_close",
                    async move {
                        guard.shutdown().await;
                    },
                );
            }
        });
    }

    let refresh = use_callback(move |(): ()| {
        let current_root = *root.peek();
        let current_coord = coordinate.peek().as_ref().map(|c| c.to_string());
        if current_root.is_some() || current_coord.is_some() {
            load.call((current_root, current_coord));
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
    use nostr_sdk::prelude::{Keys, Tag, Timestamp};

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

    #[test]
    fn build_comment_filters_supports_event_and_coordinate_roots() {
        let eid = EventId::from_slice(&[0x33; 32]).unwrap();
        let pk = Keys::generate().public_key();
        let kpi = format!("30023:{}:post-1", pk.to_hex());

        let event_only = build_comment_filters(Some(eid), None, None, 500);
        assert_eq!(event_only.len(), 2);

        let both = build_comment_filters(Some(eid), Some(&kpi), Some(Timestamp::from(100)), 0);
        assert_eq!(both.len(), 4);

        let coord_comment = EventBuilder::new(Kind::Comment, "nice article")
            .tag(Tag::custom("A", [kpi.clone()]))
            .finalize(&Keys::generate())
            .unwrap();
        assert!(event_targets_root(&coord_comment, Some(eid), Some(&kpi)));
    }
}
