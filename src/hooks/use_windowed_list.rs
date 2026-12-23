//! Cross-platform measured-height sliding DOM windowing hook for long
//! variable-height lists (`use_windowed_list` / `use_windowed_list_anchored` /
//! `use_windowed_list_scoped`) plus bottom-anchored tail window math for chat
//! views (`compute_chat_tail_window`).
//!
//! Keeps live mounted DOM nodes bounded (`<= max_rendered`, default 100) on
//! deep-scrolled feeds across Web (WASM), Desktop, and Android WebView while
//! staying completely transparent (zero spacers, full slice `0..total`) for
//! normal lists below `activation_threshold` (120).
//!
//! Per-index measured DOM heights are accumulated into a prefix-sum offset
//! table so variable-height items (short text notes vs tall media/article
//! cards) produce accurate scroll-to-index binary search and spacer heights
//! without scroll drift.

use dioxus::prelude::*;
use lru::LruCache;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::rc::Rc;

/// Configuration for a sliding top-down list window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowConfig {
    /// Lists at or below this length render directly without spacers.
    pub activation_threshold: usize,
    /// Maximum number of cards kept mounted simultaneously once active.
    pub max_rendered: usize,
    /// Extra cards rendered above/below the estimated viewport center.
    pub overscan: usize,
    /// Fallback average card height in CSS pixels before DOM heights are measured.
    pub estimated_item_height_px: f64,
    /// Minimum index delta before shifting the window (prevents micro-scroll thrash).
    pub hysteresis_items: usize,
}

impl WindowConfig {
    /// Standard timeline feed (Home, Profile posts/replies/likes).
    pub const FEED: Self = Self {
        activation_threshold: 120,
        max_rendered: 100,
        overscan: 20,
        estimated_item_height_px: 280.0,
        hysteresis_items: 12,
    };

    /// Denser rows (Notifications).
    pub const COMPACT: Self = Self {
        activation_threshold: 120,
        max_rendered: 100,
        overscan: 20,
        estimated_item_height_px: 140.0,
        hysteresis_items: 15,
    };

    /// Visual journal photo feed (tall full-bleed moment cards).
    pub const PHOTOS: Self = Self {
        activation_threshold: 40,
        max_rendered: 30,
        overscan: 6,
        estimated_item_height_px: 680.0,
        hysteresis_items: 4,
    };
}

/// Computed render slice and spacer heights for a windowed list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowSlice {
    pub start: usize,
    pub end: usize,
    pub top_spacer_px: f64,
    pub bottom_spacer_px: f64,
}

impl WindowSlice {
    pub fn range(&self) -> Range<usize> {
        self.start..self.end
    }

    #[cfg(test)]
    pub fn is_windowed(&self, total: usize) -> bool {
        self.start > 0 || self.end < total
    }
}

/// Pure sliding-window calculation assuming uniform `cfg.estimated_item_height_px`.
#[allow(dead_code)]
pub fn compute_scroll_window(
    total_items: usize,
    scroll_y_px: f64,
    viewport_height_px: f64,
    prev_start: usize,
    cfg: WindowConfig,
) -> WindowSlice {
    let empty = HashMap::new();
    compute_scroll_window_with_heights(
        total_items,
        scroll_y_px,
        viewport_height_px,
        prev_start,
        cfg,
        &empty,
    )
}

/// Trait abstracting per-index height lookups so both `HashMap<usize, f64>`
/// (pure tests) and bounded `LruCache<usize, f64>` (runtime) share the exact
/// same prefix-sum window calculator.
pub trait HeightTable {
    fn height_at(&self, index: usize) -> Option<f64>;
}

impl HeightTable for HashMap<usize, f64> {
    fn height_at(&self, index: usize) -> Option<f64> {
        self.get(&index).copied()
    }
}

impl HeightTable for LruCache<usize, f64> {
    fn height_at(&self, index: usize) -> Option<f64> {
        self.peek(&index).copied()
    }
}

