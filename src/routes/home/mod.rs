pub mod types;
mod engagement;
mod feed_epoch;
mod feed_header;
mod feed_list;
mod feed_loaders;
mod live_session;
mod pagination;
mod progressive_paint;
mod realtime_sub;
#[cfg(test)]
mod tests;
mod wake_policy;

use crate::components::note_composer::NoteMode;
use crate::components::{ClientInitializing, NewItemsNotice, NoteCardSkeleton, NoteComposer};
use crate::routes::Route;
#[cfg(feature = "native")]
use crate::feeds::classify::classify_event;
use crate::hooks::{
    use_infinite_scroll_with_generation, use_mute_block_cache, use_stale_guard, use_user_lists,
};
use crate::routes::home::feed_epoch::{
    cache_key_for_feed, cache_store_snapshot, paint_cached_feed, phase_with_settle,
    read_cached_feed, waits_for_signer, Epoch, FeedPhaseCtx,
};
#[cfg(feature = "native")]
use crate::routes::home::feed_epoch::buffer_new_item;
use crate::routes::home::feed_header::HomeFeedHeader;
use crate::routes::home::feed_list::FeedListBody;
use crate::routes::home::live_session::{Keep, Live};
use crate::routes::home::pagination::{spawn_count_flush_round, trigger_home_load_more};
use crate::routes::home::progressive_paint::{
    accept_into_feed, paint_items_progressively, set_loaded_with_probe, PROGRESSIVE_MIN_BATCH,
};
use crate::routes::home::realtime_sub::{realtime_since_floor, spawn_home_realtime_session};
#[cfg(feature = "web")]
use crate::routes::home::wake_policy::{
    attempt_wake_reload, document_is_hidden, poll_drift_indicates_freeze, WAKE_POLL_INTERVAL_MS,
};
use crate::services::aggregation::InteractionStreamHandle;
use crate::stores::feed_cache;
use crate::stores::relay;
use crate::stores::ui::scroll_restore;
use crate::stores::{auth_store, nostr_client, subscription_manager};
use crate::utils::list_kinds::NAMED_RELAYS;
use crate::utils::pagination::{BackwardPageCursor, RelayCursorSet};
use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
#[cfg(feature = "web")]
use gloo_events::EventListener;
use nostr_sdk::prelude::{EventId, Kind};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use types::FeedType;

static NEXT_HOME_OBSERVER_ID: AtomicU64 = AtomicU64::new(1);

