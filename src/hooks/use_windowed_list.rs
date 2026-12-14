//! Cross-platform measured-height sliding DOM windowing hook for long
//! variable-height lists (`use_windowed_list` / `use_windowed_list_anchored`)
//! plus bottom-anchored tail window math for chat views (`compute_chat_tail_window`).
//!
//! Keeps live mounted DOM nodes bounded (`<= max_rendered`, default 100) on
//! deep-scrolled feeds across Web (WASM), Desktop, and Android WebView while
//! staying completely transparent (zero spacers, full slice `0..total`) for
//! normal lists below `activation_threshold` (120).

use dioxus::prelude::*;
use std::cell::{Cell, RefCell};
#[cfg(feature = "web")]
use std::collections::HashMap;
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

/// Pure sliding-window calculation given list length, current scroll position,
/// viewport height, and previous start index (for hysteresis).
pub fn compute_scroll_window(
    total_items: usize,
    scroll_y_px: f64,
    viewport_height_px: f64,
    prev_start: usize,
    cfg: WindowConfig,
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

    let item_h = cfg.estimated_item_height_px.max(1.0);
    let safe_scroll = scroll_y_px.max(0.0);
    let safe_vh = viewport_height_px.max(item_h);

    let first_visible = (safe_scroll / item_h).floor() as usize;
    let visible_count = (safe_vh / item_h).ceil() as usize;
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
        top_spacer_px: (start as f64) * item_h,
        bottom_spacer_px: (total_items.saturating_sub(end) as f64) * item_h,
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
const MAX_MEASURED_HEIGHT_KEYS: usize = 512;

#[cfg(feature = "web")]
fn measure_avg_item_height_web(
    fallback: f64,
    measured_heights: &Rc<RefCell<HashMap<String, f64>>>,
) -> f64 {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return fallback;
    };
    let Ok(nodes) = doc.query_selector_all(".nb-virtual-item") else {
        return fallback;
    };
    let len = nodes.length().min(40);
    if len == 0 {
        return fallback;
    }
    let mut cache = measured_heights.borrow_mut();
    let mut sum = 0.0_f64;
    let mut count = 0u32;
    for i in 0..len {
        if let Some(el) = nodes
            .item(i)
            .and_then(|n| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(n).ok())
        {
            let h = el.get_bounding_client_rect().height();
            if (32.0..=4000.0).contains(&h) {
                sum += h;
                count += 1;
                if let Some(key) = el
                    .get_attribute("data-virtual-key")
                    .or_else(|| {
                        el.query_selector("[data-event-id]")
                            .ok()
                            .flatten()
                            .and_then(|child| child.get_attribute("data-event-id"))
                    })
                {
                    if cache.len() >= MAX_MEASURED_HEIGHT_KEYS && !cache.contains_key(&key) {
                        cache.clear();
                    }
                    cache.insert(key, h);
                }
            }
        }
    }
    if count >= 4 {
        (sum / count as f64).clamp(60.0, 1200.0)
    } else if cache.len() >= 4 {
        let total: f64 = cache.values().sum();
        (total / cache.len() as f64).clamp(60.0, 1200.0)
    } else {
        fallback
    }
}

#[cfg(feature = "web")]
fn read_metrics_web(
    w: &web_sys::Window,
    fallback_h: f64,
    measured_heights: &Rc<RefCell<HashMap<String, f64>>>,
) -> (f64, f64, f64) {
    let y = w.scroll_y().unwrap_or(0.0);
    let vh = w
        .inner_height()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(900.0);
    let avg = measure_avg_item_height_web(fallback_h, measured_heights);
    (y, vh, avg)
}