/// Prefix-sum sliding-window calculation using per-index measured item heights
/// (falling back to `cfg.estimated_item_height_px` for unmeasured indices).
pub fn compute_scroll_window_with_heights<H: HeightTable>(
    total_items: usize,
    scroll_y_px: f64,
    viewport_height_px: f64,
    prev_start: usize,
    cfg: WindowConfig,
    measured_heights: &H,
) -> WindowSlice {
    if total_items == 0 {
        return WindowSlice {
            start: 0,
            end: 0,
            top_spacer_px: 0.0,
            bottom_spacer_px: 0.0,
        };
    }
    if total_items <= cfg.activation_threshold {
        return WindowSlice {
            start: 0,
            end: total_items,
            top_spacer_px: 0.0,
            bottom_spacer_px: 0.0,
        };
    }

    let fallback_h = cfg.estimated_item_height_px.max(1.0);
    let safe_scroll = scroll_y_px.max(0.0);
    let safe_vh = viewport_height_px.max(fallback_h);

    let mut offsets = Vec::with_capacity(total_items + 1);
    offsets.push(0.0_f64);
    let mut running = 0.0_f64;
    for i in 0..total_items {
        let h = measured_heights
            .height_at(i)
            .filter(|h| h.is_finite() && *h >= 1.0)
            .unwrap_or(fallback_h);
        running += h;
        offsets.push(running);
    }

    // Binary search for the first item whose bottom edge exceeds `safe_scroll`.
    let first_visible = offsets
        .partition_point(|&top| top <= safe_scroll)
        .saturating_sub(1)
        .min(total_items - 1);
    let last_visible = offsets
        .partition_point(|&top| top < safe_scroll + safe_vh)
        .min(total_items);
    let visible_count = last_visible.saturating_sub(first_visible).max(1);
    let window_len = cfg
        .max_rendered
        .max(visible_count.saturating_add(1))
        .min(total_items);
    let max_start = total_items.saturating_sub(window_len);

    let desired_start = first_visible.saturating_sub(cfg.overscan).min(max_start);
    let clamped_prev = prev_start.min(max_start);

    // Apply hysteresis unless at the top or bottom boundary so tiny scroll
    // deltas never churn mounted components.
    let start = if desired_start == 0
        || desired_start == max_start
        || desired_start.abs_diff(clamped_prev) >= cfg.hysteresis_items
    {
        desired_start
    } else {
        clamped_prev
    };
    let end = (start + window_len).min(total_items);

    WindowSlice {
        start,
        end,
        top_spacer_px: offsets[start].round(),
        bottom_spacer_px: (offsets[total_items] - offsets[end]).max(0.0).round(),
    }
}

/// Adjust a window start index after `prepended` items are inserted at index 0
/// so the user's current viewport items remain anchored without jumping.
pub fn adjust_start_on_prepend(prev_start: usize, prepended: usize, new_total: usize) -> usize {
    if prev_start == 0 {
        0
    } else {
        prev_start.saturating_add(prepended).min(new_total)
    }
}

const MAX_MEASURED_HEIGHT_KEYS: usize = 2_048;

fn new_height_lru() -> LruCache<usize, f64> {
    LruCache::new(NonZeroUsize::new(MAX_MEASURED_HEIGHT_KEYS).expect("non-zero LRU capacity"))
}

fn insert_measured_height_lru(cache: &mut LruCache<usize, f64>, index: usize, height: f64) {
    if !(32.0..=4000.0).contains(&height) {
        return;
    }
    cache.put(index, height);
}

#[cfg(feature = "web")]
fn average_measured_height(cache: &LruCache<usize, f64>, fallback: f64) -> f64 {
    if cache.len() < 4 {
        return fallback;
    }
    let sum: f64 = cache.iter().map(|(_, &h)| h).sum();
    (sum / cache.len() as f64).clamp(60.0, 1200.0)
}

fn shift_measured_heights_lru_on_prepend(
    heights: &mut LruCache<usize, f64>,
    prepended: usize,
    new_total: usize,
) {
    if heights.is_empty() || prepended == 0 {
        return;
    }
    let entries: Vec<(usize, f64)> = heights
        .iter()
        .filter_map(|(&idx, &h)| {
            let next = idx.checked_add(prepended)?;
            (next < new_total).then_some((next, h))
        })
        .collect();
    heights.clear();
    for (idx, h) in entries {
        heights.put(idx, h);
    }
}

/// Shift cached per-index measured heights forward after `prepended` items are
/// inserted at index 0, pruning entries beyond `new_total`.
#[allow(dead_code)]
pub fn shift_measured_heights_on_prepend(
    heights: &mut HashMap<usize, f64>,
    prepended: usize,
    new_total: usize,
) {
    if heights.is_empty() || prepended == 0 {
        return;
    }
    let shifted: HashMap<usize, f64> = heights
        .drain()
        .filter_map(|(idx, h)| {
            let next = idx.checked_add(prepended)?;
            (next < new_total).then_some((next, h))
        })
        .collect();
    *heights = shifted;
}

