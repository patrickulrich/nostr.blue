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
    /// Home primary feed: tight DOM window (<= 34 mounted cards) with generous
    /// 10-card (~2,800px) overscan runway for fast mobile touch flings.
    pub const HOME_FEED: Self = Self {
        activation_threshold: 40,
        max_rendered: 34,
        overscan: 10,
        estimated_item_height_px: 280.0,
        hysteresis_items: 5,
    };

    /// Standard timeline feed & multi-column grids (Profile, Explore, Search,
    /// Hashtag, Trending, Video, Articles).
    pub const FEED: Self = Self {
        activation_threshold: 48,
        max_rendered: 40,
        overscan: 10,
        estimated_item_height_px: 280.0,
        hysteresis_items: 6,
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
#[cfg(test)]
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

/// Bounded per-index measured height LRU with an incrementally maintained
/// running sum so `stabilized_average_measured_height` is O(1) per scroll rAF
/// instead of scanning up to 2,048 entries every frame.
struct HeightCache {
    lru: LruCache<usize, f64>,
    sum: f64,
}

impl HeightCache {
    fn new() -> Self {
        Self {
            lru: new_height_lru(),
            sum: 0.0,
        }
    }

    fn len(&self) -> usize {
        self.lru.len()
    }

    #[cfg(any(feature = "web", test))]
    fn peek(&self, index: usize) -> Option<f64> {
        self.lru.peek(&index).copied()
    }

    fn insert(&mut self, index: usize, height: f64) {
        if !(32.0..=4000.0).contains(&height) {
            return;
        }
        if self.lru.len() == MAX_MEASURED_HEIGHT_KEYS
            && !self.lru.contains(&index)
            && let Some((_, evicted)) = self.lru.pop_lru()
        {
            self.sum = (self.sum - evicted).max(0.0);
        }
        if let Some(prev) = self.lru.put(index, height) {
            self.sum = (self.sum - prev).max(0.0);
        }
        self.sum += height;
    }

    #[cfg(any(feature = "web", test))]
    fn average(&self) -> Option<f64> {
        let len = self.lru.len();
        if len == 0 {
            None
        } else {
            Some(self.sum / len as f64)
        }
    }

    fn clear(&mut self) {
        self.lru.clear();
        self.sum = 0.0;
    }

    fn shift_on_prepend(&mut self, prepended: usize, new_total: usize) {
        if self.lru.is_empty() || prepended == 0 {
            return;
        }
        shift_measured_heights_lru_on_prepend(&mut self.lru, prepended, new_total);
        self.sum = self.lru.iter().map(|(_, &h)| h).sum();
    }
}

impl HeightTable for HeightCache {
    fn height_at(&self, index: usize) -> Option<f64> {
        self.lru.peek(&index).copied()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WindowComputeKey {
    total_items: usize,
    heights_rev: u64,
    scroll_y_bits: u64,
    viewport_h_bits: u64,
    measured_h_bits: u64,
}

#[derive(Clone, Copy)]
struct WindowComputeArgs {
    total_items: usize,
    heights_rev: u64,
    scroll_y: f64,
    viewport_h: f64,
    measured_h: f64,
    cfg: WindowConfig,
}

/// Shared single-pass window calculator invoked by both 1-hop memos
/// (`range_memo` and `slice_memo`) so synchronous shrink clamping stays 1-hop
/// while `compute_scroll_window_with_heights` and `last_start` hysteresis run
/// only once per state change.
fn resolve_cached_window_slice(
    args: WindowComputeArgs,
    last_start: &Cell<usize>,
    heights: &HeightCache,
    cache: &RefCell<Option<(WindowComputeKey, WindowSlice)>>,
) -> WindowSlice {
    if args.total_items <= args.cfg.activation_threshold {
        last_start.set(0);
        *cache.borrow_mut() = None;
        return WindowSlice {
            start: 0,
            end: args.total_items,
            top_spacer_px: 0.0,
            bottom_spacer_px: 0.0,
        };
    }
    let key = WindowComputeKey {
        total_items: args.total_items,
        heights_rev: args.heights_rev,
        scroll_y_bits: args.scroll_y.to_bits(),
        viewport_h_bits: args.viewport_h.to_bits(),
        measured_h_bits: args.measured_h.to_bits(),
    };
    if let Some((cached_key, cached_slice)) = *cache.borrow()
        && cached_key == key
    {
        return cached_slice;
    }
    let effective_cfg = WindowConfig {
        estimated_item_height_px: args.measured_h.clamp(60.0, 1200.0),
        ..args.cfg
    };
    let prev = last_start.get();
    let slice = compute_scroll_window_with_heights(
        args.total_items,
        args.scroll_y,
        args.viewport_h,
        prev,
        effective_cfg,
        heights,
    );
    if slice.start != prev {
        last_start.set(slice.start);
    }
    *cache.borrow_mut() = Some((key, slice));
    slice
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
        .max(visible_count.saturating_add(cfg.overscan))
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

/// Start measuring mounted card heights once a list exceeds this length so
/// initial cards already have exact heights cached *before* virtualization
/// activates (eliminating activation jump and upward scroll drift).
const EARLY_MEASURE_THRESHOLD: usize = 12;

fn new_height_lru() -> LruCache<usize, f64> {
    LruCache::new(NonZeroUsize::new(MAX_MEASURED_HEIGHT_KEYS).expect("non-zero LRU capacity"))
}

#[cfg(test)]
fn insert_measured_height_lru(cache: &mut LruCache<usize, f64>, index: usize, height: f64) {
    if !(32.0..=4000.0).contains(&height) {
        return;
    }
    cache.put(index, height);
}

/// Quantize and stabilize the fallback average height (snap to 16 px; lock
/// after >= 16 samples unless the true average drifts > 24 px) so minor image
/// loads do not jitter `bottom_spacer_px` across every unmeasured tail item.
pub fn stabilize_average_height(
    sample_count: usize,
    raw_avg: f64,
    locked_avg: Option<f64>,
    fallback: f64,
) -> (f64, Option<f64>) {
    if sample_count < 4 || !raw_avg.is_finite() {
        return (fallback, None);
    }
    let clamped = raw_avg.clamp(60.0, 1200.0);
    let quantized = (clamped / 16.0).round() * 16.0;
    if let Some(locked) = locked_avg {
        if (quantized - locked).abs() <= 24.0 {
            return (locked, Some(locked));
        }
        return (quantized, Some(quantized));
    }
    if sample_count >= 16 {
        (quantized, Some(quantized))
    } else {
        (quantized, None)
    }
}

/// Height delta to pass to `window.scrollBy(0, delta)` when an already-measured
/// card strictly above the visible viewport (`idx < first_visible`) changes
/// height while scrolled down, preventing scroll-up/hydration viewport drift.
#[cfg_attr(not(any(feature = "web", test)), allow(dead_code))]
pub fn above_viewport_height_delta(
    idx: usize,
    first_visible: usize,
    prev_height: Option<f64>,
    new_height: f64,
    scroll_y: f64,
) -> f64 {
    if scroll_y <= 0.0 || idx >= first_visible {
        return 0.0;
    }
    let Some(prev) = prev_height else {
        return 0.0;
    };
    let delta = new_height - prev;
    if delta.is_finite() && delta.abs() >= 2.0 && delta.abs() <= 1500.0 {
        delta
    } else {
        0.0
    }
}

#[cfg(feature = "web")]
fn stabilized_average_measured_height(
    cache: &HeightCache,
    locked_slot: &Cell<Option<f64>>,
    fallback: f64,
) -> f64 {
    let count = cache.len();
    if count < 4 {
        locked_slot.set(None);
        return fallback;
    }
    let Some(raw_avg) = cache.average() else {
        locked_slot.set(None);
        return fallback;
    };
    let (stable, next_locked) =
        stabilize_average_height(count, raw_avg, locked_slot.get(), fallback);
    locked_slot.set(next_locked);
    stable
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
#[cfg(test)]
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
static NEXT_WEB_RO_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(feature = "web")]
struct WebScrollListeners {
    _scroll: crate::platform::dom::EventListener,
    _resize: crate::platform::dom::EventListener,
    _raf_closure: Rc<wasm_bindgen::closure::Closure<dyn FnMut()>>,
}

#[cfg(feature = "web")]
fn read_scroll_position_web(
    window: &web_sys::Window,
    container_id: Option<&str>,
    fallback: f64,
    measured_heights: &Rc<RefCell<HeightCache>>,
    locked_avg: &Cell<Option<f64>>,
    cached_container_top: &Cell<Option<f64>>,
    force_refresh_top: bool,
) -> (f64, f64, f64) {
    let raw_y = window.scroll_y().unwrap_or(0.0).max(0.0);
    let vh = window
        .inner_height()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(900.0)
        .max(100.0);
    let local_y = if let Some(cid) = container_id {
        let container_top = if !force_refresh_top && raw_y > 1.0
            && let Some(cached) = cached_container_top.get()
        {
            cached
        } else if let Some(doc) = window.document()
            && let Some(container) = doc.get_element_by_id(cid)
        {
            let measured = container.get_bounding_client_rect().top() + raw_y;
            cached_container_top.set(Some(measured));
            measured
        } else {
            cached_container_top.get().unwrap_or(0.0)
        };
        (raw_y - container_top).max(0.0)
    } else {
        raw_y
    };
    let avg = stabilized_average_measured_height(&measured_heights.borrow(), locked_avg, fallback);
    (local_y, vh, avg)
}

#[cfg(feature = "web")]
fn observe_new_mounted_items_web(
    observer: &crate::platform::dom::ElementResizeObserver,
    ro_gen: u64,
    container_id: Option<&str>,
) {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let gen_str = ro_gen.to_string();
    let selector = format!(".nb-virtual-item:not([data-nb-ro=\"{gen_str}\"])");
    let scoped_container = container_id.and_then(|id| doc.get_element_by_id(id));
    let nodes_result = if let Some(ref container) = scoped_container {
        container.query_selector_all(&selector)
    } else {
        doc.query_selector_all(&selector)
    };
    let Ok(nodes) = nodes_result else {
        return;
    };
    let len = nodes.length().min(140);
    for i in 0..len {
        if let Some(el) = nodes
            .item(i)
            .and_then(|n| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(n).ok())
        {
            let _ = el.set_attribute("data-nb-ro", &gen_str);
            observer.observe(&el);
        }
    }
}

#[cfg(all(not(feature = "web"), not(test)))]
#[derive(serde::Deserialize)]
struct NativeWindowMetrics {
    y: f64,
    vh: f64,
    avg: f64,
    #[serde(default)]
    items: Vec<(usize, f64)>,
}

#[cfg(all(not(feature = "web"), not(test)))]
static NEXT_NATIVE_SCROLL_OBSERVER_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[cfg(all(not(feature = "web"), not(test)))]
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
      let aboveDelta = 0;
      const sy = window.scrollY || 0;
      for (const entry of entries) {
        const el = entry.target;
        const h = entry.contentRect.height;
        const rawIdx = el.getAttribute('data-virtual-index');
        const idx = rawIdx !== null ? parseInt(rawIdx, 10) : -1;
        const prev = Number.isInteger(idx) && idx >= 0 ? seenHeights.get(idx) : undefined;
        recordElHeight(el, h);
        if (sy > 0 && prev !== undefined && (h >= 32 && h <= 4000)) {
          const rect = el.getBoundingClientRect();
          if (rect.bottom <= 0) {
            const d = h - prev;
            if (Math.abs(d) >= 2 && Math.abs(d) <= 1500) {
              aboveDelta += d;
            }
          }
        }
      }
      if (Math.abs(aboveDelta) >= 2) {
        window.scrollBy(0, aboveDelta);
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

/// Split reactive handle returned by [`use_windowed_list_split`].
///
/// Both `range` and `slice` are direct 1-hop memos subscribed to `total_items`,
/// `heights_guard`, and `scroll_state` (no chained 2-hop memos that could lag
/// behind a synchronous shrink of `total_items`). Reading ONLY `range` inside
/// a list body prevents spacer-only height updates from re-rendering mounted
/// cards; tiny `WindowSpacer` leaves read `slice` independently.
#[derive(Clone, Copy)]
pub struct WindowedListHandle {
    pub range: Memo<Range<usize>>,
    pub slice: Memo<WindowSlice>,
}

impl WindowedListHandle {
    /// Read the active window range clamped strictly to `0..=len` so slicing
    /// `&items[handle.clamped_range(items.len())]` can never panic.
    pub fn clamped_range(&self, len: usize) -> Range<usize> {
        let r = self.range.read();
        let end = r.end.min(len);
        let start = r.start.min(end);
        start..end
    }
}

/// Scoped sliding-window hook returning split 1-hop memos for `range` and
/// `slice` so spacer adjustments never trigger card-list diffs and list
/// shrinks always recompute synchronously in bounds.
pub fn use_windowed_list_split(
    total_items: usize,
    head_item_key: Option<String>,
    container_id: Option<String>,
    cfg: WindowConfig,
) -> WindowedListHandle {
    let (range, slice) = use_windowed_list_core(total_items, head_item_key, container_id, cfg);
    WindowedListHandle { range, slice }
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
    let (_range, slice_memo) =
        use_windowed_list_core(total_items, head_item_key, container_id, cfg);
    let raw = *slice_memo.read();
    let end = raw.end.min(total_items);
    let start = raw.start.min(end);
    WindowSlice { start, end, ..raw }
}

fn use_windowed_list_core(
    total_items: usize,
    head_item_key: Option<String>,
    container_id: Option<String>,
    cfg: WindowConfig,
) -> (Memo<Range<usize>>, Memo<WindowSlice>) {
    // `(scroll_y_px, viewport_height_px, measured_avg_item_height_px)`
    #[cfg_attr(all(not(feature = "web"), test), allow(unused_mut))]
    let mut scroll_state = use_signal(|| (0.0_f64, 900.0_f64, cfg.estimated_item_height_px));
    // Bumped on meaningful ResizeObserver height updates (web) or resets so
    // `slice_memo` recomputes spacers cleanly without polling.
    let heights_guard = crate::hooks::use_stale_guard();
    // Plain non-reactive interior state so render NEVER calls `.set()` on any signal.
    let last_start: Rc<Cell<usize>> = use_hook(|| Rc::new(Cell::new(0usize)));
    let prev_head: Rc<RefCell<(usize, Option<String>)>> =
        use_hook(|| Rc::new(RefCell::new((total_items, head_item_key.clone()))));
    let measured_heights: Rc<RefCell<HeightCache>> =
        use_hook(|| Rc::new(RefCell::new(HeightCache::new())));
    let locked_avg_height: Rc<Cell<Option<f64>>> = use_hook(|| Rc::new(Cell::new(None)));
    let cached_window: Rc<RefCell<Option<(WindowComputeKey, WindowSlice)>>> =
        use_hook(|| Rc::new(RefCell::new(None)));
    #[cfg(feature = "web")]
    let cached_container_top: Rc<Cell<Option<f64>>> = use_hook(|| Rc::new(Cell::new(None)));
    #[cfg_attr(all(not(feature = "web"), test), allow(unused_variables))]
    let needs_measure = total_items > EARLY_MEASURE_THRESHOLD;
    #[cfg(feature = "web")]
    let needs_window = total_items > cfg.activation_threshold;
    #[cfg(all(not(feature = "web"), not(test)))]
    let native_observer_id = use_hook(|| {
        NEXT_NATIVE_SCROLL_OBSERVER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    });

    #[cfg(feature = "web")]
    let mut window_listeners: Signal<Option<WebScrollListeners>> = use_signal(|| None);
    #[cfg(feature = "web")]
    let resize_observer: Rc<RefCell<Option<crate::platform::dom::ElementResizeObserver>>> =
        use_hook(|| Rc::new(RefCell::new(None)));
    #[cfg(feature = "web")]
    let ro_gen: Rc<Cell<u64>> = use_hook(|| Rc::new(Cell::new(0)));

    #[cfg(feature = "web")]
    {
        let heights_for_ro_effect = Rc::clone(&measured_heights);
        let ro_for_effect = Rc::clone(&resize_observer);
        let ro_gen_for_effect = Rc::clone(&ro_gen);
        let last_start_for_ro = Rc::clone(&last_start);
        let mounted: Rc<Cell<bool>> = use_hook(|| Rc::new(Cell::new(true)));
        let mounted_for_ro_effect = Rc::clone(&mounted);
        let cid_for_ro = container_id.clone();
        // Attach batched ResizeObserver early (`total_items > 12`) so initial
        // cards record exact measured heights BEFORE virtualization activates.
        use_effect(use_reactive(&needs_measure, move |active: bool| {
            if !active {
                *ro_for_effect.borrow_mut() = None;
                ro_gen_for_effect.set(0);
                return;
            }
            if ro_for_effect.borrow().is_some() {
                return;
            }
            let next_gen = NEXT_WEB_RO_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ro_gen_for_effect.set(next_gen);
            let heights_for_ro = Rc::clone(&heights_for_ro_effect);
            let mounted_for_ro = Rc::clone(&mounted_for_ro_effect);
            let start_for_ro = Rc::clone(&last_start_for_ro);
            if let Ok(observer) =
                crate::platform::dom::ElementResizeObserver::new_batched(move |batch| {
                    if !mounted_for_ro.get() {
                        return;
                    }
                    let window = web_sys::window();
                    let scroll_y = window
                        .as_ref()
                        .and_then(|w| w.scroll_y().ok())
                        .unwrap_or(0.0);
                    let current_start = start_for_ro.get();
                    let mut any_significant = false;
                    let mut above_delta_sum = 0.0_f64;
                    {
                        let mut cache = heights_for_ro.borrow_mut();
                        for (el, height) in batch {
                            if let Some(idx) = el
                                .get_attribute("data-virtual-index")
                                .and_then(|v| v.parse::<usize>().ok())
                            {
                                let prev = cache.peek(idx);
                                cache.insert(idx, height);
                                if prev.is_none_or(|p| (p - height).abs() >= 4.0) {
                                    any_significant = true;
                                }
                                // Only query `getBoundingClientRect()` (which forces
                                // layout) when an *already-measured* card changed
                                // height by >= 2px while scrolled down — skipping
                                // reflows on initial card mounts and sub-2px jitter.
                                if scroll_y > 0.0
                                    && prev.is_some_and(|p| (height - p).abs() >= 2.0)
                                    && el.get_bounding_client_rect().bottom() <= 0.0
                                {
                                    let first_vis = current_start.max(idx.saturating_add(1));
                                    above_delta_sum += above_viewport_height_delta(
                                        idx,
                                        first_vis,
                                        prev,
                                        height,
                                        scroll_y,
                                    );
                                }
                            }
                        }
                    }
                    if above_delta_sum.abs() >= 2.0
                        && let Some(ref win) = window
                    {
                        win.scroll_by_with_x_and_y(0.0, above_delta_sum);
                    }
                    if any_significant {
                        let _ = heights_guard.try_bump();
                    }
                })
            {
                observe_new_mounted_items_web(&observer, next_gen, cid_for_ro.as_deref());
                *ro_for_effect.borrow_mut() = Some(observer);
            }
        }));

        let heights_for_effect = Rc::clone(&measured_heights);
        let locked_for_effect = Rc::clone(&locked_avg_height);
        let container_top_for_effect = Rc::clone(&cached_container_top);
        let raf_id: Rc<Cell<Option<i32>>> = use_hook(|| Rc::new(Cell::new(None)));
        let raf_for_effect = Rc::clone(&raf_id);
        let mounted_for_effect = Rc::clone(&mounted);
        let cid_for_effect = container_id.clone();
        use_effect(use_reactive(&needs_window, move |active: bool| {
            if !active {
                if window_listeners.peek().is_some() {
                    window_listeners.set(None);
                }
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
                &locked_for_effect,
                &container_top_for_effect,
                true,
            ));
            let raf_pending = Rc::new(Cell::new(false));
            let needs_top_refresh = Rc::new(Cell::new(false));

            // Single reusable rAF closure owned alongside the listeners: zero
            // per-frame JS closure allocations and zero leaks on cancel.
            let raf_closure: Rc<wasm_bindgen::closure::Closure<dyn FnMut()>> = {
                let raf_flag = Rc::clone(&raf_pending);
                let top_refresh_flag = Rc::clone(&needs_top_refresh);
                let win_raf = window.clone();
                let heights_raf = Rc::clone(&heights_for_effect);
                let locked_raf = Rc::clone(&locked_for_effect);
                let container_top_raf = Rc::clone(&container_top_for_effect);
                let raf_slot = Rc::clone(&raf_for_effect);
                let mounted_raf = Rc::clone(&mounted_for_effect);
                let cid_raf = cid_for_effect.clone();
                Rc::new(wasm_bindgen::closure::Closure::new(move || {
                    raf_flag.set(false);
                    raf_slot.set(None);
                    if !mounted_raf.get() {
                        return;
                    }
                    let force_top = top_refresh_flag.replace(false);
                    let (next_y, next_vh, next_avg) = read_scroll_position_web(
                        &win_raf,
                        cid_raf.as_deref(),
                        fallback_h,
                        &heights_raf,
                        &locked_raf,
                        &container_top_raf,
                        force_top,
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
                }))
            };

            let make_handler = |is_resize: bool| {
                let win_clone = window.clone();
                let raf_pending = Rc::clone(&raf_pending);
                let needs_top_refresh = Rc::clone(&needs_top_refresh);
                let raf_handle = Rc::clone(&raf_for_effect);
                let raf_cb = Rc::clone(&raf_closure);
                move |_: &web_sys::Event| {
                    if is_resize {
                        needs_top_refresh.set(true);
                    } else {
                        crate::platform::timer::mark_scroll_activity();
                    }
                    if raf_pending.replace(true) {
                        return;
                    }
                    if let Ok(id) = win_clone
                        .request_animation_frame(wasm_bindgen::JsCast::unchecked_ref(raf_cb.as_ref().as_ref()))
                    {
                        raf_handle.set(Some(id));
                    } else {
                        raf_pending.set(false);
                    }
                }
            };
            let scroll_listener = crate::platform::dom::EventListener::new_passive(
                &window,
                "scroll",
                make_handler(false),
            );
            let resize_listener = crate::platform::dom::EventListener::new_passive(
                &window,
                "resize",
                make_handler(true),
            );
            window_listeners.set(Some(WebScrollListeners {
                _scroll: scroll_listener,
                _resize: resize_listener,
                _raf_closure: raf_closure,
            }));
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

    #[cfg(all(not(feature = "web"), not(test)))]
    {
        let observer_id = native_observer_id;
        let heights_for_native = Rc::clone(&measured_heights);
        let locked_for_native = Rc::clone(&locked_avg_height);
        let cid_for_native = container_id.clone();
        // Attach native observer once `needs_measure` is true so initial cards
        // record heights before virtualization activates.
        use_effect(use_reactive(&needs_measure, move |active: bool| {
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
            let locked_task = Rc::clone(&locked_for_native);
            spawn(async move {
                let mut eval = document::eval(&script);
                while let Ok(metrics) = eval.recv::<NativeWindowMetrics>().await {
                    let sample_count = {
                        let mut cache = heights_task.borrow_mut();
                        for (idx, h) in metrics.items {
                            cache.insert(idx, h);
                        }
                        cache.len()
                    };
                    let (stable_avg, next_locked) = stabilize_average_height(
                        sample_count,
                        metrics.avg,
                        locked_task.get(),
                        cfg.estimated_item_height_px,
                    );
                    locked_task.set(next_locked);
                    scroll_state.set((
                        metrics.y.max(0.0),
                        metrics.vh.max(100.0),
                        stable_avg,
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
    let locked_for_reset = Rc::clone(&locked_avg_height);
    let cached_window_for_reset = Rc::clone(&cached_window);
    #[cfg(feature = "web")]
    let container_top_for_reset = Rc::clone(&cached_container_top);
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
                locked_for_reset.set(None);
                last_start_for_effect.set(0);
                *cached_window_for_reset.borrow_mut() = None;
                #[cfg(feature = "web")]
                container_top_for_reset.set(None);
                let (_, vh, _) = *scroll_state.peek();
                scroll_state.set((0.0, vh, cfg.estimated_item_height_px));
                heights_guard.bump();
                #[cfg(all(not(feature = "web"), not(test)))]
                {
                    let id_js = serde_json::to_string(&native_observer_id)
                        .unwrap_or_else(|_| "0".to_string());
                    let _ = document::eval(&format!(
                        "if (window.__nbScrollObserverResets && typeof window.__nbScrollObserverResets[{id_js}] === 'function') {{ window.__nbScrollObserverResets[{id_js}](); }}"
                    ));
                }
            }
            ListHeadTransition::Prepended(prepended) => {
                heights_for_prepend
                    .borrow_mut()
                    .shift_on_prepend(prepended, total_items);
                *cached_window_for_reset.borrow_mut() = None;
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
                    #[cfg(all(not(feature = "web"), not(test)))]
                    {
                        let delta_js =
                            serde_json::to_string(&delta_px).unwrap_or_else(|_| "0".to_string());
                        let _ = document::eval(&format!("window.scrollBy(0, {delta_js});"));
                    }
                }
            }
        }
    }));

    // Direct 1-hop `range_memo` subscribed directly to `total_items`,
    // `heights_guard`, and `scroll_state`:
    // 1. When `total_items` shrinks synchronously (e.g., feed switch, refresh,
    //    Page-1 cap, or memory trim), `range_memo.dirty` flips synchronously
    //    so `range_memo.read()` recomputes immediately in bounds during the
    //    same render (unlike a chained 2-hop memo).
    // 2. When only spacer heights change while `start..end` stays identical,
    //    `Memo<Range<usize>>`'s equality check skips notifying `FeedListBody`.
    // 3. Shares `cached_window` with `slice_memo` so `compute_scroll_window_with_heights`
    //    and `last_start` hysteresis execute once instead of twice.
    let last_start_for_range = Rc::clone(&last_start);
    let heights_for_range = Rc::clone(&measured_heights);
    let cached_for_range = Rc::clone(&cached_window);
    let range_memo = use_memo(use_reactive!(|total_items| {
        let heights_rev = heights_guard.track();
        let (scroll_y, viewport_h, measured_h) = *scroll_state.read();
        resolve_cached_window_slice(
            WindowComputeArgs {
                total_items,
                heights_rev,
                scroll_y,
                viewport_h,
                measured_h,
                cfg,
            },
            &last_start_for_range,
            &heights_for_range.borrow(),
            &cached_for_range,
        )
        .range()
    }));

    // Direct 1-hop `slice_memo` for spacer leaves and `use_windowed_list_scoped`.
    let last_start_for_memo = Rc::clone(&last_start);
    let heights_for_memo = Rc::clone(&measured_heights);
    let cached_for_memo = Rc::clone(&cached_window);
    let slice_memo = use_memo(use_reactive!(|total_items| {
        let heights_rev = heights_guard.track();
        let (scroll_y, viewport_h, measured_h) = *scroll_state.read();
        resolve_cached_window_slice(
            WindowComputeArgs {
                total_items,
                heights_rev,
                scroll_y,
                viewport_h,
                measured_h,
                cfg,
            },
            &last_start_for_memo,
            &heights_for_memo.borrow(),
            &cached_for_memo,
        )
    }));

    // Incrementally observe newly mounted `.nb-virtual-item` elements whenever
    // the visible slice changes on web (without disconnecting existing ones).
    #[cfg(feature = "web")]
    {
        let ro_for_rebind = Rc::clone(&resize_observer);
        let ro_gen_for_rebind = Rc::clone(&ro_gen);
        let cid_for_rebind = container_id;
        use_effect(move || {
            let _r = range_memo.read();
            let generation = ro_gen_for_rebind.get();
            if generation != 0
                && let Some(ref observer) = *ro_for_rebind.borrow()
            {
                observe_new_mounted_items_web(observer, generation, cid_for_rebind.as_deref());
            }
        });
    }

    #[cfg(all(not(feature = "web"), test))]
    let _ = container_id;

    (range_memo, slice_memo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_lists_render_unwindowed_without_spacers() {
        let s = compute_scroll_window(40, 1200.0, 900.0, 0, WindowConfig::HOME_FEED);
        assert_eq!(s.range(), 0..40);
        assert_eq!(s.top_spacer_px, 0.0);
        assert_eq!(s.bottom_spacer_px, 0.0);
        assert!(!s.is_windowed(40));

        let sf = compute_scroll_window(48, 1200.0, 900.0, 0, WindowConfig::FEED);
        assert_eq!(sf.range(), 0..48);
        assert!(!sf.is_windowed(48));
    }

    #[test]
    fn deep_list_bounds_mounted_nodes_and_computes_spacers() {
        // 400 items scrolled ~56,000px down (~item 200 at 280px/item)
        let s = compute_scroll_window(400, 56_000.0, 900.0, 0, WindowConfig::FEED);
        assert_eq!(s.end - s.start, 40);
        assert_eq!(s.start, 190); // 200 - 10 overscan
        assert_eq!(s.end, 230);
        assert_eq!(s.top_spacer_px, 190.0 * 280.0);
        assert_eq!(s.bottom_spacer_px, 170.0 * 280.0);
        assert!(s.is_windowed(400));

        let home = compute_scroll_window(400, 56_000.0, 900.0, 0, WindowConfig::HOME_FEED);
        assert_eq!(home.end - home.start, 34);
        assert_eq!(home.start, 190); // 200 - 10 overscan
        assert_eq!(home.end, 224);
        assert!(home.is_windowed(400));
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
        assert_eq!(s.start, 40); // 50 - 10 overscan
        assert_eq!(s.end, 80);
        // Exact prefix sum of items 0..40 (each 600px)
        assert_eq!(s.top_spacer_px, 40.0 * 600.0);
        // Exact suffix sum: 10 remaining 600px items (40..50) are inside window,
        // so 80..300 are all 220 * 280px.
        assert_eq!(s.bottom_spacer_px, 220.0 * 280.0);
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
        // Currently anchored at start=100; desired_start=103 (< hysteresis 6)
        let s = compute_scroll_window(400, 113.0 * 280.0, 900.0, 100, cfg);
        assert_eq!(s.start, 100);
        // Jump by >= 6 items triggers shift
        let s2 = compute_scroll_window(400, 118.0 * 280.0, 900.0, 100, cfg);
        assert_eq!(s2.start, 108);
    }

    #[test]
    fn clamps_cleanly_at_top_and_bottom_boundaries() {
        let cfg = WindowConfig::FEED;
        let top = compute_scroll_window(300, 0.0, 900.0, 5, cfg);
        assert_eq!(top.range(), 0..40);
        assert_eq!(top.top_spacer_px, 0.0);

        let bottom = compute_scroll_window(300, 999_999.0, 900.0, 255, cfg);
        assert_eq!(bottom.range(), 260..300);
        assert_eq!(bottom.bottom_spacer_px, 0.0);
    }

    #[test]
    fn tall_viewport_preserves_overscan_above_max_rendered() {
        // Ultra-tall 4K portrait monitor (8,400px -> ~30 visible items at 280px)
        // exceeds HOME_FEED.max_rendered (34) once 10-card overscan is added.
        let s = compute_scroll_window(200, 28_000.0, 8_400.0, 0, WindowConfig::HOME_FEED);
        assert!(s.end - s.start >= 40);
    }

    #[test]
    fn stabilize_average_height_quantizes_and_locks_after_16_samples() {
        // Below 4 samples: use fallback.
        assert_eq!(stabilize_average_height(3, 310.0, None, 280.0), (280.0, None));
        // 4..15 samples: quantized to 16px, not yet locked.
        assert_eq!(stabilize_average_height(8, 310.0, None, 280.0), (304.0, None));
        // >= 16 samples: locks at quantized value.
        assert_eq!(
            stabilize_average_height(16, 310.0, None, 280.0),
            (304.0, Some(304.0))
        );
        // Minor drift <= 24px keeps locked height stable (no spacer jitter).
        assert_eq!(
            stabilize_average_height(24, 322.0, Some(304.0), 280.0),
            (304.0, Some(304.0))
        );
        // Substantial drift > 24px updates the lock.
        assert_eq!(
            stabilize_average_height(30, 350.0, Some(304.0), 280.0),
            (352.0, Some(352.0))
        );
    }

    #[test]
    fn above_viewport_height_delta_compensates_only_strictly_above() {
        assert_eq!(above_viewport_height_delta(5, 10, Some(200.0), 320.0, 1200.0), 120.0);
        // At scroll_y == 0: never shift.
        assert_eq!(above_viewport_height_delta(5, 10, Some(200.0), 320.0, 0.0), 0.0);
        // At or below first_visible: never shift.
        assert_eq!(above_viewport_height_delta(10, 10, Some(200.0), 320.0, 1200.0), 0.0);
        // Sub-2px noise ignored.
        assert_eq!(above_viewport_height_delta(5, 10, Some(200.0), 201.0, 1200.0), 0.0);
        // Missing previous height: no delta.
        assert_eq!(above_viewport_height_delta(5, 10, None, 320.0, 1200.0), 0.0);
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

    /// Regression test for the synchronous shrink panic:
    /// when `total_items` shrinks from > `activation_threshold` (e.g. 45 ->
    /// windowed `0..34`) down to `25` in one synchronous render, the 1-hop
    /// `range` memo in `use_windowed_list_split` MUST recompute synchronously
    /// in bounds (`0..25`) and never return a stale `0..34` range.
    #[cfg(not(feature = "web"))]
    #[test]
    fn split_window_recomputes_synchronously_when_list_shrinks() {
        use std::cell::RefCell;

        thread_local! {
            static SHRINK_LEN: RefCell<Option<Signal<usize>>> = const { RefCell::new(None) };
            static OBSERVED_RANGES: RefCell<Vec<Range<usize>>> = const { RefCell::new(Vec::new()) };
        }
        OBSERVED_RANGES.with(|r| r.borrow_mut().clear());

        #[component]
        fn ShrinkFixture() -> Element {
            let len_sig = use_signal(|| 45usize);
            SHRINK_LEN.with(|slot| *slot.borrow_mut() = Some(len_sig));
            let len = *len_sig.read();
            let items: Vec<usize> = (0..len).collect();
            let window = use_windowed_list_split(
                items.len(),
                items.first().map(|v| v.to_string()),
                None,
                WindowConfig::HOME_FEED,
            );
            let raw_range = window.range.read().clone();
            let clamped = window.clamped_range(items.len());
            // Both the raw 1-hop memo range AND clamped_range must be strictly in bounds.
            let _slice = &items[raw_range.clone()];
            let _clamped_slice = &items[clamped];
            OBSERVED_RANGES.with(|r| r.borrow_mut().push(raw_range));
            rsx! { div { "{items.len()}" } }
        }

        let mut dom = VirtualDom::new(ShrinkFixture);
        let _ = dom.rebuild_to_vec();

        // Synchronously shrink 45 -> 25 (reproducing `range end index 34 out of range for slice of length 25`).
        SHRINK_LEN.with(|slot| {
            let mut sig = slot.borrow().expect("signal initialized");
            sig.set(25);
        });
        let _ = dom.render_immediate_to_vec();

        OBSERVED_RANGES.with(|r| {
            let ranges = r.borrow();
            assert_eq!(ranges.as_slice(), &[0..34, 0..25]);
        });
    }

    #[test]
    fn height_cache_maintains_exact_incremental_average() {
        let mut cache = HeightCache::new();
        assert_eq!(cache.average(), None);
        cache.insert(0, 100.0);
        cache.insert(1, 200.0);
        cache.insert(2, 300.0);
        assert_eq!(cache.average(), Some(200.0));

        // Updating an existing index replaces its prior contribution.
        cache.insert(1, 500.0);
        assert_eq!(cache.average(), Some(300.0));

        // Out-of-range heights are ignored.
        cache.insert(3, 10.0);
        cache.insert(4, 9999.0);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.average(), Some(300.0));

        // Prepending shifts indices and drops out-of-bounds tail entries.
        cache.shift_on_prepend(2, 4);
        assert_eq!(cache.peek(2), Some(100.0));
        assert_eq!(cache.peek(3), Some(500.0));
        assert_eq!(cache.peek(4), None);
        assert_eq!(cache.average(), Some(300.0));

        cache.clear();
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.average(), None);
    }

    #[test]
    fn single_pass_window_cache_returns_identical_slice_for_both_memos() {
        let heights = HeightCache::new();
        let last_start = Cell::new(0usize);
        let cache = RefCell::new(None);
        let cfg = WindowConfig::HOME_FEED;

        let args = WindowComputeArgs {
            total_items: 200,
            heights_rev: 1,
            scroll_y: 5_600.0,
            viewport_h: 900.0,
            measured_h: 280.0,
            cfg,
        };
        let first = resolve_cached_window_slice(args, &last_start, &heights, &cache);
        let saved_start = last_start.get();
        let second = resolve_cached_window_slice(args, &last_start, &heights, &cache);
        assert_eq!(first, second);
        assert_eq!(last_start.get(), saved_start);
        assert!(first.start > 0);
    }
}