#[cfg(not(feature = "web"))]
static NEXT_NATIVE_SCROLL_OBSERVER_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[cfg(not(feature = "web"))]
const NATIVE_SCROLL_OBSERVER_JS: &str = r#"
(function() {
  const observerId = __OBSERVER_ID__;
  window.__nbScrollObservers = window.__nbScrollObservers || {};
  if (typeof window.__nbScrollObservers[observerId] === 'function') {
    window.__nbScrollObservers[observerId]();
  }
  let lastY = -1;
  let lastVh = 900;
  let rafPending = false;
  let disposed = false;
  function measureAvgHeight(fallback) {
    const els = document.querySelectorAll('.nb-virtual-item');
    const n = Math.min(els.length, 40);
    let sum = 0, count = 0;
    for (let i = 0; i < n; i++) {
      const h = els[i].getBoundingClientRect().height;
      if (h >= 32 && h <= 4000) { sum += h; count++; }
    }
    return count >= 4 ? Math.max(60, Math.min(1200, sum / count)) : fallback;
  }
  function emit(force) {
    rafPending = false;
    if (disposed) return;
    const y = window.scrollY || 0;
    const vh = window.innerHeight || 900;
    const avg = measureAvgHeight(__FALLBACK_H__);
    if (force || Math.abs(y - lastY) >= avg * 0.5 || (y <= 1 && lastY > 1) || Math.abs(vh - lastVh) >= 64) {
      lastY = y;
      lastVh = vh;
      dioxus.send([y, vh, avg]);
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
  emit(true);
  return new Promise((resolve) => {
    window.__nbScrollObservers[observerId] = () => {
      if (disposed) return;
      disposed = true;
      window.removeEventListener('scroll', onEvent);
      window.removeEventListener('resize', onEvent);
      delete window.__nbScrollObservers[observerId];
      resolve();
    };
  });
})();
"#;

/// Reactive sliding-window hook bound to window scroll position across Web,
/// Desktop, and Android WebView, using measured card heights once mounted.
pub fn use_windowed_list(total_items: usize, cfg: WindowConfig) -> WindowSlice {
    use_windowed_list_anchored(total_items, None, cfg)
}

/// Like [`use_windowed_list`], and additionally preserves the user's scroll
/// anchor via [`adjust_start_on_prepend`] whenever new items are prepended at
/// index 0 while the user is scrolled past the top of the feed.
pub fn use_windowed_list_anchored(
    total_items: usize,
    head_item_key: Option<String>,
    cfg: WindowConfig,
) -> WindowSlice {
    // `(scroll_y_px, viewport_height_px, measured_avg_item_height_px)`
    let mut scroll_state = use_signal(|| (0.0_f64, 900.0_f64, cfg.estimated_item_height_px));
    // Plain non-reactive interior state so render NEVER calls `.set()` on any signal.
    let last_start: Rc<Cell<usize>> = use_hook(|| Rc::new(Cell::new(0usize)));
    let prev_head: Rc<RefCell<(usize, Option<String>)>> =
        use_hook(|| Rc::new(RefCell::new((total_items, head_item_key.clone()))));
    #[cfg(feature = "web")]
    let measured_heights: Rc<RefCell<HashMap<String, f64>>> =
        use_hook(|| Rc::new(RefCell::new(HashMap::new())));
    #[cfg(feature = "web")]
    let mut scroll_listener: Signal<Option<gloo_events::EventListener>> = use_signal(|| None);

    #[cfg(feature = "web")]
    {
        let heights_for_effect = Rc::clone(&measured_heights);
        let raf_id: Rc<Cell<Option<i32>>> = use_hook(|| Rc::new(Cell::new(None)));
        let mounted: Rc<Cell<bool>> = use_hook(|| Rc::new(Cell::new(true)));
        let raf_for_effect = Rc::clone(&raf_id);
        let mounted_for_effect = Rc::clone(&mounted);
        use_effect(move || {
            let Some(window) = web_sys::window() else {
                return;
            };
            let fallback_h = cfg.estimated_item_height_px;
            scroll_state.set(read_metrics_web(&window, fallback_h, &heights_for_effect));
            let win_clone = window.clone();
            let raf_pending = Rc::new(Cell::new(false));
            let heights_for_cb = Rc::clone(&heights_for_effect);
            let raf_handle = Rc::clone(&raf_for_effect);
            let mounted_cb = Rc::clone(&mounted_for_effect);
            let listener = gloo_events::EventListener::new(&window, "scroll", move |_| {
                if raf_pending.replace(true) {
                    return;
                }
                let raf_flag = Rc::clone(&raf_pending);
                let win_raf = win_clone.clone();
                let heights_raf = Rc::clone(&heights_for_cb);
                let raf_slot = Rc::clone(&raf_handle);
                let mounted_raf = Rc::clone(&mounted_cb);
                let cb = wasm_bindgen::closure::Closure::once_into_js(move || {
                    raf_flag.set(false);
                    raf_slot.set(None);
                    if !mounted_raf.get() {
                        return;
                    }
                    let (next_y, next_vh, next_avg) =
                        read_metrics_web(&win_raf, fallback_h, &heights_raf);
                    let Ok(cur) = scroll_state.try_peek() else {
                        return;
                    };
                    let (cur_y, _, cur_avg) = *cur;
                    drop(cur);
                    let step = cur_avg.max(60.0) * 0.5;
                    if (next_y - cur_y).abs() >= step || (next_y <= 1.0 && cur_y > 1.0) {
                        if let Ok(mut w) = scroll_state.try_write() {
                            *w = (next_y, next_vh, next_avg);
                        }
                    }
                });
                if let Ok(id) =
                    win_clone.request_animation_frame(wasm_bindgen::JsCast::unchecked_ref(&cb))
                {
                    raf_handle.set(Some(id));
                }
            });
            scroll_listener.set(Some(listener));
        });
        use_drop(move || {
            mounted.set(false);
            if let Some(id) = raf_id.take() {
                if let Some(window) = web_sys::window() {
                    let _ = window.cancel_animation_frame(id);
                }
            }
        });
    }

    #[cfg(not(feature = "web"))]
    {
        let observer_id = use_hook(|| {
            NEXT_NATIVE_SCROLL_OBSERVER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        });
        use_effect(move || {
            let script = NATIVE_SCROLL_OBSERVER_JS
                .replace("__OBSERVER_ID__", &observer_id.to_string())
                .replace(
                    "__FALLBACK_H__",
                    &format!("{:.1}", cfg.estimated_item_height_px),
                );
            spawn(async move {
                let mut eval = document::eval(&script);
                while let Ok(metrics) = eval.recv::<Vec<f64>>().await {
                    if metrics.len() >= 3 {
                        scroll_state.set((
                            metrics[0].max(0.0),
                            metrics[1].max(100.0),
                            metrics[2].clamp(60.0, 1200.0),
                        ));
                    }
                }
            });
        });
        use_drop(move || {
            let id_js = serde_json::to_string(&observer_id).unwrap_or_else(|_| "0".to_string());
            let _ = document::eval(&format!(
                "if (window.__nbScrollObservers && typeof window.__nbScrollObservers[{id_js}] === 'function') {{ window.__nbScrollObservers[{id_js}](); }}"
            ));
        });
    }

    // Detect top-of-feed prepends inside an effect (never writing signals during
    // render) and shift the real scroll offset via `window.scrollBy` when scrolled.
    let prev_head_for_effect = Rc::clone(&prev_head);
    let last_start_for_effect = Rc::clone(&last_start);
    use_effect(use_reactive!(|total_items, head_item_key| {
        let mut prev = prev_head_for_effect.borrow_mut();
        if prev.0 == total_items && prev.1 == head_item_key {
            return;
        }
        let prepended = if head_item_key.is_some()
            && prev.1.is_some()
            && head_item_key != prev.1
            && total_items > prev.0
        {
            total_items - prev.0
        } else {
            0
        };
        *prev = (total_items, head_item_key);
        drop(prev);

        if prepended > 0 {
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
                    let delta_js = serde_json::to_string(&delta_px).unwrap_or_else(|_| "0".to_string());
                    let _ = document::eval(&format!("window.scrollBy(0, {delta_js});"));
                }
            }
        }
    }));

    let (scroll_y, viewport_h, measured_h) = *scroll_state.read();
    let effective_cfg = WindowConfig {
        estimated_item_height_px: measured_h.clamp(60.0, 1200.0),
        ..cfg
    };
    let prev = last_start.get();
    let slice = compute_scroll_window(total_items, scroll_y, viewport_h, prev, effective_cfg);
    if slice.start != prev {
        last_start.set(slice.start);
    }
    slice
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
}
