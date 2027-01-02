use dioxus::prelude::*;
#[cfg(all(not(feature = "web"), not(test)))]
use dioxus::core::{use_drop, Task};
#[cfg(all(feature = "web", target_arch = "wasm32"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
#[cfg(all(not(feature = "web"), not(test)))]
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::use_stale_guard::StaleGuard;

/// Infinite scroll with list-generation tracking.
///
/// Returns a unique ID that should be assigned to a sentinel element at the
/// bottom of your scrollable content. When this element comes into view,
/// `callback` is triggered to load more content.
///
/// On web, the IntersectionObserver is bound to whichever sentinel element exists
/// when setup runs. If the consumer resets its list (unmounting the sentinel)
/// without toggling `has_more` to `false` first, the observer would keep watching
/// the detached node and infinite scroll would silently die.
///
/// Consumers pass a generation signal (`use_stale_guard()`) and bump it after
/// every write that replaces the list (initial load, feed-type switch, refresh,
/// filter change, tab switch, retry): the hook tears down the observer and
/// re-attaches it to the new sentinel once it mounts.
///
/// The web branch additionally re-triggers a load when a completed page leaves
/// the sentinel inside the root margin (short-page stall): a page of photo
/// cards on a tall viewport never produces an intersection *crossing*, so
/// without this the feed would stall until the user manually scrolls. The
/// auto-trigger is bounded to a small consecutive-load budget, and the budget
/// Sentinel root margin for infinite scroll: ~3 cards ahead so buffered
/// reveals and background prefetches complete before reaching the bottom,
/// without being so tall that it fires at `scrollY == 0` on fresh boot.
#[allow(dead_code)]
const INFINITE_SCROLL_ROOT_MARGIN_PX: f64 = 750.0;
/// Short-page settle margin: tighter than the main `IntersectionObserver`
/// margin so post-load auto-triggers only fire when the sentinel is actually
/// near or inside the visible viewport.
#[allow(dead_code)]
const SHORT_PAGE_SETTLE_MARGIN_PX: f64 = 200.0;
/// Trigger debounce interval (already serialized by caller `loading` guard).
#[allow(dead_code)]
const INFINITE_SCROLL_DEBOUNCE_MS: u64 = 250;

/// Event-driven JS `IntersectionObserver` + scoped `MutationObserver` for
/// Desktop/Android WebViews, replacing the legacy 1s `document::eval` polling
/// loop. Re-binds automatically if the sentinel mounts late or remounts on a
/// list reset, honors `document.hidden`, and registers deterministic cleanup.
#[cfg(all(not(feature = "web"), not(test)))]
const NATIVE_INFINITE_SCROLL_JS: &str = r#"
(function() {
  const sentinelId = __SENTINEL_ID__;
  const marginPx = __MARGIN_PX__;
  window.__nbInfiniteScrollCleanups = window.__nbInfiniteScrollCleanups || {};
  if (typeof window.__nbInfiniteScrollCleanups[sentinelId] === 'function') {
    window.__nbInfiniteScrollCleanups[sentinelId]();
  }
  let disposed = false;
  let observedEl = null;
  let io = null;
  let mo = null;
  let scrollFallback = null;
  let lastSent = 0;

  function fireIfVisible() {
    if (disposed || document.hidden) return;
    const now = Date.now();
    if (now - lastSent < 250) return;
    lastSent = now;
    dioxus.send(now);
  }

  function checkAndAttach() {
    if (disposed) return;
    if (observedEl && observedEl.isConnected) return;
    if (observedEl && io) {
      try { io.unobserve(observedEl); } catch (_) {}
      observedEl = null;
    }
    const el = document.getElementById(sentinelId);
    if (!el) return;
    observedEl = el;
    if (io) {
      io.observe(el);
    }
  }

  if (typeof IntersectionObserver !== 'undefined') {
    io = new IntersectionObserver((entries) => {
      if (disposed || document.hidden) return;
      for (const entry of entries) {
        if (entry.isIntersecting) {
          fireIfVisible();
          break;
        }
      }
    }, { rootMargin: marginPx + 'px' });
  } else {
    scrollFallback = () => {
      if (disposed || document.hidden) return;
      const el = document.getElementById(sentinelId);
      if (!el) return;
      const rect = el.getBoundingClientRect();
      const vh = window.innerHeight || document.documentElement?.clientHeight || 0;
      if (rect.top <= vh + marginPx) {
        fireIfVisible();
      }
    };
    window.addEventListener('scroll', scrollFallback, { passive: true });
  }

  if (typeof MutationObserver !== 'undefined' && document.body) {
    mo = new MutationObserver(() => checkAndAttach());
    mo.observe(document.body, { childList: true, subtree: true });
  }
  checkAndAttach();

  return new Promise((resolve) => {
    window.__nbInfiniteScrollCleanups[sentinelId] = () => {
      if (disposed) return;
      disposed = true;
      if (io) { try { io.disconnect(); } catch (_) {} io = null; }
      if (mo) { try { mo.disconnect(); } catch (_) {} mo = null; }
      if (scrollFallback) {
        window.removeEventListener('scroll', scrollFallback);
        scrollFallback = null;
      }
      observedEl = null;
      delete window.__nbInfiniteScrollCleanups[sentinelId];
      resolve();
    };
  });
})();
"#;

