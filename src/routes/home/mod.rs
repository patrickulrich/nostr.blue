pub mod types;
pub(crate) mod dvm_loader;
mod engagement;
mod feed_epoch;
mod feed_header;
mod feed_list;
mod feed_loaders;
pub(crate) use feed_loaders::adaptive_per_relay_limit;
mod live_session;
mod pagination;
mod progressive_paint;
mod realtime_sub;
#[cfg(test)]
mod tests;
mod wake_policy;

use crate::components::icons::{AlertTriangleIcon, GlobeIcon, RefreshIcon, ShieldIcon, SparklesIcon, UsersIcon};
use crate::components::note_composer::NoteMode;
use crate::components::{
    ClientInitializing, LoadMoreNotice, NewItemsNotice, NoteCardSkeleton, NoteComposer,
};
use crate::routes::Route;
#[cfg(feature = "native")]
use crate::feeds::classify::classify_event_dynamic;
use crate::feeds::definition::{FeedDefinition, FeedSortOrder, HomeContentTypes};
use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
use crate::hooks::{
    use_infinite_scroll_gated, use_mute_block_cache, use_stale_guard, use_user_lists,
};
use crate::routes::home::feed_epoch::{
    cache_key_for_feed, cache_store_snapshot, paint_cached_feed, phase_with_settle,
    read_cached_feed, waits_for_signer, Epoch, FeedPhaseCtx, HomeEpochKey, INITIAL_FEED_TARGET,
};
#[cfg(feature = "native")]
use crate::routes::home::feed_epoch::buffer_new_item;
use crate::routes::home::feed_header::HomeFeedHeader;
use crate::routes::home::feed_list::FeedListBody;
use crate::routes::home::live_session::{Keep, Live};
use crate::routes::home::pagination::{
    spawn_count_flush_round, trigger_home_load_more, HomePaginationCtx,
};
use crate::routes::home::progressive_paint::{
    accept_join_for, paint_items_progressively, set_loaded_with_probe, PROGRESSIVE_MIN_BATCH,
};
use crate::routes::home::realtime_sub::{realtime_since_floor, spawn_home_realtime_session};
#[cfg(feature = "web")]
use crate::routes::home::wake_policy::{
    attempt_wake_reload, document_is_hidden, poll_drift_indicates_freeze, WAKE_POLL_INTERVAL_MS,
};
use crate::services::aggregation::InteractionStreamHandle;
use crate::feeds::cache as feed_cache;
use crate::stores::relay;
use crate::stores::ui::scroll_restore;
use crate::stores::{auth_store, nostr_client, subscription_manager};
use crate::utils::list_kinds::NAMED_RELAYS;
use crate::utils::pagination::{BackwardPageCursor, RelayCursorSet};
use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
#[cfg(feature = "web")]
use crate::platform::dom::EventListener;
use nostr_sdk::prelude::EventId;
use std::cell::Cell;
use std::rc::Rc;
#[cfg(not(feature = "web"))]
use std::sync::atomic::{AtomicU64, Ordering};
use types::FeedType;

#[cfg(not(feature = "web"))]
static NEXT_HOME_SCROLL_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(not(feature = "web"))]
const HOME_SCROLL_TRACKER_JS: &str = r#"
(function() {
  const observerId = __OBSERVER_ID__;
  window.__nbHomeScrollCleanups = window.__nbHomeScrollCleanups || {};
  if (typeof window.__nbHomeScrollCleanups[observerId] === 'function') {
    window.__nbHomeScrollCleanups[observerId]();
  }
  let disposed = false;
  let timer = null;
  let lastSent = -1;
  function sendY() {
    timer = null;
    if (disposed) return;
    const y = window.scrollY || 0;
    window.__nostrBlueLastScrollY = y;
    if (y !== lastSent) {
      lastSent = y;
      dioxus.send(y);
    }
  }
  function onScroll() {
    if (disposed) return;
    window.__nostrBlueLastScrollY = window.scrollY || 0;
    if (!timer) {
      timer = setTimeout(sendY, 150);
    }
  }
  window.addEventListener('scroll', onScroll, { passive: true });
  sendY();
  return new Promise((resolve) => {
    window.__nbHomeScrollCleanups[observerId] = () => {
      if (disposed) return;
      disposed = true;
      if (timer) { clearTimeout(timer); timer = null; }
      window.removeEventListener('scroll', onScroll);
      delete window.__nbHomeScrollCleanups[observerId];
      resolve();
    };
  });
})();
"#;

