use dioxus::prelude::*;
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Debug, Default)]
pub struct ScrollAnchor {
    pub scroll_y: f64,
    pub feed_type_label: String,
    pub is_set: bool,
    /// Number of items that were loaded in `feed_state` when leaving Home so
    /// Back navigation can hydrate enough cached index entries to land on the
    /// exact saved `scroll_y` without enlarging fresh-boot initial loads.
    pub min_items_to_restore: usize,
}

pub static HOME_SCROLL_ANCHOR: GlobalSignal<ScrollAnchor> = Signal::global(ScrollAnchor::default);

/// Cap on remembered routes. A scroll position is a best-effort restore
/// hint, so the least-recently-saved route is forgotten first: the active
/// route (saved as it scrolls) and recently left ones survive.
pub const MAX_SCROLL_POSITIONS: usize = 200;

/// Scroll offsets per route key, bounded to [`MAX_SCROLL_POSITIONS`].
#[derive(Clone, Debug, Default)]
pub struct ScrollPositions {
    positions: HashMap<String, f64>,
    /// Keys, least- to most-recently saved.
    order: VecDeque<String>,
}

impl ScrollPositions {
    /// Remember (or refresh) the offset of `route_key`, evicting the
    /// least-recently-saved routes once the cap is exceeded.
    pub fn save(&mut self, route_key: &str, y: f64) {
        if self.positions.insert(route_key.to_string(), y).is_none() {
            self.order.push_back(route_key.to_string());
        } else {
            self.order.retain(|key| key != route_key);
            self.order.push_back(route_key.to_string());
        }
        while self.positions.len() > MAX_SCROLL_POSITIONS {
            if let Some(evicted) = self.order.pop_front() {
                self.positions.remove(&evicted);
            }
        }
    }

    /// The remembered offset of `route_key`, if any.
    pub fn get(&self, route_key: &str) -> Option<f64> {
        self.positions.get(route_key).copied()
    }

    /// Number of routes remembered (the bound is observable by tests only).
    #[cfg(test)]
    pub fn route_count(&self) -> usize {
        self.positions.len()
    }
}

pub static SCROLL_POSITIONS: GlobalSignal<ScrollPositions> =
    Signal::global(ScrollPositions::default);

/// Scroll target for the incoming route, set by the Layout on every
/// navigation: `Some(0.0)` for a forward push, `Some(saved_y)` for a Back
/// (popstate) navigation. Synchronous routes (the feed) consume it
/// immediately via `set_scroll_y`. Async viewers that mount a spinner before
/// their content loads (e.g. `NoteViewer`) peek + apply + clear it once their
/// content has painted, so the scroll lands on the laid-out DOM rather than
/// the spinner. Read with `.peek()` inside effects to avoid subscribing.
pub static PENDING_SCROLL_TARGET: GlobalSignal<Option<f64>> = Signal::global(|| None);

pub fn save_scroll(route_key: &str, y: f64) {
    SCROLL_POSITIONS.with_mut(|positions| positions.save(route_key, y));
}

pub fn get_scroll(route_key: &str) -> Option<f64> {
    SCROLL_POSITIONS.peek().get(route_key)
}

pub async fn setup_scroll_tracker() {
    let _ = document::eval(r#"
        if (!window.__nostrBlueScrollReady) {
            window.__nostrBlueLastScrollY = 0;
            window.addEventListener("scroll", () => {
                window.__nostrBlueLastScrollY = window.scrollY;
            }, { passive: true });
            window.__nostrBlueScrollReady = true;
        }
    "#).await;
}

pub async fn get_tracked_scroll_y() -> f64 {
    document::eval("return window.__nostrBlueLastScrollY || 0")
        .await
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
}

pub async fn setup_popstate_flag() {
    let _ = document::eval(r#"
        if (!window.__nostrBluePopstateReady) {
            window.__nostrBlueWasPopstate = false;
            window.addEventListener("popstate", () => {
                window.__nostrBlueWasPopstate = true;
            });
            window.__nostrBluePopstateReady = true;
        }
    "#).await;
}

pub async fn was_popstate_nav() -> bool {
    document::eval("return window.__nostrBlueWasPopstate === true")
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub async fn clear_popstate_flag() {
    let _ = document::eval("window.__nostrBlueWasPopstate = false").await;
}

#[allow(dead_code)]
pub async fn get_scroll_y() -> f64 {
    let result = document::eval("return window.scrollY").await;
    result.ok().and_then(|v| v.as_f64()).unwrap_or(0.0)
}

pub async fn set_scroll_y(y: f64) {
    let _ = document::eval(&format!("window.scrollTo(0, {})", y as i64)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(index: usize) -> String {
        format!("/note/{index}")
    }

    /// Pure value type: no Dioxus runtime needed.
    #[test]
    fn scroll_positions_forget_the_least_recently_saved_route_first() {
        let mut positions = ScrollPositions::default();
        for index in 0..=MAX_SCROLL_POSITIONS {
            positions.save(&route(index), index as f64);
        }
        // One over the cap: the first route saved is the one forgotten.
        assert_eq!(positions.route_count(), MAX_SCROLL_POSITIONS);
        assert_eq!(positions.get(&route(0)), None);
        assert_eq!(positions.get(&route(1)), Some(1.0));
        assert_eq!(
            positions.get(&route(MAX_SCROLL_POSITIONS)),
            Some(MAX_SCROLL_POSITIONS as f64)
        );

        // Re-saving an existing route makes it the most recent: it survives
        // the next eviction, which takes the next-oldest route instead.
        positions.save(&route(1), 111.0);
        positions.save(&route(MAX_SCROLL_POSITIONS + 1), 7.0);
        assert_eq!(positions.route_count(), MAX_SCROLL_POSITIONS);
        assert_eq!(positions.get(&route(1)), Some(111.0));
        assert_eq!(positions.get(&route(2)), None);
        assert_eq!(positions.get(&route(MAX_SCROLL_POSITIONS + 1)), Some(7.0));
    }
}