/// Classify a head-key / total-length transition so both growing prepends AND
/// capped-list head shifts (e.g. feed capped at `DEFAULT_FEED_CAP`) are handled
/// cleanly without pinning stale index heights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListHeadTransition {
    Unchanged,
    /// Items appended or list shrunk cleanly.
    ResetHeights,
    /// `n` items prepended at index 0 while list grew.
    Prepended(usize),
    /// Head item changed while total stayed capped at the same length.
    CappedHeadShifted,
    /// Normal append at tail (heights remain valid).
    Appended,
}

pub fn classify_head_transition(
    prev_total: usize,
    prev_head: Option<&str>,
    next_total: usize,
    next_head: Option<&str>,
) -> ListHeadTransition {
    if prev_total == next_total && prev_head == next_head {
        return ListHeadTransition::Unchanged;
    }
    if next_total < prev_total {
        return ListHeadTransition::ResetHeights;
    }
    let head_changed = prev_head.is_some() && next_head.is_some() && prev_head != next_head;
    if head_changed {
        if next_total > prev_total {
            ListHeadTransition::Prepended(next_total - prev_total)
        } else {
            ListHeadTransition::CappedHeadShifted
        }
    } else {
        ListHeadTransition::Appended
    }
}

/// Bottom-anchored chat slice: returns `(visible_range, hidden_earlier_count)`
/// keeping the most recent `visible_limit` messages mounted by default.
pub fn compute_chat_tail_window(total: usize, visible_limit: usize) -> (Range<usize>, usize) {
    if total <= visible_limit {
        (0..total, 0)
    } else {
        let start = total - visible_limit;
        (start..total, start)
    }
}

#[cfg(feature = "web")]
fn read_scroll_position_web(
    window: &web_sys::Window,
    container_id: Option<&str>,
    fallback: f64,
    measured_heights: &Rc<RefCell<LruCache<usize, f64>>>,
) -> (f64, f64, f64) {
    let raw_y = window.scroll_y().unwrap_or(0.0).max(0.0);
    let vh = window
        .inner_height()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(900.0)
        .max(100.0);
    let local_y = if let Some(cid) = container_id
        && let Some(doc) = window.document()
        && let Some(container) = doc.get_element_by_id(cid)
    {
        let container_top = container.get_bounding_client_rect().top() + raw_y;
        (raw_y - container_top).max(0.0)
    } else {
        raw_y
    };
    let avg = average_measured_height(&measured_heights.borrow(), fallback);
    (local_y, vh, avg)
}

#[cfg(feature = "web")]
fn observe_mounted_items_web(
    observer: &crate::platform::dom::ElementResizeObserver,
    container_id: Option<&str>,
) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let scoped_container = container_id.and_then(|id| doc.get_element_by_id(id));
    let nodes_result = if let Some(ref container) = scoped_container {
        container.query_selector_all(".nb-virtual-item")
    } else {
        doc.query_selector_all(".nb-virtual-item")
    };
    let Ok(nodes) = nodes_result else {
        return;
    };
    observer.disconnect();
    let len = nodes.length().min(140);
    for i in 0..len {
        if let Some(el) = nodes
            .item(i)
            .and_then(|n| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(n).ok())
        {
            observer.observe(&el);
        }
    }
}

#[cfg(not(feature = "web"))]
#[derive(serde::Deserialize)]
struct NativeWindowMetrics {
    y: f64,
    vh: f64,
    avg: f64,
    #[serde(default)]
    items: Vec<(usize, f64)>,
}

