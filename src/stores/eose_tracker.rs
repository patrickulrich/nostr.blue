use nostr_sdk::prelude::*;
use nostr_sdk::client::{Client};
use nostr_sdk::prelude::{RelayMessage};

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

const SINCE_BUFFER_SECS: u64 = 120;

struct EoseTrackerInner {
    /// Global per-relay last-activity timestamp (used for zombie-socket
    /// detection in `revive_stale_pool` and legacy `get_min_since`).
    eose_map: HashMap<String, u64>,
    /// Per-scope (e.g. feed view or subscription id) per-relay EOSE map so one
    /// short-lived or sparse scope cannot poison another scope's `since`.
    scope_map: HashMap<String, HashMap<String, u64>>,
}

pub struct EoseTracker {
    inner: Arc<Mutex<EoseTrackerInner>>,
}

static EOSE_TRACKER: OnceLock<EoseTracker> = OnceLock::new();

impl EoseTracker {
    pub fn init(_client: Arc<Client>) {
        let tracker = EoseTracker {
            inner: Arc::new(Mutex::new(EoseTrackerInner {
                eose_map: HashMap::new(),
                scope_map: HashMap::new(),
            })),
        };
        let _ = EOSE_TRACKER.set(tracker);

        let inner = EOSE_TRACKER.get().unwrap().inner.clone();

        #[cfg(not(target_arch = "wasm32"))]
        {
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("eose tracker runtime");

                rt.block_on(async move {
                    // Outer re-read loop: the client is rebuilt on login/logout.
                    // When the old client shuts down its notification stream
                    // ends; re-read `get_client()` and continue with the new
                    // client instead of exiting.
                    loop {
                        let generation = crate::stores::nostr_client::client_generation();
                        let Some(client) =
                            crate::stores::nostr_client::get_client()
                        else {
                            crate::platform::timer::sleep_ms(1000).await;
                            continue;
                        };
                        let mut notifications = client.notifications();
                        loop {
                            match notifications.next().await {
                                Some(ClientNotification::Message {
                                    relay_url,
                                    message,
                                }) if matches!(message.as_ref(), RelayMessage::EndOfStoredEvents(_)) => {
                                    let now = Timestamp::now().as_secs();
                                    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                                    guard
                                        .eose_map
                                        .entry(relay_url.to_string())
                                        .and_modify(|ts| {
                                            if now > *ts {
                                                *ts = now;
                                            }
                                        })
                                        .or_insert(now);
                                    if let RelayMessage::EndOfStoredEvents(sub_id) = message.as_ref() {
                                        let scope = sub_id.as_str().to_string();
                                        let scope_entry = guard.scope_map.entry(scope).or_default();
                                        scope_entry
                                            .entry(relay_url.to_string())
                                            .and_modify(|ts| {
                                                if now > *ts {
                                                    *ts = now;
                                                }
                                            })
                                            .or_insert(now);
                                        // Cap tracked sub_id scopes to prevent unbounded growth.
                                        if guard.scope_map.len() > 256 {
                                            if let Some(evict) = guard.scope_map.keys().next().cloned() {
                                                guard.scope_map.remove(&evict);
                                            }
                                        }
                                    }
                                }
                                Some(ClientNotification::Event { relay_url, .. }) => {
                                    let now = Timestamp::now().as_secs();
                                    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                                    if let Some(ts) = guard.eose_map.get_mut(relay_url.as_str()) {
                                        if now > *ts {
                                            *ts = now;
                                        }
                                    }
                                }
                                Some(ClientNotification::Shutdown) => break,
                                // Stream ended (client shut down / dropped).
                                None => {
                                    log::info!("eose_tracker: notification stream ended, re-reading client");
                                    break;
                                }
                                Some(_) => {}
                            }
                        }
                        crate::stores::nostr_client::wait_for_client_rebuild(generation).await;
                    }
                });
            });
        }

        #[cfg(target_arch = "wasm32")]
        {
        crate::platform::spawn::spawn_local_catch_unwind("eose_tracker", async move {
            // Outer re-read loop: the client is rebuilt on login/logout. When
            // the old client shuts down its notification stream ends; re-read
            // `get_client()` and continue with the new client.
            loop {
                let generation = crate::stores::nostr_client::client_generation();
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    crate::platform::timer::sleep_ms(1000).await;
                    continue;
                };
                let mut notifications = client.notifications();
                loop {
                    match notifications.next().await {
                        Some(ClientNotification::Message {
                            relay_url,
                            message,
                        }) => {
                            if !matches!(
                                message.as_ref(),
                                RelayMessage::EndOfStoredEvents(_)
                            ) {
                                continue;
                            }
                            let now = Timestamp::now().as_secs();
                            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                            guard
                                .eose_map
                                .entry(relay_url.to_string())
                                .and_modify(|ts| {
                                    if now > *ts {
                                        *ts = now;
                                    }
                                })
                                .or_insert(now);
                            if let RelayMessage::EndOfStoredEvents(sub_id) = message.as_ref() {
                                let scope = sub_id.as_str().to_string();
                                let scope_entry = guard.scope_map.entry(scope).or_default();
                                scope_entry
                                    .entry(relay_url.to_string())
                                    .and_modify(|ts| {
                                        if now > *ts {
                                            *ts = now;
                                        }
                                    })
                                    .or_insert(now);
                                if guard.scope_map.len() > 256 {
                                    if let Some(evict) = guard.scope_map.keys().next().cloned() {
                                        guard.scope_map.remove(&evict);
                                    }
                                }
                            }
                        }
                        Some(ClientNotification::Event { relay_url, .. }) => {
                            let now = Timestamp::now().as_secs();
                            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(ts) = guard.eose_map.get_mut(relay_url.as_str()) {
                                if now > *ts {
                                    *ts = now;
                                }
                            }
                            if guard.eose_map.len() > 512 {
                                // Evict the oldest 128 entries to keep memory bounded.
                                let mut by_ts: Vec<(String, u64)> = guard
                                    .eose_map
                                    .iter()
                                    .map(|(k, v)| (k.clone(), *v))
                                    .collect();
                                by_ts.sort_by_key(|(_, ts)| *ts);
                                for (k, _) in by_ts.into_iter().take(128) {
                                    guard.eose_map.remove(&k);
                                }
                            }
                        }
                        Some(ClientNotification::Shutdown) => break,
                        // Stream ended (client shut down / dropped).
                        None => {
                            log::info!("eose_tracker: notification stream ended, re-reading client");
                            break;
                        }
                    }
                }
                crate::stores::nostr_client::wait_for_client_rebuild(generation).await;
            }
        });
        }
    }

    pub fn get_min_since() -> Option<u64> {
        EOSE_TRACKER.get().and_then(|t| {
            let map = t.inner.lock().unwrap_or_else(|e| e.into_inner());
            let read_relays: std::collections::HashSet<String> =
                crate::stores::relay::get_read_relays()
                    .into_iter()
                    .map(|u| crate::utils::relay::normalize_known_relay_url(&u))
                    .collect();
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
        })
    }


    /// Last-heard-from time (unix secs) for a relay — its most recent EOSE
    /// or received event — if the tracker has ever recorded one.
    ///
    /// Used by the page-wake pool revival (`relay::connection::revive_stale_pool`)
    /// to detect zombie sockets: on web (WASM) the SDK cannot ping
    /// (`PingTracker` is a stub on wasm32), so a socket dropped without a
    /// close frame — OS sleep, NAT timeout — looks `Connected` forever while
    /// delivering nothing. A relay that is `Connected` but silent for many
    /// minutes is the signature of exactly that.
    pub fn get_last_activity(relay_url: &str) -> Option<u64> {
        EOSE_TRACKER.get().and_then(|t| {
            let map = t.inner.lock().unwrap_or_else(|e| e.into_inner());
            map.eose_map.get(relay_url).copied()
        })
    }

    /// Record an EOSE timestamp for an explicit logical scope (e.g. a feed tab
    /// or subscription ID) and relay URL.
    #[allow(dead_code)]
    pub fn record_scope_eose(scope: &str, relay_url: &str, ts: u64) {
        if let Some(t) = EOSE_TRACKER.get() {
            let mut guard = t.inner.lock().unwrap_or_else(|e| e.into_inner());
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
    }

    /// Per-scope, per-relay buffered `since` timestamp (`ts - SINCE_BUFFER_SECS`).
    #[allow(dead_code)]
    pub fn get_scope_since(scope: &str, relay_url: &str) -> Option<u64> {
        EOSE_TRACKER.get().and_then(|t| {
            let guard = t.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .scope_map
                .get(scope)
                .and_then(|m| m.get(relay_url))
                .map(|ts| ts.saturating_sub(SINCE_BUFFER_SECS))
        })
    }

    /// Minimum buffered `since` across all relays that reached EOSE for `scope`.
    #[allow(dead_code)]
    pub fn get_scope_min_since(scope: &str) -> Option<u64> {
        EOSE_TRACKER.get().and_then(|t| {
            let guard = t.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .scope_map
                .get(scope)
                .and_then(|m| m.values().min())
                .map(|ts| ts.saturating_sub(SINCE_BUFFER_SECS))
        })
    }

    /// Drop tracked EOSE timestamps for a single scope.
    #[allow(dead_code)]
    pub fn clear_scope(scope: &str) {
        if let Some(t) = EOSE_TRACKER.get() {
            let mut guard = t.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.scope_map.remove(scope);
        }
    }

    /// Clear all per-scope EOSE timestamps (session boundary).
    pub fn clear_all_scopes() {
        if let Some(t) = EOSE_TRACKER.get() {
            let mut guard = t.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.scope_map.clear();
        }
    }
}