pub fn use_infinite_scroll_with_generation<F>(
    callback: F,
    has_more: Signal<bool>,
    loading: Signal<bool>,
    list_generation: StaleGuard,
) -> String
where
    F: FnMut() + 'static,
{
    use_infinite_scroll_inner(Box::new(callback), has_more, loading, None, list_generation)
}

/// Variant of [`use_infinite_scroll_with_generation`] gated on a `ready`
/// signal (e.g. Home's `!initial_epoch_loading`) so cold-boot streaming or
/// progressive first paint never triggers premature auto-loads before Page 1
/// settles.
pub fn use_infinite_scroll_gated<F>(
    callback: F,
    has_more: Signal<bool>,
    loading: Signal<bool>,
    ready: Signal<bool>,
    list_generation: StaleGuard,
) -> String
where
    F: FnMut() + 'static,
{
    use_infinite_scroll_inner(
        Box::new(callback),
        has_more,
        loading,
        Some(ready),
        list_generation,
    )
}

#[inline(never)]
fn use_infinite_scroll_inner(
    callback: Box<dyn FnMut()>,
    has_more: Signal<bool>,
    loading: Signal<bool>,
    ready: Option<Signal<bool>>,
    #[allow(unused_variables)] list_generation: StaleGuard,
) -> String {
    let sentinel_id = use_hook(|| format!("scroll-sentinel-{}", uuid::Uuid::new_v4()));
    #[allow(unused_variables)]
    let last_check = use_signal(|| 0u64);
    let trigger = use_signal(|| 0u64);
    let cb = use_hook(|| Rc::new(RefCell::new(Box::new(|| {}) as Box<dyn FnMut()>)));
    if let Ok(mut slot) = cb.try_borrow_mut() {
        *slot = callback;
    }
    #[allow(unused_variables)]
    let id_for_effect = sentinel_id.clone();
    #[allow(unused_variables)]
    let id_for_settle = sentinel_id.clone();
    use_effect(move || {
        let trigger_value = *trigger.read();
        log::debug!(
            "[InfiniteScroll] Trigger effect running - trigger value: {}",
            trigger_value
        );
        if trigger_value == 0 {
            log::debug!("[InfiniteScroll] Skipping first render (trigger is 0)");
            return;
        }
        let is_loading = *loading.peek();
        let has_more_items = *has_more.peek();
        let is_ready = ready.map(|r| *r.peek()).unwrap_or(true);
        log::debug!(
            "[InfiniteScroll] Guard check - is_loading: {}, has_more: {}, ready: {}",
            is_loading,
            has_more_items,
            is_ready
        );
        if is_loading || !has_more_items || !is_ready {
            log::debug!("[InfiniteScroll] Trigger ignored by guard");
            return;
        }
        log::debug!("[InfiniteScroll] Trigger passed guards - calling callback");
        if let Ok(mut callback) = cb.try_borrow_mut() {
            log::debug!("[InfiniteScroll] Executing callback now");
            // Detach the callback from this effect's reactive context: any
            // signal the callback reads must not subscribe THIS effect (a
            // read of a signal the callback also writes is a feedback loop —
            // the marketplace browse rendered its entire catalog in one
            // burst before this guard). The throwaway context collects any
            // such reads and unsubscribes them on drop.
            let (detached, _rx) = dioxus::core::ReactiveContext::new();
            detached.run_in(&mut *callback);
        } else {
            log::warn!("[InfiniteScroll] Callback already executing, skipping this trigger");
        }
    });
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        let observer_handles = use_hook(|| {
            Rc::new(RefCell::new(
                None::<(
                    web_sys::IntersectionObserver,
                    wasm_bindgen::closure::Closure<dyn FnMut(js_sys::Array)>,
                )>,
            ))
        });
        let setup_task =
            use_hook(|| Rc::new(RefCell::new(None::<dioxus::core::Task>)));
        let handles_for_drop = observer_handles.clone();
        let task_for_drop = setup_task.clone();
        let mut observer_setup_done = use_signal(|| false);
        let setup_last_generation = use_hook(|| Rc::new(Cell::new(0u64)));
        use_effect(move || {
            use wasm_bindgen::prelude::*;
            use wasm_bindgen::JsCast;
            let has_more_value = *has_more.read();
            let is_ready = ready.map(|r| *r.read()).unwrap_or(true);
            let active = has_more_value && is_ready;
            let generation = list_generation.track();
            let generation_changed = generation != setup_last_generation.get();
            setup_last_generation.set(generation);
            if generation_changed && active && *observer_setup_done.peek() {
                log::debug!(
                    "[InfiniteScroll] List generation bumped to {}, re-attaching observer",
                    generation
                );
                if let Some(task) = setup_task.borrow_mut().take() {
                    task.cancel();
                }
                if let Some((observer, _)) = observer_handles.borrow_mut().take() {
                    observer.disconnect();
                    log::debug!("[InfiniteScroll] Disconnected observer for re-attach");
                }
                observer_setup_done.set(false);
            }
            if !active {
                log::debug!("[InfiniteScroll] Inactive (has_more={}, ready={}), skipping observer setup", has_more_value, is_ready);
                if let Some(task) = setup_task.borrow_mut().take() {
                    task.cancel();
                }
                if let Some((observer, _)) = observer_handles.borrow_mut().take() {
                    observer.disconnect();
                    log::debug!("[InfiniteScroll] Disconnected existing observer");
                }
                observer_setup_done.set(false);
                return;
            }
            if *observer_setup_done.peek() {
                log::debug!("[InfiniteScroll] Observer already set up, skipping");
                return;
            }
            observer_setup_done.set(true);
            log::debug!("[InfiniteScroll] Setting up IntersectionObserver (has_more became true)");
            let id = id_for_effect.clone();
            let mut trigger_clone = trigger;
            let observer_handles_clone = observer_handles.clone();
            let mut last_check_for_callback = last_check;
            let mut observer_setup_done_for_reset = observer_setup_done;
            let setup_task_for_spawn = setup_task.clone();
            let task = spawn(async move {
                log::debug!("[InfiniteScroll] Async task started");
                let window = match web_sys::window() {
                    Some(w) => w,
                    None => {
                        log::error!("[InfiniteScroll] Failed to get window");
                        observer_setup_done_for_reset.set(false);
                        return;
                    }
                };
                let document = match window.document() {
                    Some(d) => d,
                    None => {
                        log::error!("[InfiniteScroll] Failed to get document");
                        observer_setup_done_for_reset.set(false);
                        return;
                    }
                };
                let mut element = None;
                for attempt in 1..=60 {
                    let delay = (attempt * 100).min(1000);
                    crate::platform::timer::sleep_ms(delay).await;
                    if let Some(el) = document.get_element_by_id(&id) {
                        log::debug!(
                            "[InfiniteScroll] Found sentinel element on attempt {}",
                            attempt
                        );
                        element = Some(el);
                        break;
                    }
                    log::debug!(
                        "[InfiniteScroll] Sentinel not found on attempt {}, retrying...",
                        attempt
                    );
                }
                let element = match element {
                    Some(e) => e,
                    None => {
                        log::warn!(
                            "[InfiniteScroll] Sentinel element never found after 60 attempts: {}",
                            id
                        );
                        observer_setup_done_for_reset.set(false);
                        return;
                    }
                };
                let callback = Closure::wrap(Box::new(move |entries: js_sys::Array| {
                    log::debug!(
                        "[InfiniteScroll] IntersectionObserver callback fired, checking {} entries",
                        entries.length()
                    );
                    for i in 0..entries.length() {
                        if let Ok(entry) = entries
                            .get(i)
                            .dyn_into::<web_sys::IntersectionObserverEntry>()
                        {
                            let is_intersecting = entry.is_intersecting();
                            log::debug!(
                                "[InfiniteScroll] Entry {} intersecting: {}",
                                i,
                                is_intersecting
                            );
                            if is_intersecting {
                                let now = crate::platform::timestamp::now_millis();
                                let last = *last_check_for_callback.peek();
                                let diff = now.saturating_sub(last);
                                log::debug!(
                                    "[InfiniteScroll] Debounce check - now: {}, last: {}, diff: {}",
                                    now,
                                    last,
                                    diff
                                );
                                if diff > INFINITE_SCROLL_DEBOUNCE_MS {
                                    last_check_for_callback.set(now);
                                    trigger_clone.set(now);
                                    log::debug!("[InfiniteScroll] Triggered load more");
                                } else {
                                    log::debug!(
                                            "[InfiniteScroll] Debounce blocked - too soon after last trigger"
                                        );
                                }
                                break;
                            }
                        }
                    }
                }) as Box<dyn FnMut(js_sys::Array)>);
                log::debug!(
                    "[InfiniteScroll] Creating IntersectionObserver with {}px root margin",
                    INFINITE_SCROLL_ROOT_MARGIN_PX
                );
                let options = web_sys::IntersectionObserverInit::new();
                options.set_root_margin(&format!("{:.0}px", INFINITE_SCROLL_ROOT_MARGIN_PX));
                let observer = match web_sys::IntersectionObserver::new_with_options(
                    callback.as_ref().unchecked_ref(),
                    &options,
                ) {
                    Ok(obs) => {
                        log::debug!("[InfiniteScroll] IntersectionObserver created successfully");
                        obs
                    }
                    Err(e) => {
                        log::error!(
                            "[InfiniteScroll] Failed to create IntersectionObserver: {:?}",
                            e
                        );
                        observer_setup_done_for_reset.set(false);
                        return;
                    }
                };
                observer.observe(&element);
                log::debug!(
                    "[InfiniteScroll] IntersectionObserver now watching sentinel element - setup complete"
                );
                *observer_handles_clone.borrow_mut() = Some((observer, callback));
            });
            *setup_task_for_spawn.borrow_mut() = Some(task);
        });
        // Short-page re-trigger (web): IntersectionObserver only fires on margin
        // *crossings*, so a loaded page that never pushes the sentinel out of the
        // root margin would stall the feed. After each completed load (loading
        // true -> false), re-check the sentinel position and trigger another
        // load while it remains inside the margin, bounded by AUTO_LOAD_BUDGET
        // consecutive auto-loads. The budget resets whenever a load pushes the
        // sentinel out of the margin (normal scrolling resumed) or the list
        // generation changes (feed reset).
        const AUTO_LOAD_BUDGET: u32 = 3;
        let prev_loading = use_hook(|| Rc::new(Cell::new(None::<bool>)));
        let settle_last_generation = use_hook(|| Rc::new(Cell::new(0u64)));
        let settle_task = use_hook(|| Rc::new(RefCell::new(None::<dioxus::core::Task>)));
        let settle_task_for_drop = settle_task.clone();
        let mut auto_load_budget = use_signal(|| AUTO_LOAD_BUDGET);
        use_effect(move || {
            let is_loading = *loading.read();
            let has_more_items = *has_more.read();
            let is_ready = ready.map(|r| *r.read()).unwrap_or(true);
            let generation = list_generation.track();
            if generation != settle_last_generation.get() {
                settle_last_generation.set(generation);
                auto_load_budget.set(AUTO_LOAD_BUDGET);
            }
            let previous = prev_loading.replace(Some(is_loading));
            if is_loading || previous != Some(true) {
                return;
            }
            if !has_more_items || !is_ready {
                return;
            }
            if let Some(task) = settle_task.borrow_mut().take() {
                task.cancel();
            }
            let id = id_for_settle.clone();
            let mut trigger_clone = trigger;
            let mut last_check_clone = last_check;
            let mut budget_signal = auto_load_budget;
            let task = spawn(async move {
                // Let the DOM settle after the append before measuring.
                crate::platform::timer::sleep_ms(150).await;
                if *budget_signal.peek() == 0 {
                    return;
                }
                let window = match web_sys::window() {
                    Some(w) => w,
                    None => return,
                };
                let document = match window.document() {
                    Some(d) => d,
                    None => return,
                };
                let element = match document.get_element_by_id(&id) {
                    Some(el) => el,
                    None => return,
                };
                let rect = element.get_bounding_client_rect();
                let viewport_height = window
                    .inner_height()
                    .ok()
                    .and_then(|h| h.as_f64())
                    .unwrap_or(0.0);
                let scroll_y = window.scroll_y().unwrap_or(0.0);
                // Only auto-trigger when the user has already scrolled OR the
                // rendered content is genuinely shorter than one viewport,
                // using the tighter settle margin so fresh boot never cascades.
                let still_short = (scroll_y > 0.0
                    && rect.top() <= viewport_height + SHORT_PAGE_SETTLE_MARGIN_PX)
                    || rect.top() <= viewport_height;
                if still_short {
                    budget_signal -= 1;
                    let now = crate::platform::timestamp::now_millis();
                    last_check_clone.set(now);
                    trigger_clone.set(now);
                    log::debug!(
                        "[InfiniteScroll] Post-append auto-trigger (sentinel still in settle margin)"
                    );
                } else {
                    budget_signal.set(AUTO_LOAD_BUDGET);
                }
            });
            *settle_task.borrow_mut() = Some(task);
        });
        use_drop(move || {
            if let Some(task) = task_for_drop.borrow_mut().take() {
                task.cancel();
            }
            if let Some(task) = settle_task_for_drop.borrow_mut().take() {
                task.cancel();
            }
            if let Some((observer, _closure)) = handles_for_drop.borrow_mut().take() {
                observer.disconnect();
            }
        });
    }
    // Non-web renderers (mobile WebView + desktop wry): event-driven JS
    // IntersectionObserver + MutationObserver (replacing the 1s polling loop)
    // with deterministic cleanup on unmount / generation change.
    // Skipped under `#[cfg(test)]` where no webview exists.
    #[cfg(all(not(feature = "web"), not(test)))]
    {
        let observer_generation = use_stale_guard();
        let mut observer_task: Signal<Option<Task>> = use_signal(|| None);
        let id_for_drop = sentinel_id.clone();

        use_effect(move || {
            let has_more_value = *has_more.read();
            let is_ready = ready.map(|r| *r.read()).unwrap_or(true);
            let active = has_more_value && is_ready;
            let _list_gen = list_generation.track();

            observer_generation.bump();
            if let Some(task) = observer_task.write().take() {
                task.cancel();
            }
            let id_js = serde_json::to_string(&id_for_effect).unwrap_or_else(|_| "\"\"".to_string());
            let _ = document::eval(&format!(
                "if (window.__nbInfiniteScrollCleanups && typeof window.__nbInfiniteScrollCleanups[{id_js}] === 'function') {{ window.__nbInfiniteScrollCleanups[{id_js}](); }}"
            ));

            if !active {
                log::debug!("[InfiniteScroll] Inactive (has_more={}, ready={}), observer detached", has_more_value, is_ready);
                return;
            }

            let generation = observer_generation.current();
            let id = id_for_effect.clone();
            let mut trigger_clone = trigger;
            let mut last_check_for_io = last_check;
            let observer_generation_for_task = observer_generation;

            let task = spawn(async move {
                let id_json = serde_json::to_string(&id).unwrap_or_else(|_| "\"\"".to_string());
                let script = NATIVE_INFINITE_SCROLL_JS
                    .replace("__SENTINEL_ID__", &id_json)
                    .replace(
                        "__MARGIN_PX__",
                        &(INFINITE_SCROLL_ROOT_MARGIN_PX as u64).to_string(),
                    );
                let mut eval = document::eval(&script);
                while let Ok(_ts) = eval.recv::<f64>().await {
                    if observer_generation_for_task.current() != generation {
                        break;
                    }
                    let now = crate::platform::timestamp::now_millis();
                    let last = *last_check_for_io.peek();
                    if now.saturating_sub(last) > INFINITE_SCROLL_DEBOUNCE_MS {
                        last_check_for_io.set(now);
                        trigger_clone.set(now);
                        log::debug!("[InfiniteScroll] Native IntersectionObserver triggered load more");
                    }
                }
            });

            observer_task.set(Some(task));
        });

        use_drop(move || {
            observer_generation.bump();
            if let Ok(mut guard) = observer_task.try_write()
                && let Some(task) = guard.take()
            {
                task.cancel();
            }
            let id_js = serde_json::to_string(&id_for_drop).unwrap_or_else(|_| "\"\"".to_string());
            let _ = document::eval(&format!(
                "if (window.__nbInfiniteScrollCleanups && typeof window.__nbInfiniteScrollCleanups[{id_js}] === 'function') {{ window.__nbInfiniteScrollCleanups[{id_js}](); }}"
            ));
        });
    }
    sentinel_id
}