#[cfg(not(feature = "web"))]
static NEXT_NATIVE_SCROLL_OBSERVER_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[cfg(not(feature = "web"))]
const NATIVE_SCROLL_OBSERVER_JS: &str = r#"
(function() {
  const observerId = __OBSERVER_ID__;
  const containerId = __CONTAINER_ID__;
  window.__nbScrollObservers = window.__nbScrollObservers || {};
  window.__nbScrollObserverResets = window.__nbScrollObserverResets || {};
  if (typeof window.__nbScrollObservers[observerId] === 'function') {
    window.__nbScrollObservers[observerId]();
  }
  let lastY = -1;
  let lastVh = 900;
  let rafPending = false;
  let disposed = false;
  const pendingHeights = new Map();
  let sumH = 0, countH = 0;
  const seenHeights = new Map();
  const observedEls = new WeakSet();
  function recordElHeight(el, h) {
    if (!(h >= 32 && h <= 4000)) return;
    const rawIdx = el.getAttribute('data-virtual-index');
    if (rawIdx === null) return;
    const idx = parseInt(rawIdx, 10);
    if (!Number.isInteger(idx) || idx < 0) return;
    const prev = seenHeights.get(idx);
    if (prev !== undefined) {
      if (Math.abs(prev - h) < 1) return;
      sumH -= prev;
    } else {
      countH++;
    }
    seenHeights.set(idx, h);
    sumH += h;
    pendingHeights.set(idx, h);
  }
  let ro = null;
  let mo = null;
  function attachItems() {
    if (!ro) return;
    const root = containerId ? document.getElementById(containerId) : document;
    if (!root) return;
    const els = root.querySelectorAll('.nb-virtual-item');
    const n = Math.min(els.length, 140);
    for (let i = 0; i < n; i++) {
      if (!observedEls.has(els[i])) {
        observedEls.add(els[i]);
        ro.observe(els[i]);
      }
    }
  }
  if (typeof ResizeObserver !== 'undefined') {
    ro = new ResizeObserver((entries) => {
      if (disposed) return;
      for (const entry of entries) {
        recordElHeight(entry.target, entry.contentRect.height);
      }
    });
    attachItems();
  }
  if (typeof MutationObserver !== 'undefined') {
    const target = (containerId && document.getElementById(containerId)) || document.body;
    if (target) {
      mo = new MutationObserver(() => {
        if (!disposed) attachItems();
      });
      mo.observe(target, { childList: true, subtree: true });
    }
  }
  function emit(force) {
    rafPending = false;
    if (disposed) return;
    const rawY = Math.max(0, window.scrollY || 0);
    const vh = Math.max(100, window.innerHeight || 900);
    const container = containerId ? document.getElementById(containerId) : null;
    const localY = container
      ? Math.max(0, rawY - (container.getBoundingClientRect().top + rawY))
      : rawY;
    const avg = countH >= 4 ? Math.max(60, Math.min(1200, sumH / countH)) : __FALLBACK_H__;
    if (force || Math.abs(localY - lastY) >= avg * 0.5 || (localY <= 1 && lastY > 1) || Math.abs(vh - lastVh) >= 64) {
      lastY = localY;
      lastVh = vh;
      const items = Array.from(pendingHeights.entries());
      pendingHeights.clear();
      dioxus.send({ y: localY, vh: vh, avg: avg, items: items });
    }
  }
  function onEvent() {
    if (disposed) return;
    if (!rafPending) {
      rafPending = true;
      requestAnimationFrame(() => emit(false));
    }
  }
  window.addEventListener('scroll', onEvent, { passive: true });
  window.addEventListener('resize', onEvent, { passive: true });
  window.__nbScrollObserverResets[observerId] = () => {
    if (disposed) return;
    seenHeights.clear();
    pendingHeights.clear();
    sumH = 0;
    countH = 0;
    lastY = -1;
    attachItems();
    emit(true);
  };
  emit(true);
  return new Promise((resolve) => {
    window.__nbScrollObservers[observerId] = () => {
      if (disposed) return;
      disposed = true;
      window.removeEventListener('scroll', onEvent);
      window.removeEventListener('resize', onEvent);
      if (ro) ro.disconnect();
      if (mo) mo.disconnect();
      delete window.__nbScrollObservers[observerId];
      delete window.__nbScrollObserverResets[observerId];
      resolve();
    };
  });
})();
"#;

/// Reactive sliding-window hook bound to window scroll position across Web,
/// Desktop, and Android WebView, using per-index measured card heights once mounted.
#[allow(dead_code)]
pub fn use_windowed_list(total_items: usize, cfg: WindowConfig) -> WindowSlice {
    use_windowed_list_scoped(total_items, None, None, cfg)
}

/// Like [`use_windowed_list`], and additionally preserves the user's scroll
/// anchor via [`adjust_start_on_prepend`] whenever new items are prepended at
/// index 0 while the user is scrolled past the top of the feed.
#[allow(dead_code)]
pub fn use_windowed_list_anchored(
    total_items: usize,
    head_item_key: Option<String>,
    cfg: WindowConfig,
) -> WindowSlice {
    use_windowed_list_scoped(total_items, head_item_key, None, cfg)
}