#[component]
pub fn Home(list: String) -> Element {
    let navigator = use_navigator();
    let mut feed_state = use_signal(|| DataState::<Rc<Vec<FeedItem>>>::Pending);
    let mut refresh_trigger = use_signal(|| 0u32);
    // Session-persisted active feed & open-feed WoT filter so Back navigation
    // preserves both feed selection and `HOME_SCROLL_ANCHOR`.
    let mut feed_type = types::ACTIVE_HOME_FEED.signal();
    let mut open_feed_wot_only = types::HOME_OPEN_FEED_WOT_ONLY.signal();
    let mut has_more = use_signal(|| true);
    let mut relays_exhausted = use_signal(|| false);
    let mut buffered_older = use_signal(Vec::<FeedItem>::new);
    let mut prefetch_in_flight = use_signal(|| false);
    let mut pending_reveal_after_prefetch = use_signal(|| false);
    let mut initial_epoch_ready = use_signal(|| false);
    #[cfg_attr(not(feature = "web"), allow(unused_mut))]
    let mut scroll_y_sig = use_signal(|| 0.0f64);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let mut backward_cursor = use_signal(BackwardPageCursor::new);
    let mut relay_cursors = use_signal(RelayCursorSet::new);
    let mut pending_count_flush = use_signal(Vec::<EventId>::new);
    let mut count_flush_failures = use_signal(|| 0u32);
    let count_flush_nonce = use_stale_guard();
    let mut pagination_loading = use_signal(|| false);
    let mut pagination_error = use_signal(|| None::<String>);
    let mut interactions_loaded = use_signal(|| false);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let mut pending_posts = use_signal(Vec::<FeedItem>::new);
    let wake_trigger = use_signal(|| 0u32);
    #[cfg(feature = "web")]
    let wake_unproductive_streak = use_signal(|| 0u32);
    #[cfg(feature = "web")]
    let wake_top_at_bump: Signal<Option<u64>> = use_signal(|| None);
    #[cfg(feature = "web")]
    let wake_last_bumped: Signal<u64> = use_signal(|| 0);
    #[cfg(feature = "web")]
    let mut wake_listeners: Signal<Option<(EventListener, EventListener, EventListener)>> =
        use_signal(|| None);
    let mut realtime_started = use_signal(|| false);
    let mut realtime_epoch = use_signal(|| 0u64);
    let mut realtime_contacts_version = use_signal(|| None::<u64>);
    let subscription_ids = use_signal(Vec::<nostr::message::SubscriptionId>::new);
    let realtime_guards = use_signal(Vec::<subscription_manager::SpawnedSubscription>::new);
    let interaction_stream_handle: Signal<Option<InteractionStreamHandle>> = use_signal(|| None);
    let stale = use_stale_guard();
    let page_guard = use_stale_guard();
    let realtime_stale = use_stale_guard();
    #[cfg(not(feature = "web"))]
    let home_scroll_id = use_hook(|| NEXT_HOME_SCROLL_ID.fetch_add(1, Ordering::Relaxed));
    let mut last_loaded_key = use_signal(|| HomeEpochKey {
        refresh: 0,
        feed_type: feed_type.peek().clone(),
        signer_available: false,
        relays_applied: false,
        wake: 0,
        pubkey: auth_store::get_pubkey().unwrap_or_default(),
        content_types: HomeContentTypes::default(),
        open_wot_only: *open_feed_wot_only.peek(),
        client_gen: 0,
        session_gen: 0,
    });
    let feed_reset_generation = use_stale_guard();
    let relay_feed_sub_id: Signal<Option<nostr::message::SubscriptionId>> = use_signal(|| None);
    let relay_feed_ephemeral_urls = use_signal(Vec::<String>::new);
    let live = Live {
        ids: subscription_ids,
        guards: realtime_guards,
        counts: interaction_stream_handle,
        relay_feed_sub: relay_feed_sub_id,
        relay_feed_relays: relay_feed_ephemeral_urls,
    };
    let (all_lists, _lists_loading, _lists_error, _) = use_user_lists();
    let mut show_custom_feeds_modal = use_signal(|| false);
    let mut custom_feed_edit_target = use_signal(|| None::<FeedDefinition>);
    let mut mobile_composer_expanded = use_signal(|| false);
    let mut last_scroll_top_nonce = use_signal(|| {
        *crate::stores::ui::back_navigation::HOME_SCROLL_TOP_NONCE.peek()
    });
    let people_lists = use_memo(move || {
        all_lists
            .read()
            .iter()
            .filter(|list| list.kind == crate::utils::list_kinds::NAMED_PEOPLE)
            .cloned()
            .collect::<Vec<_>>()
    });
    let relay_lists = use_memo(move || {
        all_lists
            .read()
            .iter()
            .filter(|list| list.kind == NAMED_RELAYS)
            .cloned()
            .collect::<Vec<_>>()
    });

    // Shared viewport-aware engagement observer (IntersectionObserver + MutationObserver)
    let engagement_observer = crate::hooks::use_viewport_engagement::use_viewport_engagement_observer(
        None,
        pending_count_flush,
        count_flush_nonce,
    );

    // Deep link: set feed type from ?list= parameter (recovering encoded `&`/`=`/`%` intact)
    let resolved_list_param = nostrblue_core::stores::ui::resolve_router_query_param(
        &["/"],
        "list",
        (!list.is_empty()).then_some(list.clone()),
    )
    .unwrap_or_default();
    use_effect(use_reactive(&resolved_list_param, move |list_param| {
        if list_param.is_empty() {
            return;
        }
        let lists = people_lists.read();
        if lists.is_empty() {
            return;
        }
        if let Some(matching_list) = lists.iter().find(|l| l.identifier == list_param) {
            log::info!("Deep link: Setting feed to list '{}'", matching_list.name);
            feed_type.set(FeedType::PeopleList(Box::new(matching_list.clone())));
        } else {
            log::warn!("Deep link: List with identifier '{}' not found", list_param);
        }
    }));

    // Page-wake listeners (web)
    #[cfg(feature = "web")]
    use_effect(move || {
        let Some(window) = web_sys::window() else {
            return;
        };
        let Some(document) = window.document() else {
            return;
        };

        let fs_for_wake = feed_state;
        let pending_for_wake = pending_posts;
        let trig = wake_trigger;
        let bumped = wake_last_bumped;
        let streak = wake_unproductive_streak;
        let top_at_bump = wake_top_at_bump;

        let visibility_listener = {
            let fs = fs_for_wake;
            let p = pending_for_wake;
            let t = trig;
            let b = bumped;
            let s = streak;
            let tb = top_at_bump;
            EventListener::new(&document, "visibilitychange", move |_| {
                if !document_is_hidden() {
                    attempt_wake_reload("visibilitychange", fs, p, t, b, s, tb);
                }
            })
        };
        let focus_listener = {
            let fs = fs_for_wake;
            let p = pending_for_wake;
            let t = trig;
            let b = bumped;
            let s = streak;
            let tb = top_at_bump;
            EventListener::new(&window, "focus", move |_| {
                attempt_wake_reload("focus", fs, p, t, b, s, tb);
            })
        };
        let online_listener = {
            let fs = fs_for_wake;
            let p = pending_for_wake;
            let t = trig;
            let b = bumped;
            let s = streak;
            let tb = top_at_bump;
            EventListener::new(&window, "online", move |_| {
                attempt_wake_reload("online", fs, p, t, b, s, tb);
            })
        };
        wake_listeners.set(Some((
            visibility_listener,
            focus_listener,
            online_listener,
        )));
    });

    // Freeze-detection poll (web)
    #[cfg(feature = "web")]
    {
        let fs = feed_state;
        let p = pending_posts;
        let t = wake_trigger;
        let b = wake_last_bumped;
        let s = wake_unproductive_streak;
        let tb = wake_top_at_bump;
        use_future(move || async move {
            loop {
                let before_ms = crate::platform::timestamp::now_millis();
                crate::platform::timer::sleep_ms(WAKE_POLL_INTERVAL_MS).await;
                let elapsed_ms =
                    crate::platform::timestamp::now_millis().saturating_sub(before_ms);
                if poll_drift_indicates_freeze(elapsed_ms) {
                    log::info!(
                        "Wake poll: {}ms elapsed for a {}ms sleep — tab was frozen; checking staleness epoch",
                        elapsed_ms,
                        WAKE_POLL_INTERVAL_MS
                    );
                    attempt_wake_reload("freeze-detected-poll", fs, p, t, b, s, tb);
                }
            }
        });
    }

    #[cfg(feature = "web")]
    use_drop(move || {
        wake_listeners.set(None);
    });

    // Signed-out visitors on `/` move directly to the unified `/welcome` flow
    // instead of rendering a separate sign-in wall. Wait while a persisted
    // session is still restoring on cold boot so returning users stay on `/`.
    use_effect(move || {
        let auth = auth_store::AUTH_STATE.read();
        let has_session = auth.is_authenticated || auth.pubkey.is_some();
        drop(auth);
        if has_session {
            return;
        }
        let restoring = *crate::stores::user_prefs::AUTH_RESTORING.read();
        if restoring && auth_store::has_stored_session_hint() {
            return;
        }
        let _ = navigator.replace(Route::Welcome {});
    });

    // Single consolidated Home Epoch Coordinator:
    // teardown once -> paint versioned disk cache -> gate readiness ->
    // fetch Page 1 (with in-place Following -> Global zero-double-fetch fallback) ->
    // bump `realtime_epoch` to anchor & launch realtime subscription.
    use_effect(move || {
        let refresh = *refresh_trigger.read();
        let wake = *wake_trigger.read();
        let current_feed_type = feed_type.read().clone();
        let current_content_types = SETTINGS.resolve().home_feed().read().content_types;
        let current_open_wot = *open_feed_wot_only.read();
        let auth_state = auth_store::AUTH_STATE.read();
        let is_authenticated = auth_state.is_authenticated;
        let login_method = auth_state.login_method.clone();
        drop(auth_state);
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let _client_watch = nostr_client::NOSTR_CLIENT.read().is_some();
        let client_gen = nostr_client::client_generation();
        let session_gen = auth_store::session_generation();
        let has_signer = *nostr_client::HAS_SIGNER.read();

        if !client_initialized || auth_store::get_pubkey().is_none() {
            return;
        }
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let waiting_for_relays = has_signer && !user_relays_applied;
        let requires_signer = login_method
            .as_ref()
            .is_some_and(auth_store::LoginMethod::requires_signer);
        let signer_available = !requires_signer || has_signer;
        let cache_only = is_authenticated && requires_signer && !has_signer;
        let last_key = last_loaded_key.peek().clone();
        let (is_loading, has_data) = {
            let current_state = &*feed_state.peek();
            let loading = matches!(current_state, DataState::Loading);
            let data = matches!(current_state, DataState::Loaded(items) if !items.is_empty());
            (loading, data)
        };
        let feed_type_changed = current_feed_type != last_key.feed_type;
        let content_types_changed =
            !current_feed_type.is_custom() && current_content_types != last_key.content_types;
        let open_wot_changed =
            current_feed_type.supports_wot_toggle() && current_open_wot != last_key.open_wot_only;
        let current_pubkey = auth_store::get_pubkey().unwrap_or_default();
        let pubkey_changed = current_pubkey != last_key.pubkey;
        let refresh_changed = refresh != last_key.refresh;
        let signer_changed = signer_available != last_key.signer_available;
        let readiness_changed = user_relays_applied != last_key.relays_applied;
        let wake_changed = wake != last_key.wake;
        let client_gen_changed = client_gen != last_key.client_gen;
        let session_gen_changed = session_gen != last_key.session_gen;
        let any_change = feed_type_changed
            || content_types_changed
            || open_wot_changed
            || refresh_changed
            || signer_changed
            || readiness_changed
            || wake_changed
            || pubkey_changed
            || client_gen_changed
            || session_gen_changed;
        if (is_loading || has_data) && !any_change {
            log::debug!("Skipping feed re-load: no intentional change");
            return;
        }
        last_loaded_key.set(HomeEpochKey {
            refresh,
            feed_type: current_feed_type.clone(),
            signer_available,
            relays_applied: user_relays_applied,
            wake,
            pubkey: current_pubkey,
            content_types: current_content_types,
            open_wot_only: current_open_wot,
            client_gen,
            session_gen,
        });
        let token = stale.bump();
        let _ = page_guard.bump();
        let reload_reason = if feed_type_changed {
            "feed type change"
        } else if content_types_changed {
            "content settings change"
        } else if open_wot_changed {
            "WoT filter change"
        } else if refresh_changed {
            "manual refresh"
        } else if wake_changed {
            "page wake"
        } else if readiness_changed {
            "readiness reload"
        } else if pubkey_changed {
            "account switch"
        } else {
            "epoch reload"
        };
        if !has_data || feed_type_changed || content_types_changed || open_wot_changed {
            feed_state.set(DataState::Loading);
            feed_reset_generation.bump();
        }
        oldest_timestamp.set(None);
        backward_cursor.write().reset();
        relay_cursors.write().reset();
        pending_count_flush.write().clear();
        count_flush_failures.set(0);
        buffered_older.write().clear();
        relays_exhausted.set(false);
        prefetch_in_flight.set(false);
        pending_reveal_after_prefetch.set(false);
        initial_epoch_ready.set(false);
        has_more.set(true);
        pagination_loading.set(false);
        pagination_error.set(None);

        let _ = realtime_stale.bump();
        let keep_policy = if feed_type_changed || content_types_changed || open_wot_changed {
            Keep::NOTHING
        } else {
            Keep::EPOCH
        };
        crate::platform::spawn::spawn_forever_catch_unwind(
            "home_live_close",
            live.take(keep_policy).close(reload_reason),
        );
        pending_posts.set(Vec::new());
        crate::hooks::use_viewport_engagement::clear_engaged();
        engagement_observer.reset();
        realtime_started.set(false);
        let is_first_load = !*interactions_loaded.peek() || feed_type_changed;
        interactions_loaded.set(false);
        let is_wake_epoch = wake_changed;

        spawn(async move {
            if stale.is_stale(token) {
                log::debug!("Discarding stale feed request {}", token);
                return;
            }
            if is_wake_epoch
                && let Some(client) = nostr_client::get_client() {
                    relay::connection::revive_stale_pool(&client).await;
                }
            let buffer_new_items =
                !refresh_changed && !content_types_changed && !open_wot_changed;
            let restore_limit = {
                let anchor = scroll_restore::HOME_SCROLL_ANCHOR.peek();
                if anchor.is_set && anchor.feed_type_label == current_feed_type.label() {
                    anchor
                        .min_items_to_restore
                        .clamp(INITIAL_FEED_TARGET, feed_cache::MAX_INDEX_ENTRIES_PER_FEED)
                } else {
                    INITIAL_FEED_TARGET
                }
            };
            let base_ctx = FeedPhaseCtx {
                feed_type,
                last_loaded_key,
                feed_state,
                pending_posts,
                buffered_older,
                scroll_y: scroll_y_sig,
                initial_visible_target: restore_limit,
                feed_reset_generation,
                oldest_timestamp,
                interactions_loaded,
                interaction_stream_handle,
                stale,
                token,
                is_first_load,
                cache_top: None,
                cached_cursor: None,
                cached_count: 0,
                pending_count_flush,
                count_flush_nonce,
                relay_feed_ephemeral_urls,
                home_content_types: current_content_types,
                open_wot_only: current_open_wot,
            };
            let pubkey_str = auth_store::get_pubkey().unwrap_or_default();
            let cache_key = cache_key_for_feed(
                &current_feed_type,
                &pubkey_str,
                current_content_types,
                current_open_wot,
            );
            let cached =
                read_cached_feed(&cache_key, current_feed_type.sort_order(), restore_limit).await;
            if stale.is_stale(token) {
                return;
            }
            let epoch = Epoch {
                feed_type_changed: feed_type_changed || open_wot_changed || content_types_changed,
                pubkey_changed,
                has_data,
                buffer_new_items,
            };
            let cache_top = paint_cached_feed(&current_feed_type, &base_ctx, &epoch, &cached);
            if (cache_only && waits_for_signer(&current_feed_type)) || waiting_for_relays {
                has_more.set(false);
                initial_epoch_ready.set(true);
                return;
            }
            let phase_ctx = FeedPhaseCtx {
                cache_top,
                cached_cursor: cached.cursor,
                cached_count: cached.count,
                ..base_ctx
            };
            phase_with_settle(&current_feed_type, &phase_ctx).await;
            if !stale.is_stale(token) {
                initial_epoch_ready.set(true);
                realtime_epoch.with_mut(|e| *e = e.wrapping_add(1));
            }
        });
    });

    // Real-time subscription starter — tracks ONLY `realtime_epoch` (bumped
    // after Page 1 settles) and `CONTACTS_VERSION` (for live follow-set re-key),
    // eliminating the race where realtime fired before Page 1 completed.
    use_effect(move || {
        let rt_epoch = *realtime_epoch.read();
        let contacts_version = *nostr_client::CONTACTS_VERSION.read();
        if rt_epoch == 0 {
            return;
        }
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.peek();
        if !client_initialized {
            return;
        }
        let auth_state = auth_store::AUTH_STATE.peek();
        let is_authenticated = auth_state.is_authenticated;
        let login_method = auth_state.login_method.clone();
        drop(auth_state);
        let has_signer = *nostr_client::HAS_SIGNER.peek();
        let requires_signer = login_method
            .as_ref()
            .is_some_and(auth_store::LoginMethod::requires_signer);
        if is_authenticated && requires_signer && !has_signer {
            return;
        }
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.peek();
        if has_signer && !user_relays_applied {
            return;
        }
        if *realtime_started.peek() {
            if *realtime_contacts_version.peek() == Some(contacts_version) {
                return;
            }
            log::info!(
                "Contacts version changed ({}); re-keying realtime subscriptions",
                contacts_version
            );
            let _ = realtime_stale.bump();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "home_live_close",
                live.take(Keep::REKEY).close("a new follow set"),
            );
            realtime_started.set(false);
        }
        let current_feed_type = feed_type.peek().clone();
        let current_open_wot = *open_feed_wot_only.peek();
        let since_timestamp = match &*feed_state.peek() {
            DataState::Loaded(items) => items
                .first()
                .map(|i| i.sort_timestamp())
                .unwrap_or_else(realtime_since_floor),
            _ => realtime_since_floor(),
        };
        realtime_started.set(true);
        realtime_contacts_version.set(Some(contacts_version));
        let rt_token = realtime_stale.bump();
        spawn_home_realtime_session(
            current_feed_type,
            current_open_wot,
            since_timestamp,
            realtime_stale,
            rt_token,
            pending_posts,
            feed_state,
            realtime_guards,
            relay_feed_sub_id,
            relay_feed_ephemeral_urls,
        );
    });

    // NDB live events poller (native only)
    #[cfg(feature = "native")]
    {
        let ndb_pending = pending_posts;
        let fstate = feed_state;
        let ftype = feed_type;
        let open_wot = open_feed_wot_only;
        use_future(move || async move {
            loop {
                crate::platform::timer::sleep_ms(500).await;
                let events = crate::stores::ndb::drain_ndb_live_events();
                if events.is_empty() {
                    continue;
                }
                log::debug!("NDB live: {} new events", events.len());
                let rules = ftype.peek().dynamic_rules_with_wot(
                    SETTINGS.peek().home_feed.content_types,
                    *open_wot.peek(),
                );
                for item in events
                    .iter()
                    .filter_map(|event| classify_event_dynamic(event, &rules))
                {
                    buffer_new_item(item, ndb_pending, fstate);
                }
            }
        });
    }

    // Passive event-driven scroll position tracking (zero idle polling;
    // updates even when scrolling back to y == 0.0).
    let last_scroll_y: Rc<Cell<f64>> = use_hook(|| Rc::new(Cell::new(0.0)));
    #[cfg(feature = "web")]
    {
        let mut scroll_listener: Signal<Option<EventListener>> = use_signal(|| None);
        let sy = Rc::clone(&last_scroll_y);
        use_effect(move || {
            if let Some(window) = web_sys::window() {
                let y0 = window.scroll_y().unwrap_or(0.0);
                sy.set(y0);
                scroll_y_sig.set(y0);
                let win_clone = window.clone();
                let sy_clone = Rc::clone(&sy);
                let mut sy_sig_clone = scroll_y_sig;
                let listener = EventListener::new(&window, "scroll", move |_| {
                    let y = win_clone.scroll_y().unwrap_or(0.0);
                    sy_clone.set(y);
                    sy_sig_clone.set(y);
                });
                scroll_listener.set(Some(listener));
            }
        });
    }
    #[cfg(not(feature = "web"))]
    {
        let sy = Rc::clone(&last_scroll_y);
        use_future(move || {
            let sy = Rc::clone(&sy);
            let mut sy_sig = scroll_y_sig;
            async move {
                scroll_restore::setup_scroll_tracker().await;
                let script = HOME_SCROLL_TRACKER_JS
                    .replace("__OBSERVER_ID__", &home_scroll_id.to_string());
                let mut eval = document::eval(&script);
                while let Ok(y) = eval.recv::<f64>().await {
                    let clamped = y.max(0.0);
                    sy.set(clamped);
                    sy_sig.set(clamped);
                }
            }
        });
    }

    // Save scroll position + teardown live subscriptions & scroll tracker on unmount
    let scroll_y_for_drop = Rc::clone(&last_scroll_y);
    use_drop(move || {
        #[cfg(feature = "web")]
        let scroll_y = web_sys::window()
            .and_then(|w| w.scroll_y().ok())
            .unwrap_or_else(|| scroll_y_for_drop.get());
        #[cfg(not(feature = "web"))]
        let scroll_y = scroll_y_for_drop.get();
        if scroll_y > 0.0 {
            let loaded_len = match &*feed_state.peek() {
                DataState::Loaded(items) => items.len(),
                _ => 0,
            };
            let mut anchor = scroll_restore::HOME_SCROLL_ANCHOR.write();
            anchor.scroll_y = scroll_y;
            anchor.is_set = true;
            anchor.feed_type_label = feed_type.peek().label();
            anchor.min_items_to_restore = loaded_len;
            log::debug!(
                "Saved scroll position (sync): y={}, min_items={}",
                scroll_y,
                loaded_len
            );
        } else {
            let mut anchor = scroll_restore::HOME_SCROLL_ANCHOR.write();
            anchor.scroll_y = 0.0;
            anchor.is_set = false;
            anchor.min_items_to_restore = 0;
        }
        #[cfg(not(feature = "web"))]
        {
            let id_js =
                serde_json::to_string(&home_scroll_id).unwrap_or_else(|_| "0".to_string());
            let _ = document::eval(&format!(
                "if (window.__nbHomeScrollCleanups && typeof window.__nbHomeScrollCleanups[{id_js}] === 'function') {{ window.__nbHomeScrollCleanups[{id_js}](); }}"
            ));
        }
        crate::platform::spawn::spawn_forever_catch_unwind(
            "home_unmount",
            live.take(Keep::NOTHING).close("unmount"),
        );
    });

    // Restore scroll position after feed content loads (popstate/back nav)
    use_effect(move || {
        if let DataState::Loaded(items) = &*feed_state.read()
            && !items.is_empty() {
                let anchor = scroll_restore::HOME_SCROLL_ANCHOR.read();
                if anchor.is_set {
                    let label = anchor.feed_type_label.clone();
                    let scroll_y = anchor.scroll_y;
                    drop(anchor);
                    let current_label = feed_type.read().label();
                    if label == current_label {
                        spawn(async move {
                            if scroll_restore::was_popstate_nav().await {
                                crate::platform::timer::sleep_ms(100).await;
                                scroll_restore::set_scroll_y(scroll_y).await;
                                log::debug!("Restored scroll position (popstate): y={}", scroll_y);
                            }
                            scroll_restore::HOME_SCROLL_ANCHOR.write().is_set = false;
                        });
                    }
                }
            }
    });

    let pagination_ctx = HomePaginationCtx {
        feed_type,
        open_feed_wot_only,
        feed_state,
        pending_posts,
        buffered_older,
        relays_exhausted,
        prefetch_in_flight,
        pending_reveal_after_prefetch,
        initial_epoch_ready,
        has_more,
        oldest_timestamp,
        backward_cursor,
        relay_cursors,
        pending_count_flush,
        count_flush_nonce,
        pagination_loading,
        pagination_error,
        stale,
        page_guard,
        relay_feed_ephemeral_urls,
    };
    let load_more = move || {
        trigger_home_load_more(pagination_ctx);
    };

    let sentinel_id = use_infinite_scroll_gated(
        load_more,
        has_more,
        pagination_loading,
        initial_epoch_ready,
        feed_reset_generation,
    );

    // React to platform memory-pressure trims (`MEMORY_TRIM_GENERATION`):
    // cancel any in-flight pagination/prefetch, drop unrendered `buffered_older`,
    // and when near the top (`scroll_y < 1500px`) trim `feed_state` to 60 items
    // while resetting cursors cleanly so scrolling later refills seamlessly.
    const HOME_MEMORY_TRIM_KEEP: usize = 60;
    let mut last_trim_gen =
        use_signal(|| *crate::stores::memory_trim::MEMORY_TRIM_GENERATION.peek());
    use_effect(move || {
        let trim_gen = *crate::stores::memory_trim::MEMORY_TRIM_GENERATION.read();
        if trim_gen == *last_trim_gen.peek() {
            return;
        }
        last_trim_gen.set(trim_gen);
        let _ = page_guard.bump();
        prefetch_in_flight.set(false);
        pending_reveal_after_prefetch.set(false);
        buffered_older.write().clear();
        relays_exhausted.set(false);
        has_more.set(true);
        pagination_loading.set(false);
        backward_cursor.write().reset();
        relay_cursors.write().reset();

        let scroll_y = feed_epoch::current_scroll_y(scroll_y_sig);
        let current_items = match &*feed_state.peek() {
            DataState::Loaded(items) => Some(items.clone()),
            _ => None,
        };
        if let Some(items) = current_items {
            if scroll_y < 1500.0 && items.len() > HOME_MEMORY_TRIM_KEEP {
                let trimmed: Vec<FeedItem> =
                    items.iter().take(HOME_MEMORY_TRIM_KEEP).cloned().collect();
                let next_cursor = feed_epoch::deepest_cursor(None, &trimmed);
                oldest_timestamp.set(next_cursor);
                feed_state.set(DataState::Loaded(Rc::new(trimmed)));
                log::info!(
                    "Home memory trim: dropped buffered_older and trimmed feed_state {} -> {} items",
                    items.len(),
                    HOME_MEMORY_TRIM_KEEP
                );
            } else {
                let next_cursor = feed_epoch::deepest_cursor(None, &items);
                oldest_timestamp.set(next_cursor);
                log::info!(
                    "Home memory trim: cleared buffered_older (preserved {} rendered items at scroll_y={:.0})",
                    items.len(),
                    scroll_y
                );
            }
        }
    });

    // Track `count_flush_nonce` INSIDE the effect so bumps never re-render `Home`.
    let scroll_y_for_rerank = Rc::clone(&last_scroll_y);
    use_effect(move || {
        let nonce = count_flush_nonce.track();
        let sy = Rc::clone(&scroll_y_for_rerank);
        let rerank_cb: Rc<dyn Fn()> = Rc::new(move || {
            // Re-rank Engagement-sorted custom feeds once live counts arrive,
            // ONLY when near the top (`y <= 120px`) so mid-scroll readers never jump.
            if feed_type.peek().sort_order() != FeedSortOrder::Engagement {
                return;
            }
            if sy.get() > 120.0 {
                return;
            }
            let reordered_update = {
                if let DataState::Loaded(ref current) = *feed_state.peek() {
                    let mut reordered = current.to_vec();
                    crate::feeds::planner::sort_custom_feed_items(
                        &mut reordered,
                        FeedSortOrder::Engagement,
                    );
                    let order_changed = reordered
                        .iter()
                        .zip(current.iter())
                        .any(|(a, b)| a.event().id != b.event().id);
                    order_changed.then_some(reordered)
                } else {
                    None
                }
            };
            if let Some(reordered) = reordered_update {
                let mut fs = feed_state;
                fs.set(DataState::Loaded(Rc::new(reordered)));
            }
        });
        spawn_count_flush_round(
            nonce,
            count_flush_nonce,
            pending_count_flush,
            count_flush_failures,
            Some(rerank_cb),
        );
        // Re-arm Home's interaction stream on pagination growth or after its
        // 10-minute lifetime cap expires so counts stay live during long sessions.
        if *interactions_loaded.peek()
            && let DataState::Loaded(ref items) = *feed_state.peek()
        {
            let snapshot = items.clone();
            let token = stale.current();
            spawn(async move {
                engagement::rearm_interaction_stream_if_needed(
                    &snapshot,
                    stale,
                    token,
                    interaction_stream_handle,
                )
                .await;
            });
        }
    });

    // Immediately prepend compatible newly published own posts directly into
    // `feed_state` (never trapped behind "Show 1 new post", never leaking into
    // unrelated Custom/List/Relay feeds).
    use_effect(move || {
        let optimistic = feed_cache::OPTIMISTIC_FEED_INSERTS.read().clone();
        if optimistic.is_empty() {
            return;
        }
        let current_ft = feed_type.peek().clone();
        let home_types = SETTINGS.peek().home_feed.content_types;
        let viewer_pk = auth_store::get_pubkey().unwrap_or_default();
        let drained = feed_cache::drain_optimistic_feed_items_matching(|item| {
            current_ft.accepts_own_optimistic_post(item.event(), home_types, &viewer_pk)
        });
        if drained.is_empty() {
            return;
        }
        let sort_order = current_ft.sort_order();
        let current_loaded = match &*feed_state.peek() {
            DataState::Loaded(items) => Some(items.to_vec()),
            _ => None,
        };
        if let Some(current) = current_loaded {
            let mut list = crate::feeds::list::FeedList::from_sorted_items(current);
            let (landed, mutated) = list.insert_batch_with_sort(drained, sort_order);
            if !landed.is_empty() || mutated {
                {
                    let mut queue = pending_count_flush.write();
                    for item in &landed {
                        if !queue.contains(&item.event().id) {
                            queue.push(item.event().id);
                        }
                    }
                }
                count_flush_nonce.bump();
                list.trim_oldest(crate::feeds::list::DEFAULT_FEED_CAP);
                set_loaded_with_probe(&mut feed_state, feed_reset_generation, list.into_items());
            }
        } else {
            pending_posts.write().extend(drained);
        }
    });

    let mut refresh_and_scroll_to_top = move || {
        let current = *refresh_trigger.read();
        refresh_trigger.set(current + 1);
        spawn(async move {
            scroll_restore::set_scroll_y(0.0).await;
        });
    };

    let mut accept_pending_posts = move || {
        let current = match feed_state.read().clone() {
            DataState::Loaded(items) => items.to_vec(),
            _ => return,
        };
        let pending: Vec<FeedItem> = pending_posts.write().drain(..).collect();
        if pending.is_empty() {
            return;
        }
        let sort_order = feed_type.peek().sort_order();
        let mut list = crate::feeds::list::FeedList::from_sorted_items(current);
        let (landed_items, existing_mutated) = list.insert_batch_with_sort(pending, sort_order);
        if landed_items.is_empty() && !existing_mutated {
            return;
        }
        {
            let mut queue = pending_count_flush.write();
            for item in &landed_items {
                if !queue.contains(&item.event().id) {
                    queue.push(item.event().id);
                }
            }
        }
        count_flush_nonce.bump();
        spawn(async move {
            scroll_restore::set_scroll_y(0.0).await;
        });
        {
            let feed_type_at_accept = feed_type.read().clone();
            let open_wot_at_accept = *open_feed_wot_only.peek();
            let home_types_at_accept = SETTINGS.peek().home_feed.content_types;
            let pubkey_at_accept = auth_store::get_pubkey().unwrap_or_default();
            let cache_key = cache_key_for_feed(
                &feed_type_at_accept,
                &pubkey_at_accept,
                home_types_at_accept,
                open_wot_at_accept,
            );
            let generation_at_accept = feed_reset_generation.current();
            let store_fs = feed_state;
            let store_pending = pending_posts;
            let store_buffered = buffered_older;
            let generation_signal = feed_reset_generation;
            let feed_type_signal = feed_type;
            spawn(async move {
                crate::platform::timer::sleep_ms(1500).await;
                if generation_signal.current() != generation_at_accept
                    || *feed_type_signal.read() != feed_type_at_accept
                    || auth_store::get_pubkey().unwrap_or_default() != pubkey_at_accept
                {
                    log::debug!("Accept-store skipped: feed epoch or account changed");
                    return;
                }
                let snapshot = cache_store_snapshot(
                    store_fs,
                    store_pending,
                    store_buffered,
                    Vec::new(),
                    sort_order,
                );
                if let Err(e) = feed_cache::store_feed_items(&cache_key, &snapshot).await {
                    log::warn!("Failed to store accepted posts to cache: {}", e);
                }
            });
        }
        if landed_items.len() < PROGRESSIVE_MIN_BATCH || existing_mutated {
            list.trim_oldest(crate::feeds::list::DEFAULT_FEED_CAP);
            set_loaded_with_probe(&mut feed_state, feed_reset_generation, list.into_items());
            return;
        }
        paint_items_progressively(
            &mut feed_state,
            feed_reset_generation,
            landed_items,
            accept_join_for(sort_order),
        );
    };

    // Re-tapping `Home` in sidebar, tablet rail, or mobile bottom bar scrolls
    // smoothly to top and reveals any buffered pending posts.
    use_effect(move || {
        let nonce = *crate::stores::ui::back_navigation::HOME_SCROLL_TOP_NONCE.read();
        if nonce == 0 || *last_scroll_top_nonce.peek() == nonce {
            return;
        }
        last_scroll_top_nonce.set(nonce);
        if !pending_posts.peek().is_empty() {
            accept_pending_posts();
        } else {
            spawn(async move {
                scroll_restore::set_scroll_y(0.0).await;
            });
        }
    });

    let auth = auth_store::AUTH_STATE.read();
    let is_authenticated = auth.is_authenticated;
    let has_session = is_authenticated || auth.pubkey.is_some();
    let feed_loading = feed_state.read().is_loading();
    let active_feed = feed_type.read().clone();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();

    if !has_session {
        return rsx! {
            div { class: "min-h-screen" }
        };
    }

    rsx! {
        div { class: "min-h-screen",
            HomeFeedHeader {
                is_authenticated: has_session,
                feed_type,
                open_feed_wot_only,
                feed_loading,
                people_lists,
                relay_lists,
                on_refresh: move |_| refresh_and_scroll_to_top(),
                on_manage_custom_feeds: move |_| {
                    custom_feed_edit_target.set(None);
                    show_custom_feeds_modal.set(true);
                },
                on_edit_custom_feed: move |def| {
                    custom_feed_edit_target.set(Some(def));
                    show_custom_feeds_modal.set(true);
                },
            }
            if *show_custom_feeds_modal.read() {
                {
                    let active_custom_id = match &active_feed {
                        FeedType::Custom(def) => Some(def.id.clone()),
                        _ => None,
                    };
                    let initial_edit = custom_feed_edit_target.read().clone();
                    rsx! {
                        crate::components::CustomFeedManagerModal {
                            open: show_custom_feeds_modal,
                            all_lists,
                            active_custom_feed_id: active_custom_id,
                            initial_edit_feed: initial_edit,
                            on_open_feed: move |def| {
                                feed_type.set(FeedType::Custom(Box::new(def)));
                                custom_feed_edit_target.set(None);
                                show_custom_feeds_modal.set(false);
                            },
                            on_active_updated: move |def| {
                                feed_type.set(FeedType::Custom(Box::new(def)));
                            },
                            on_active_deleted: move |_| {
                                feed_type.set(FeedType::Following);
                            },
                            on_close: move |_| {
                                custom_feed_edit_target.set(None);
                                show_custom_feeds_modal.set(false);
                            },
                        }
                    }
                }
            }
            if is_authenticated {
                // On phones (< 640px), show a sleek 1-line tap-to-expand strip so
                // the first post is visible immediately above the fold; on tablet/desktop
                // keep the inline composer ready.
                div { class: "hidden sm:block",
                    NoteComposer { mode: NoteMode::Inline }
                }
                div { class: "sm:hidden",
                    if *mobile_composer_expanded.read() {
                        div { class: "relative",
                            div { class: "flex items-center justify-between px-4 pt-2.5 bg-background",
                                span { class: "text-xs font-semibold text-muted-foreground", "Quick note" }
                                button {
                                    r#type: "button",
                                    class: "text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                                    onclick: move |_| mobile_composer_expanded.set(false),
                                    "Collapse"
                                }
                            }
                            NoteComposer { mode: NoteMode::Inline }
                        }
                    } else {
                        div { class: "px-3 py-2.5 border-b border-border bg-background",
                            button {
                                r#type: "button",
                                class: "w-full flex items-center gap-2.5 px-3 py-2 rounded-full bg-card border border-border hover:border-blue-500/45 text-left transition cursor-pointer",
                                onclick: move |_| mobile_composer_expanded.set(true),
                                crate::routes::sidebar::CurrentUserAvatar { class: "w-6 h-6 rounded-full shrink-0".to_string() }
                                span { class: "text-xs text-muted-foreground flex-1 truncate",
                                    "What's on your mind?"
                                }
                                span { class: "text-xs font-semibold text-blue-500 shrink-0",
                                    "Quick note"
                                }
                            }
                        }
                    }
                }
            }
            // Live-now discovery rail lives outside empty/loading feed branches
            // so streams remain discoverable even while a feed loads or is quiet
            // (collapses to 0px when nobody is live; Stories stay on /photos & /profile).
            if client_initialized {
                crate::components::HomeLiveNowRail {}
            }
            div {
                if !client_initialized {
                    ClientInitializing {}
                } else if feed_state.read().is_pending() || feed_state.read().is_loading() {
                    div { class: "divide-y divide-border",
                        for i in 0..5 {
                            NoteCardSkeleton { key: "{i}" }
                        }
                    }
                } else if let Some(err) = feed_state.read().error() {
                    div { class: "py-14 px-6 text-center",
                        div { class: "max-w-sm mx-auto space-y-4",
                            div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                                AlertTriangleIcon { class: "w-7 h-7".to_string() }
                            }
                            div { class: "space-y-1.5",
                                h3 { class: "text-base font-semibold text-foreground",
                                    "Couldn't load feed"
                                }
                                p { class: "text-xs text-muted-foreground", "{err}" }
                            }
                            div { class: "flex flex-wrap items-center justify-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| refresh_and_scroll_to_top(),
                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Retry" }
                                }
                                if active_feed != FeedType::Global {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full border border-border hover:bg-accent text-xs font-medium transition cursor-pointer",
                                        onclick: move |_| feed_type.set(FeedType::Global),
                                        GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                                        span { "Explore Global" }
                                    }
                                }
                            }
                        }
                    }
                } else if let Some(feed_items) = feed_state.read().data() {
                    if feed_items.is_empty() {
                        div { class: "py-14 px-6 text-center",
                            div { class: "max-w-sm mx-auto space-y-4",
                                div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                                    if active_feed.supports_wot_toggle() && *open_feed_wot_only.read() {
                                        ShieldIcon { class: "w-7 h-7".to_string() }
                                    } else if active_feed.is_custom() {
                                        SparklesIcon { class: "w-7 h-7".to_string() }
                                    } else {
                                        UsersIcon { class: "w-7 h-7".to_string() }
                                    }
                                }
                                div { class: "space-y-1.5",
                                    h3 { class: "text-base font-semibold text-foreground",
                                        if active_feed.supports_wot_toggle() && *open_feed_wot_only.read() {
                                            "No Web of Trust posts yet"
                                        } else {
                                            "No posts yet"
                                        }
                                    }
                                    p { class: "text-xs text-muted-foreground",
                                        if active_feed.supports_wot_toggle() && *open_feed_wot_only.read() {
                                            "None of the recent posts on this feed matched your Web of Trust threshold."
                                        } else if active_feed.is_custom() {
                                            "Try broadening your custom feed sources, content types, or filters."
                                        } else {
                                            "Follow a few accounts or browse the Global feed to see activity here."
                                        }
                                    }
                                }
                                div { class: "flex flex-wrap items-center justify-center gap-2",
                                    if active_feed.supports_wot_toggle() && *open_feed_wot_only.read() {
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                                            onclick: move |_| open_feed_wot_only.set(false),
                                            ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                                            span { "Show all posts" }
                                        }
                                    } else if let FeedType::Custom(ref def) = active_feed {
                                        {
                                            let def_for_edit = (**def).clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                                                    onclick: move |_| {
                                                        custom_feed_edit_target.set(Some(def_for_edit.clone()));
                                                        show_custom_feeds_modal.set(true);
                                                    },
                                                    SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                                    span { "Edit custom feed" }
                                                }
                                            }
                                        }
                                    } else if active_feed != FeedType::Global {
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                                            onclick: move |_| feed_type.set(FeedType::Global),
                                            GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                                            span { "Explore Global" }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full border border-border hover:bg-accent text-xs font-medium transition cursor-pointer",
                                        onclick: move |_| refresh_and_scroll_to_top(),
                                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                        span { "Refresh" }
                                    }
                                }
                            }
                        }
                    } else {
                        PendingPostsBanner {
                            pending_posts,
                            on_show: move |_| accept_pending_posts(),
                        }
                        FeedListBody {
                            items: feed_items.clone(),
                            cached_muted_posts: cached_muted_posts.read().clone(),
                            cached_blocked_users: cached_blocked_users.read().clone(),
                            cached_muted_words: cached_muted_words.read().clone(),
                            show_reply_context: active_feed.shows_reply_context(),
                            show_wot_cue: active_feed.is_open_feed(),
                        }
                        if pagination_error.read().is_some() {
                            LoadMoreNotice {
                                on_retry: move |_| load_more(),
                            }
                        } else if *has_more.read() {
                            div {
                                id: "{sentinel_id}",
                                class: "p-8 flex justify-center",
                                if *pagination_loading.read() {
                                    span { class: "flex items-center gap-2 text-xs text-muted-foreground",
                                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                        "Loading more..."
                                    }
                                }
                            }
                        } else {
                            div { class: "p-8 text-center text-xs text-muted-foreground",
                                "You've reached the end"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Isolated sticky banner for buffered live posts so `pending_posts` arrivals
/// never re-render the parent `Home` component or diff `FeedListBodyProps`.
#[component]
fn PendingPostsBanner(
    pending_posts: Signal<Vec<FeedItem>>,
    on_show: EventHandler<()>,
) -> Element {
    let count = pending_posts.read().len();
    rsx! {
        NewItemsNotice {
            count,
            singular: "post",
            plural: "posts",
            sticky_top_class: Some("top-[calc(var(--safe-area-top)+96px)] lg:top-[96px]"),
            on_show,
        }
    }
}
