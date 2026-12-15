//! Per-relay and per-scope EOSE & activity tracking.
//!
//! Fed directly from the single [`crate::stores::notification_dispatcher::NotificationDispatcher`]
//! funnel (zero extra `client.notifications()` broadcast receivers or background
//! threads). Both native and WASM share the exact same bounded maps.

use nostr_sdk::client::Client;
use nostr_sdk::prelude::{RelayUrl, SubscriptionId, Timestamp};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

const SINCE_BUFFER_SECS: u64 = 120;
const MAX_EOSE_RELAYS: usize = 512;
const MAX_SCOPE_ENTRIES: usize = 256;

#[derive(Default)]
struct EoseTrackerInner {
    /// Global per-relay last-activity timestamp (used for zombie-socket
    /// detection in `revive_stale_pool` and legacy `get_min_since`).
    eose_map: HashMap<String, u64>,
    /// Per-scope (e.g. feed view or subscription id) per-relay EOSE map so one
    /// short-lived or sparse scope cannot poison another scope's `since`.
    scope_map: HashMap<String, HashMap<String, u64>>,
}

impl EoseTrackerInner {
    fn touch_relay(&mut self, relay_url: &str, now: u64, insert_if_missing: bool) {
        if let Some(ts) = self.eose_map.get_mut(relay_url) {
            if now > *ts {
                *ts = now;
            }
            return;
        }
        if !insert_if_missing {
            return;
        }
        if self.eose_map.len() >= MAX_EOSE_RELAYS {
            // Evict the oldest 128 entries to keep memory strictly bounded on
            // both native and WASM.
            let mut by_ts: Vec<(String, u64)> = self
                .eose_map
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect();
            by_ts.sort_by_key(|(_, ts)| *ts);
            for (k, _) in by_ts.into_iter().take(128) {
                self.eose_map.remove(&k);
            }
        }
        self.eose_map.insert(relay_url.to_string(), now);
    }
}

pub struct EoseTracker {
    inner: Mutex<EoseTrackerInner>,
}

static EOSE_TRACKER: LazyLock<EoseTracker> = LazyLock::new(|| EoseTracker {
    inner: Mutex::new(EoseTrackerInner::default()),
});

impl EoseTracker {
    /// Kept for initialization call-site compatibility. EOSE and event-activity
    /// updates are driven directly by [`crate::stores::notification_dispatcher::NotificationDispatcher`]
    /// with no dedicated background thread or second notification stream.
    pub fn init(_client: Arc<Client>) {
        let _ = &*EOSE_TRACKER;
    }

    /// Record an `EOSE` frame observed by `NotificationDispatcher` for
    /// `(relay_url, sub_id)`.
    pub fn record_eose(relay_url: &RelayUrl, sub_id: &SubscriptionId) {
        let now = Timestamp::from(crate::platform::timestamp::now_secs()).as_secs();
        let relay_str = relay_url.to_string();
        {
            let mut guard = EOSE_TRACKER.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.touch_relay(&relay_str, now, true);
            let scope = sub_id.as_str().to_string();
            let scope_entry = guard.scope_map.entry(scope).or_default();
            scope_entry
                .entry(relay_str)
                .and_modify(|ts| {
                    if now > *ts {
                        *ts = now;
                    }
                })
                .or_insert(now);
            if guard.scope_map.len() > MAX_SCOPE_ENTRIES
                && let Some(evict) = guard.scope_map.keys().next().cloned()
            {
                guard.scope_map.remove(&evict);
            }
        }
        crate::stores::subscription_coordinator::record_subscription_eose(
            sub_id,
            relay_url.clone(),
            now,
        );
    }

    /// Record live event activity (`ClientNotification::Event` or raw
    /// `RelayMessage::Event`) observed by `NotificationDispatcher` so
    /// zombie-socket detection sees replayed/persisted events too.
    pub fn record_event_activity(relay_url: &RelayUrl) {
        let now = Timestamp::from(crate::platform::timestamp::now_secs()).as_secs();
        let mut guard = EOSE_TRACKER.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.touch_relay(relay_url.as_str(), now, true);
    }

    pub fn get_min_since() -> Option<u64> {
        let map = EOSE_TRACKER.inner.lock().unwrap_or_else(|e| e.into_inner());
        if map.eose_map.is_empty() {
            return None;
        }
        let read_relays: std::collections::HashSet<String> =
            if dioxus::core::Runtime::try_current().is_some() {
                crate::stores::relay::get_read_relays()
                    .into_iter()
                    .map(|u| crate::utils::relay::normalize_known_relay_url(&u))
                    .collect()
            } else {
                std::collections::HashSet::new()
            };
        let scoped_min = if !read_relays.is_empty() {
            map.eose_map
                .iter()
                .filter(|(url, _)| {
                    read_relays.contains(&crate::utils::relay::normalize_known_relay_url(url))
                })
                .map(|(_, ts)| *ts)
                .min()
        } else {
            None
        };
        scoped_min
            .or_else(|| map.eose_map.values().copied().min())
            .map(|ts| ts.saturating_sub(SINCE_BUFFER_SECS))
    }

    /// Last-heard-from time (unix secs) for a relay — its most recent EOSE
    /// or received event — if the tracker has ever recorded one.
    pub fn get_last_activity(relay_url: &str) -> Option<u64> {
        let map = EOSE_TRACKER.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.eose_map.get(relay_url).copied()
    }

    /// Record an EOSE timestamp for an explicit logical scope (e.g. a feed tab
    /// or subscription ID) and relay URL.
    #[allow(dead_code)]
    pub fn record_scope_eose(scope: &str, relay_url: &str, ts: u64) {
        let mut guard = EOSE_TRACKER.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.scope_map.entry(scope.to_string()).or_default();
        entry
            .entry(relay_url.to_string())
            .and_modify(|cur| {
                if ts > *cur {
                    *cur = ts;
                }
            })
            .or_insert(ts);
    }

    /// Per-scope, per-relay buffered `since` timestamp (`ts - SINCE_BUFFER_SECS`).
    #[allow(dead_code)]
    pub fn get_scope_since(scope: &str, relay_url: &str) -> Option<u64> {
        let guard = EOSE_TRACKER.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .scope_map
            .get(scope)
            .and_then(|m| m.get(relay_url))
            .map(|ts| ts.saturating_sub(SINCE_BUFFER_SECS))
    }

    /// Minimum buffered `since` across all relays that reached EOSE for `scope`.
    #[allow(dead_code)]
    pub fn get_scope_min_since(scope: &str) -> Option<u64> {
        let guard = EOSE_TRACKER.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .scope_map
            .get(scope)
            .and_then(|m| m.values().min())
            .map(|ts| ts.saturating_sub(SINCE_BUFFER_SECS))
    }

    /// Drop tracked EOSE timestamps for a single scope.
    #[allow(dead_code)]
    pub fn clear_scope(scope: &str) {
        let mut guard = EOSE_TRACKER.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.scope_map.remove(scope);
    }

    /// Clear all per-scope EOSE timestamps (session boundary).
    pub fn clear_all_scopes() {
        let mut guard = EOSE_TRACKER.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.scope_map.clear();
    }
}