/// Scoped sliding-window hook: restricts `.nb-virtual-item` DOM measurement to
/// the element with `container_id` (falling back to `document` when `None`),
/// adjusts scroll offset relative to the container's document top, and feeds
/// per-index measured heights (`data-virtual-index`) into prefix-sum spacers.
pub fn use_windowed_list_scoped(
    total_items: usize,
    head_item_key: Option<String>,
    container_id: Option<String>,
    cfg: WindowConfig,
) -> WindowSlice {
    // `(scroll_y_px, viewport_height_px, measured_avg_item_height_px)`
    let mut scroll_state = use_signal(|| (0.0_f64, 900.0_f64, cfg.estimated_item_height_px));
    // Bumped on meaningful ResizeObserver height updates (web) or resets so
    // `slice_memo` recomputes spacers cleanly without polling.
    let heights_guard = crate::hooks::use_stale_guard();
    // Plain non-reactive interior state so render NEVER calls `.set()` on any signal.
    let last_start: Rc<Cell<usize>> = use_hook(|| Rc::new(Cell::new(0usize)));
    let prev_head: Rc<RefCell<(usize, Option<String>)>> =
        use_hook(|| Rc::new(RefCell::new((total_items, head_item_key.clone()))));
    let measured_heights: Rc<RefCell<LruCache<usize, f64>>> =
        use_hook(|| Rc::new(RefCell::new(new_height_lru())));
    let needs_window = total_items > cfg.activation_threshold;
    #[cfg(not(feature = "web"))]
    let native_observer_id = use_hook(|| {
        NEXT_NATIVE_SCROLL_OBSERVER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    });

    #[cfg(feature = "web")]
    let mut window_listeners: Signal<
        Option<(
            crate::platform::dom::EventListener,
            crate::platform::dom::EventListener,
        )>,
    > = use_signal(|| None);
    #[cfg(feature = "web")]
    let resize_observer: Rc<RefCell<Option<crate::platform::dom::ElementResizeObserver>>> =
        use_hook(|| Rc::new(RefCell::new(None)));

    #[cfg(feature = "web")]
    {
        let heights_for_effect = Rc::clone(&measured_heights);
        let ro_for_effect = Rc::clone(&resize_observer);
        let raf_id: Rc<Cell<Option<i32>>> = use_hook(|| Rc::new(Cell::new(None)));
        let mounted: Rc<Cell<bool>> = use_hook(|| Rc::new(Cell::new(true)));
        let raf_for_effect = Rc::clone(&raf_id);
        let mounted_for_effect = Rc::clone(&mounted);
        let cid_for_effect = container_id.clone();
        use_effect(use_reactive(&needs_window, move |active: bool| {
            if !active {
                if window_listeners.peek().is_some() {
                    window_listeners.set(None);
                }
                *ro_for_effect.borrow_mut() = None;
                return;
            }
            let Some(window) = web_sys::window() else {
                return;
            };
            let fallback_h = cfg.estimated_item_height_px;
            scroll_state.set(read_scroll_position_web(
                &window,
                cid_for_effect.as_deref(),
                fallback_h,
                &heights_for_effect,
            ));
            // Attach event-driven ResizeObserver (zero per-scroll getBoundingClientRect sweeps).
            let heights_for_ro = Rc::clone(&heights_for_effect);
            let mounted_for_ro = Rc::clone(&mounted_for_effect);
            if let Ok(observer) =
                crate::platform::dom::ElementResizeObserver::new(move |el, height| {
                    if !mounted_for_ro.get() {
                        return;
                    }
                    if let Some(idx) = el
                        .get_attribute("data-virtual-index")
                        .and_then(|v| v.parse::<usize>().ok())
                    {
                        let changed_significantly = {
                            let mut cache = heights_for_ro.borrow_mut();
                            let prev = cache.peek(&idx).copied();
                            insert_measured_height_lru(&mut cache, idx, height);
                            prev.is_none_or(|p| (p - height).abs() >= 4.0)
                        };
                        if changed_significantly {
                            let _ = heights_guard.try_bump();
                        }
                    }
                })
            {
                observe_mounted_items_web(&observer, cid_for_effect.as_deref());
                *ro_for_effect.borrow_mut() = Some(observer);
            }
            let raf_pending = Rc::new(Cell::new(false));
            let make_handler = || {
                let win_clone = window.clone();
                let raf_pending = Rc::clone(&raf_pending);
                let heights_for_cb = Rc::clone(&heights_for_effect);
                let raf_handle = Rc::clone(&raf_for_effect);
                let mounted_cb = Rc::clone(&mounted_for_effect);
                let cid_cb = cid_for_effect.clone();
                move |_: &web_sys::Event| {
                    if raf_pending.replace(true) {
                        return;
                    }
                    let raf_flag = Rc::clone(&raf_pending);
                    let win_raf = win_clone.clone();
                    let heights_raf = Rc::clone(&heights_for_cb);
                    let raf_slot = Rc::clone(&raf_handle);
                    let mounted_raf = Rc::clone(&mounted_cb);
                    let cid_raf = cid_cb.clone();
                    let cb = wasm_bindgen::closure::Closure::once_into_js(move || {
                        raf_flag.set(false);
                        raf_slot.set(None);
                        if !mounted_raf.get() {
                            return;
                        }
                        let (next_y, next_vh, next_avg) = read_scroll_position_web(
                            &win_raf,
                            cid_raf.as_deref(),
                            fallback_h,
                            &heights_raf,
                        );
                        let Ok(cur) = scroll_state.try_peek() else {
                            return;
                        };
                        let (cur_y, cur_vh, cur_avg) = *cur;
                        drop(cur);
                        let step = cur_avg.max(60.0) * 0.5;
                        if ((next_y - cur_y).abs() >= step
                            || (next_y <= 1.0 && cur_y > 1.0)
                            || (next_vh - cur_vh).abs() >= 64.0)
                            && let Ok(mut w) = scroll_state.try_write()
                        {
                            *w = (next_y, next_vh, next_avg);
                        }
                    });
                    if let Ok(id) =
                        win_clone.request_animation_frame(wasm_bindgen::JsCast::unchecked_ref(&cb))
                    {
                        raf_handle.set(Some(id));
                    }
                }
            };
            let scroll_listener =
                crate::platform::dom::EventListener::new(&window, "scroll", make_handler());
            let resize_listener =
                crate::platform::dom::EventListener::new(&window, "resize", make_handler());
            window_listeners.set(Some((scroll_listener, resize_listener)));
        }));
        let ro_for_drop = Rc::clone(&resize_observer);
        use_drop(move || {
            mounted.set(false);
            *ro_for_drop.borrow_mut() = None;
            if let Some(id) = raf_id.take()
                && let Some(window) = web_sys::window()
            {
                let _ = window.cancel_animation_frame(id);
            }
        });
    }

    #[cfg(not(feature = "web"))]
    {
        let observer_id = native_observer_id;
        let heights_for_native = Rc::clone(&measured_heights);
        let cid_for_native = container_id.clone();
        use_effect(use_reactive(&needs_window, move |active: bool| {
            if !active {
                let id_js =
                    serde_json::to_string(&observer_id).unwrap_or_else(|_| "0".to_string());
                let _ = document::eval(&format!(
                    "if (window.__nbScrollObservers && typeof window.__nbScrollObservers[{id_js}] === 'function') {{ window.__nbScrollObservers[{id_js}](); }}"
                ));
                return;
            }
            let cid_js = match cid_for_native.as_deref() {
                Some(id) => serde_json::to_string(id).unwrap_or_else(|_| "null".to_string()),
                None => "null".to_string(),
            };
            let script = NATIVE_SCROLL_OBSERVER_JS
                .replace("__OBSERVER_ID__", &observer_id.to_string())
                .replace("__CONTAINER_ID__", &cid_js)
                .replace(
                    "__FALLBACK_H__",
                    &format!("{:.1}", cfg.estimated_item_height_px),
                );
            let heights_task = Rc::clone(&heights_for_native);
            spawn(async move {
                let mut eval = document::eval(&script);
                while let Ok(metrics) = eval.recv::<NativeWindowMetrics>().await {
                    if !metrics.items.is_empty() {
                        let mut cache = heights_task.borrow_mut();
                        for (idx, h) in metrics.items {
                            insert_measured_height_lru(&mut cache, idx, h);
                        }
                    }
                    scroll_state.set((
                        metrics.y.max(0.0),
                        metrics.vh.max(100.0),
                        metrics.avg.clamp(60.0, 1200.0),
                    ));
                }
            });
        }));
        use_drop(move || {
            let id_js = serde_json::to_string(&observer_id).unwrap_or_else(|_| "0".to_string());
            let _ = document::eval(&format!(
                "if (window.__nbScrollObservers && typeof window.__nbScrollObservers[{id_js}] === 'function') {{ window.__nbScrollObservers[{id_js}](); }}"
            ));
        });
    }

    // Detect top-of-feed prepends, capped-list head shifts, or list shrinks
    // inside an effect (never writing signals during render), shifting measured
    // per-index heights and preserving scroll offset via `window.scrollBy`.
    let prev_head_for_effect = Rc::clone(&prev_head);
    let last_start_for_effect = Rc::clone(&last_start);
    let heights_for_prepend = Rc::clone(&measured_heights);
    use_effect(use_reactive!(|total_items, head_item_key| {
        let mut prev = prev_head_for_effect.borrow_mut();
        let transition = classify_head_transition(
            prev.0,
            prev.1.as_deref(),
            total_items,
            head_item_key.as_deref(),
        );
        if transition == ListHeadTransition::Unchanged {
            return;
        }
        *prev = (total_items, head_item_key);
        drop(prev);

        match transition {
            ListHeadTransition::Unchanged | ListHeadTransition::Appended => {}
            ListHeadTransition::ResetHeights | ListHeadTransition::CappedHeadShifted => {
                heights_for_prepend.borrow_mut().clear();
                last_start_for_effect.set(0);
                let (_, vh, _) = *scroll_state.peek();
                scroll_state.set((0.0, vh, cfg.estimated_item_height_px));
                heights_guard.bump();
                #[cfg(not(feature = "web"))]
                {
                    let id_js = serde_json::to_string(&native_observer_id)
                        .unwrap_or_else(|_| "0".to_string());
                    let _ = document::eval(&format!(
                        "if (window.__nbScrollObserverResets && typeof window.__nbScrollObserverResets[{id_js}] === 'function') {{ window.__nbScrollObserverResets[{id_js}](); }}"
                    ));
                }
            }
            ListHeadTransition::Prepended(prepended) => {
                shift_measured_heights_lru_on_prepend(
                    &mut heights_for_prepend.borrow_mut(),
                    prepended,
                    total_items,
                );
                let prev_start = last_start_for_effect.get();
                if prev_start > 0 {
                    let anchored = adjust_start_on_prepend(prev_start, prepended, total_items);
                    last_start_for_effect.set(anchored);
                    let (sy, vh, avg) = *scroll_state.peek();
                    let delta_px = (prepended as f64) * avg;
                    scroll_state.set((sy + delta_px, vh, avg));
                    #[cfg(feature = "web")]
                    if let Some(window) = web_sys::window() {
                        window.scroll_by_with_x_and_y(0.0, delta_px);
                    }
                    #[cfg(not(feature = "web"))]
                    {
                        let delta_js =
                            serde_json::to_string(&delta_px).unwrap_or_else(|_| "0".to_string());
                        let _ = document::eval(&format!("window.scrollBy(0, {delta_js});"));
                    }
                }
            }
        }
    }));

    // Memo-gate the returned `WindowSlice` so scroll ticks that stay inside
    // hysteresis NEVER re-render the list body component.
    let last_start_for_memo = Rc::clone(&last_start);
    let heights_for_memo = Rc::clone(&measured_heights);
    let slice_memo = use_memo(use_reactive!(|total_items| {
        let _heights_rev = heights_guard.track();
        if total_items <= cfg.activation_threshold {
            last_start_for_memo.set(0);
            return WindowSlice {
                start: 0,
                end: total_items,
                top_spacer_px: 0.0,
                bottom_spacer_px: 0.0,
            };
        }
        let (scroll_y, viewport_h, measured_h) = *scroll_state.read();
        let effective_cfg = WindowConfig {
            estimated_item_height_px: measured_h.clamp(60.0, 1200.0),
            ..cfg
        };
        let prev = last_start_for_memo.get();
        let slice = compute_scroll_window_with_heights(
            total_items,
            scroll_y,
            viewport_h,
            prev,
            effective_cfg,
            &*heights_for_memo.borrow(),
        );
        if slice.start != prev {
            last_start_for_memo.set(slice.start);
        }
        slice
    }));

    let current_slice = *slice_memo.read();

    // Whenever the rendered window slice shifts while active on web, re-bind
    // the ResizeObserver onto the newly mounted `.nb-virtual-item` elements.
    #[cfg(feature = "web")]
    {
        let ro_for_rebind = Rc::clone(&resize_observer);
        let cid_for_rebind = container_id;
        let slice_key = (needs_window, current_slice.start, current_slice.end);
        use_effect(use_reactive(&slice_key, move |(active, _, _)| {
            if active && let Some(ref observer) = *ro_for_rebind.borrow() {
                observe_mounted_items_web(observer, cid_for_rebind.as_deref());
            }
        }));
    }

    current_slice
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_lists_render_unwindowed_without_spacers() {
        let s = compute_scroll_window(80, 1200.0, 900.0, 0, WindowConfig::FEED);
        assert_eq!(s.range(), 0..80);
        assert_eq!(s.top_spacer_px, 0.0);
        assert_eq!(s.bottom_spacer_px, 0.0);
        assert!(!s.is_windowed(80));
    }

    #[test]
    fn deep_list_bounds_mounted_nodes_and_computes_spacers() {
        // 400 items scrolled ~56,000px down (~item 200 at 280px/item)
        let s = compute_scroll_window(400, 56_000.0, 900.0, 0, WindowConfig::FEED);
        assert_eq!(s.end - s.start, 100);
        assert_eq!(s.start, 180); // 200 - 20 overscan
        assert_eq!(s.end, 280);
        assert_eq!(s.top_spacer_px, 180.0 * 280.0);
        assert_eq!(s.bottom_spacer_px, 120.0 * 280.0);
        assert!(s.is_windowed(400));
    }

    #[test]
    fn prefix_sum_heights_locate_variable_height_items_accurately() {
        let mut heights = HashMap::new();
        // First 50 items are tall media cards (600px each -> 30,000px total).
        for i in 0..50 {
            heights.insert(i, 600.0);
        }
        // Remaining 250 items fall back to 280px.
        // At scroll_y = 30,000px, first_visible is item 50 (not item 107!).
        let s = compute_scroll_window_with_heights(
            300,
            30_000.0,
            900.0,
            0,
            WindowConfig::FEED,
            &heights,
        );
        assert_eq!(s.start, 30); // 50 - 20 overscan
        assert_eq!(s.end, 130);
        // Exact prefix sum of items 0..30 (each 600px)
        assert_eq!(s.top_spacer_px, 30.0 * 600.0);
        // Exact suffix sum of items 130..300 (170 items * 280px)
        assert_eq!(s.bottom_spacer_px, 170.0 * 280.0);
    }

    #[test]
    fn prepend_shifts_measured_heights_to_new_indices() {
        let mut heights = HashMap::from([(0, 420.0), (5, 680.0), (199, 150.0)]);
        shift_measured_heights_on_prepend(&mut heights, 10, 205);
        assert_eq!(heights.get(&10), Some(&420.0));
        assert_eq!(heights.get(&15), Some(&680.0));
        assert!(!heights.contains_key(&0));
        assert!(!heights.contains_key(&209));
    }

    #[test]
    fn hysteresis_suppresses_small_scroll_churn() {
        let cfg = WindowConfig::FEED;
        // Currently anchored at start=100; desired_start=105 (< hysteresis 12)
        let s = compute_scroll_window(400, 125.0 * 280.0, 900.0, 100, cfg);
        assert_eq!(s.start, 100);
        // Jump by >= 12 items triggers shift
        let s2 = compute_scroll_window(400, 140.0 * 280.0, 900.0, 100, cfg);
        assert_eq!(s2.start, 120);
    }

    #[test]
    fn clamps_cleanly_at_top_and_bottom_boundaries() {
        let cfg = WindowConfig::FEED;
        let top = compute_scroll_window(300, 0.0, 900.0, 5, cfg);
        assert_eq!(top.range(), 0..100);
        assert_eq!(top.top_spacer_px, 0.0);

        let bottom = compute_scroll_window(300, 999_999.0, 900.0, 195, cfg);
        assert_eq!(bottom.range(), 200..300);
        assert_eq!(bottom.bottom_spacer_px, 0.0);
    }

    #[test]
    fn prepend_anchor_preserves_offset_when_scrolled() {
        assert_eq!(adjust_start_on_prepend(0, 15, 215), 0);
        assert_eq!(adjust_start_on_prepend(40, 15, 215), 55);
        assert_eq!(adjust_start_on_prepend(200, 50, 220), 220);
    }

    #[test]
    fn chat_tail_window_returns_latest_messages_and_hidden_count() {
        assert_eq!(compute_chat_tail_window(40, 80), (0..40, 0));
        assert_eq!(compute_chat_tail_window(250, 80), (170..250, 170));
    }

    #[test]
    fn lru_height_cache_evicts_single_stalest_entry_without_wipe_cliff() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        insert_measured_height_lru(&mut cache, 0, 100.0);
        insert_measured_height_lru(&mut cache, 1, 200.0);
        insert_measured_height_lru(&mut cache, 2, 300.0);
        insert_measured_height_lru(&mut cache, 3, 400.0);
        insert_measured_height_lru(&mut cache, 4, 500.0);
        assert_eq!(cache.len(), 4);
        assert_eq!(cache.height_at(0), None);
        assert_eq!(cache.height_at(1), Some(200.0));
        assert_eq!(cache.height_at(4), Some(500.0));
    }

    #[test]
    fn head_transition_detects_capped_prepend_and_growing_prepend() {
        assert_eq!(
            classify_head_transition(250, Some("old"), 250, Some("new")),
            ListHeadTransition::CappedHeadShifted
        );
        assert_eq!(
            classify_head_transition(100, Some("old"), 105, Some("new")),
            ListHeadTransition::Prepended(5)
        );
        assert_eq!(
            classify_head_transition(100, Some("same"), 120, Some("same")),
            ListHeadTransition::Appended
        );
        assert_eq!(
            classify_head_transition(100, Some("same"), 50, Some("same")),
            ListHeadTransition::ResetHeights
        );
    }
}