const HOME_ENGAGEMENT_OBSERVER_JS: &str = r#"
(function() {
  const observerId = __OBSERVER_ID__;
  window.__nbHomeEngagementCleanups = window.__nbHomeEngagementCleanups || {};
  if (typeof window.__nbHomeEngagementCleanups[observerId] === 'function') {
    window.__nbHomeEngagementCleanups[observerId]();
  }
  const seen = new Set();
  let pending = [];
  let flushTimer = null;
  let disposed = false;

  function flush() {
    flushTimer = null;
    if (disposed || pending.length === 0) return;
    const batch = pending.splice(0, 30);
    dioxus.send(batch);
    if (pending.length > 0) {
      flushTimer = setTimeout(flush, 150);
    }
  }

  function queueId(id) {
    if (!id || seen.has(id)) return;
    seen.add(id);
    pending.push(id);
    if (pending.length >= 20) {
      if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
      flush();
    } else if (!flushTimer) {
      flushTimer = setTimeout(flush, 250);
    }
  }

  const io = typeof IntersectionObserver !== 'undefined'
    ? new IntersectionObserver((entries) => {
        if (disposed) return;
        for (const entry of entries) {
          if (entry.isIntersecting) {
            const id = entry.target.getAttribute('data-event-id');
            queueId(id);
            io.unobserve(entry.target);
          }
        }
      }, { rootMargin: '200px 0px' })
    : null;

  function observeElement(el) {
    if (!el || !io) return;
    const id = el.getAttribute && el.getAttribute('data-event-id');
    if (id && !seen.has(id)) {
      io.observe(el);
    }
  }

  function scanExisting() {
    if (!io) return;
    const els = document.querySelectorAll('[data-event-id]');
    for (const el of els) {
      observeElement(el);
    }
  }

  const mo = typeof MutationObserver !== 'undefined' && document.body
    ? new MutationObserver((mutations) => {
        if (disposed) return;
        for (const m of mutations) {
          for (const node of m.addedNodes) {
            if (node.nodeType !== 1) continue;
            if (node.hasAttribute && node.hasAttribute('data-event-id')) {
              observeElement(node);
            }
            if (node.querySelectorAll) {
              const nested = node.querySelectorAll('[data-event-id]');
              for (const child of nested) {
                observeElement(child);
              }
            }
          }
        }
      })
    : null;

  if (mo && document.body) {
    mo.observe(document.body, { childList: true, subtree: true });
  }
  scanExisting();

  return new Promise((resolve) => {
    window.__nbHomeEngagementCleanups[observerId] = () => {
      if (disposed) return;
      disposed = true;
      if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
      if (io) io.disconnect();
      if (mo) mo.disconnect();
      delete window.__nbHomeEngagementCleanups[observerId];
      resolve();
    };
  });
})();
"#;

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
    let mut refresh_trigger = use_signal(|| 0);
    let mut feed_type = use_signal(|| FeedType::Following);
    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let mut backward_cursor = use_signal(BackwardPageCursor::new);
    let mut relay_cursors = use_signal(RelayCursorSet::new);
    let mut pending_count_flush = use_signal(Vec::<EventId>::new);
    let mut count_flush_failures = use_signal(|| 0u32);
    let count_flush_nonce = use_stale_guard();
    let mut pagination_loading = use_signal(|| false);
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
    let realtime_stale = use_stale_guard();
    let mut last_loaded_trigger = use_signal(|| {
        (
            0u32,
            FeedType::Following,
            false,
            false,
            0u32,
            auth_store::get_pubkey().unwrap_or_default(),
        )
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

    // Deep link: set feed type from ?list= parameter
    use_effect({
        let list_param = list.clone();
        move || {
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
        }
    });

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
        let trig = wake_trigger;
        let bumped = wake_last_bumped;
        let streak = wake_unproductive_streak;
        let top_at_bump = wake_top_at_bump;

        let visibility_listener = {
            let fs = fs_for_wake;
            let t = trig;
            let b = bumped;
            let s = streak;
            let tb = top_at_bump;
            EventListener::new(&document, "visibilitychange", move |_| {
                if !document_is_hidden() {
                    attempt_wake_reload("visibilitychange", fs, t, b, s, tb);
                }
            })
        };
        let focus_listener = {
            let fs = fs_for_wake;
            let t = trig;
            let b = bumped;
            let s = streak;
            let tb = top_at_bump;
            EventListener::new(&window, "focus", move |_| {
                attempt_wake_reload("focus", fs, t, b, s, tb);
            })
        };
        let online_listener = {
            let fs = fs_for_wake;
            let t = trig;
            let b = bumped;
            let s = streak;
            let tb = top_at_bump;
            EventListener::new(&window, "online", move |_| {
                attempt_wake_reload("online", fs, t, b, s, tb);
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
                    attempt_wake_reload("freeze-detected-poll", fs, t, b, s, tb);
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

    // Main feed loading effect
    use_effect(move || {
        let refresh = *refresh_trigger.read();
        let wake = *wake_trigger.read();
        let current_feed_type = feed_type.read().clone();
        let auth_state = auth_store::AUTH_STATE.read();
        let is_authenticated = auth_state.is_authenticated;
        let login_method = auth_state.login_method.clone();
        drop(auth_state);
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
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
        let (
            last_refresh,
            last_feed,
            last_signer_available,
            last_relays_applied,
            last_wake,
            last_pubkey,
        ) = last_loaded_trigger.peek().clone();
        let (is_loading, has_data) = {
            let current_state = &*feed_state.peek();
            let loading = matches!(current_state, DataState::Loading);
            let data = matches!(current_state, DataState::Loaded(items) if !items.is_empty());
            (loading, data)
        };
        let feed_type_changed = current_feed_type != last_feed;
        let current_pubkey = auth_store::get_pubkey().unwrap_or_default();
        let pubkey_changed = current_pubkey != last_pubkey;
        let refresh_changed = refresh != last_refresh;
        let signer_changed = signer_available != last_signer_available;
        let readiness_changed = user_relays_applied != last_relays_applied;
        let wake_changed = wake != last_wake;
        let any_change = feed_type_changed
            || refresh_changed
            || signer_changed
            || readiness_changed
            || wake_changed
            || pubkey_changed;
        if (is_loading || has_data) && !any_change {
            log::debug!("Skipping feed re-load: no intentional change");
            return;
        }
        last_loaded_trigger.set((
            refresh,
            current_feed_type.clone(),
            signer_available,
            user_relays_applied,
            wake,
            current_pubkey,
        ));
        let token = stale.bump();
        let reload_reason = if feed_type_changed {
            "feed type change"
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
        if !has_data || feed_type_changed {
            feed_state.set(DataState::Loading);
            feed_reset_generation.bump();
        }
        oldest_timestamp.set(None);
        backward_cursor.write().reset();
        relay_cursors.write().reset();
        pending_count_flush.write().clear();
        count_flush_failures.set(0);
        has_more.set(true);
        pagination_loading.set(false);

        let _ = realtime_stale.bump();
        crate::platform::spawn::spawn_forever_catch_unwind(
            "home_live_close",
            live.take(Keep::EPOCH).close(reload_reason),
        );
        pending_posts.set(Vec::new());
        crate::hooks::use_viewport_engagement::clear_engaged();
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
            let buffer_new_items = !refresh_changed;
            let base_ctx = FeedPhaseCtx {
                feed_type,
                feed_state,
                pending_posts,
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
            };
            let pubkey_str = auth_store::get_pubkey().unwrap_or_default();
            let cached =
                read_cached_feed(&cache_key_for_feed(&current_feed_type, &pubkey_str)).await;
            if stale.is_stale(token) {
                return;
            }
            let epoch = Epoch {
                feed_type_changed,
                pubkey_changed,
                has_data,
                buffer_new_items,
            };
            let cache_top = paint_cached_feed(&current_feed_type, &base_ctx, &epoch, &cached);
            if (cache_only && waits_for_signer(&current_feed_type)) || waiting_for_relays {
                if cached.items.is_empty() {
                    log::info!(
                        "Phase 1 cache-only: no cached items for {}, waiting for {}",
                        current_feed_type.label(),
                        if waiting_for_relays {
                            "user relays"
                        } else {
                            "signer restore"
                        }
                    );
                } else {
                    log::info!(
                        "Phase 1 cache-only: showing {} cached items for {} while {} finishes",
                        cached.items.len(),
                        current_feed_type.label(),
                        if waiting_for_relays {
                            "relay setup"
                        } else {
                            "signer restore"
                        }
                    );
                }
                has_more.set(false);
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
                realtime_epoch.with_mut(|e| *e = e.wrapping_add(1));
            }
        });
    });

    // Cleanup subscriptions on feed type change
    use_effect(move || {
        let _ = feed_type.read();
        let _ = realtime_stale.bump();
        crate::platform::spawn::spawn_forever_catch_unwind(
            "home_live_close",
            live.take(Keep::NOTHING).close("feed type change"),
        );
        realtime_started.set(false);
    });

    // Real-time subscriptions
    use_effect(move || {
        let _ = *realtime_epoch.read();
        let current_feed_type = feed_type.read().clone();
        let auth_state = auth_store::AUTH_STATE.read();
        let is_authenticated = auth_state.is_authenticated;
        let login_method = auth_state.login_method.clone();
        drop(auth_state);
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();

        if !client_initialized {
            return;
        }
        let requires_signer = login_method
            .as_ref()
            .is_some_and(auth_store::LoginMethod::requires_signer);
        if is_authenticated && requires_signer && !has_signer {
            log::debug!("Waiting for signer restoration before starting realtime...");
            return;
        }
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !user_relays_applied {
            log::debug!("Waiting for user relays before starting realtime subscription");
            return;
        }
        let contacts_version = *nostr_client::CONTACTS_VERSION.read();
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
            since_timestamp,
            realtime_stale,
            rt_token,
            pending_posts,
            feed_state,
            subscription_ids,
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
        use_future(move || async move {
            loop {
                crate::platform::timer::sleep_ms(500).await;
                let events = crate::stores::ndb::drain_ndb_live_events();
                if events.is_empty() {
                    continue;
                }
                log::debug!("NDB live: {} new events", events.len());
                let rules = ftype.read().feed_rules();
                for item in events.iter().filter_map(|event| classify_event(event, rules)) {
                    buffer_new_item(item, ndb_pending, fstate);
                }
            }
        });
    }

    // Passive event-driven scroll position tracking (zero idle polling;
    // updates even when scrolling back to y == 0.0).
    let last_scroll_y: Rc<Cell<f64>> = use_hook(|| Rc::new(Cell::new(0.0)));
    let home_observer_id = use_hook(|| NEXT_HOME_OBSERVER_ID.fetch_add(1, Ordering::Relaxed));
    #[cfg(feature = "web")]
    {
        let mut scroll_listener: Signal<Option<EventListener>> = use_signal(|| None);
        let sy = Rc::clone(&last_scroll_y);
        use_effect(move || {
            if let Some(window) = web_sys::window() {
                sy.set(window.scroll_y().unwrap_or(0.0));
                let win_clone = window.clone();
                let sy_clone = Rc::clone(&sy);
                let listener = EventListener::new(&window, "scroll", move |_| {
                    sy_clone.set(win_clone.scroll_y().unwrap_or(0.0));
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
            async move {
                scroll_restore::setup_scroll_tracker().await;
                let script = HOME_SCROLL_TRACKER_JS
                    .replace("__OBSERVER_ID__", &home_observer_id.to_string());
                let mut eval = document::eval(&script);
                while let Ok(y) = eval.recv::<f64>().await {
                    sy.set(y.max(0.0));
                }
            }
        });
    }

    // Save scroll position + teardown live subscriptions & DOM observers on unmount
    let scroll_y_for_drop = Rc::clone(&last_scroll_y);
    use_drop(move || {
        #[cfg(feature = "web")]
        let scroll_y = web_sys::window()
            .and_then(|w| w.scroll_y().ok())
            .unwrap_or_else(|| scroll_y_for_drop.get());
        #[cfg(not(feature = "web"))]
        let scroll_y = scroll_y_for_drop.get();
        if scroll_y > 0.0 {
            let mut anchor = scroll_restore::HOME_SCROLL_ANCHOR.write();
            anchor.scroll_y = scroll_y;
            anchor.is_set = true;
            anchor.feed_type_label = feed_type.peek().label();
            log::debug!("Saved scroll position (sync): y={}", scroll_y);
        } else {
            let mut anchor = scroll_restore::HOME_SCROLL_ANCHOR.write();
            anchor.scroll_y = 0.0;
            anchor.is_set = false;
        }
        let id_js = serde_json::to_string(&home_observer_id).unwrap_or_else(|_| "0".to_string());
        let _ = document::eval(&format!(
            "if (window.__nbHomeEngagementCleanups && typeof window.__nbHomeEngagementCleanups[{id_js}] === 'function') {{ window.__nbHomeEngagementCleanups[{id_js}](); }} \
             if (window.__nbHomeScrollCleanups && typeof window.__nbHomeScrollCleanups[{id_js}] === 'function') {{ window.__nbHomeScrollCleanups[{id_js}](); }}"
        ));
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

    // Viewport-aware engagement via IntersectionObserver + MutationObserver
    // (zero periodic getBoundingClientRect reflow polls when idle).
    {
        use crate::hooks::use_viewport_engagement;
        let viewport_pending = pending_count_flush;
        let viewport_nonce = count_flush_nonce;
        use_future(move || async move {
            let script = HOME_ENGAGEMENT_OBSERVER_JS
                .replace("__OBSERVER_ID__", &home_observer_id.to_string());
            let mut eval = document::eval(&script);
            while let Ok(visible_ids) = eval.recv::<Vec<String>>().await {
                let unengaged: Vec<String> = {
                    let engaged = use_viewport_engagement::ENGAGED_IDS.peek();
                    visible_ids
                        .into_iter()
                        .filter(|id| !engaged.contains(id))
                        .collect()
                };
                if unengaged.is_empty() {
                    continue;
                }
                use_viewport_engagement::ENGAGED_IDS
                    .write()
                    .extend(unengaged.iter().cloned());
                log::debug!(
                    "Viewport engagement (IntersectionObserver): enqueue for {} events",
                    unengaged.len()
                );
                use_viewport_engagement::enqueue_counts_for_visible(
                    unengaged,
                    viewport_pending,
                    viewport_nonce,
                )
                .await;
            }
        });
    }

    let load_more = move || {
        trigger_home_load_more(
            feed_type,
            feed_state,
            has_more,
            oldest_timestamp,
            backward_cursor,
            relay_cursors,
            pending_count_flush,
            count_flush_nonce,
            pagination_loading,
            stale,
            feed_reset_generation,
        );
    };

    let sentinel_id = use_infinite_scroll_with_generation(
        load_more,
        has_more,
        pagination_loading,
        feed_reset_generation,
    );

    // Track `count_flush_nonce` INSIDE the effect so bumps never re-render `Home`.
    use_effect(move || {
        let nonce = count_flush_nonce.track();
        spawn_count_flush_round(
            nonce,
            count_flush_nonce,
            pending_count_flush,
            count_flush_failures,
        );
    });

    use_effect(move || {
        let optimistic = feed_cache::OPTIMISTIC_FEED_INSERTS.read().clone();
        if optimistic.is_empty() {
            return;
        }
        let drained = feed_cache::drain_optimistic_feed_items_matching(|item| {
            !matches!(item, FeedItem::OriginalPost(e) if e.kind == Kind::LongFormTextNote)
        });
        if !drained.is_empty() {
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
        let mut list = crate::feeds::list::FeedList::from_sorted_items(current);
        let (landed_items, existing_mutated) = list.insert_batch_with_mutation(pending);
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
            let pubkey_at_accept = auth_store::get_pubkey().unwrap_or_default();
            let cache_key = cache_key_for_feed(&feed_type_at_accept, &pubkey_at_accept);
            let generation_at_accept = feed_reset_generation.current();
            let store_fs = feed_state;
            let store_pending = pending_posts;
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
                let snapshot = cache_store_snapshot(store_fs, store_pending, Vec::new());
                if let Err(e) = feed_cache::store_feed_items(&cache_key, &snapshot).await {
                    log::warn!("Failed to store accepted posts to cache: {}", e);
                }
                if let Err(e) = feed_cache::run_eviction_if_needed().await {
                    log::warn!("Failed to run cache eviction: {}", e);
                }
            });
        }
        if landed_items.len() < PROGRESSIVE_MIN_BATCH {
            list.trim_oldest(crate::feeds::list::DEFAULT_FEED_CAP);
            set_loaded_with_probe(&mut feed_state, feed_reset_generation, list.into_items());
            return;
        }
        paint_items_progressively(
            &mut feed_state,
            feed_reset_generation,
            landed_items,
            accept_into_feed,
        );
    };

    let auth = auth_store::AUTH_STATE.read();
    let is_authenticated = auth.is_authenticated;
    let has_session = is_authenticated || auth.pubkey.is_some();
    let feed_loading = feed_state.read().is_loading();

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
                feed_loading,
                people_lists,
                relay_lists,
                on_refresh: move |_| refresh_and_scroll_to_top(),
            }
            if is_authenticated {
                NoteComposer { mode: NoteMode::Inline }
            }
            div {
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    ClientInitializing {}
                } else if feed_state.read().is_pending() || feed_state.read().is_loading() {
                    div { class: "divide-y divide-border",
                        for i in 0..5 {
                            NoteCardSkeleton { key: "{i}" }
                        }
                    }
                } else if let Some(err) = feed_state.read().error() {
                    div { class: "p-6 text-center",
                        div { class: "max-w-md mx-auto",
                            div { class: "text-4xl mb-2", "⚠️" }
                            p { class: "text-red-600 dark:text-red-400", "Error loading feed: {err}" }
                        }
                    }
                } else if let Some(feed_items) = feed_state.read().data() {
                    if feed_items.is_empty() {
                        div { class: "p-6 text-center text-gray-500 dark:text-gray-400",
                            div { class: "max-w-md mx-auto space-y-4",
                                div { class: "text-4xl mb-2", "📝" }
                                h3 { class: "text-lg font-semibold text-gray-700 dark:text-gray-300",
                                    "No posts yet"
                                }
                                p { class: "text-sm", "Posts from the network will appear here" }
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
                        }
                        if *has_more.read() {
                            div {
                                id: "{sentinel_id}",
                                class: "p-8 flex justify-center",
                                if *pagination_loading.read() {
                                    span { class: "flex items-center gap-2 text-muted-foreground",
                                        span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                        "Loading more..."
                                    }
                                }
                            }
                        } else {
                            div { class: "p-8 text-center text-muted-foreground",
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
            sticky_top_class: Some("top-[57px]"),
            on_show,
        }
    }
}
