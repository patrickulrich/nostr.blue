#![cfg_attr(feature = "native", allow(dead_code))] // Native nostrdb worker API surface

#[cfg(feature = "native")]
#[allow(clippy::type_complexity)]
pub mod commands;
#[cfg(feature = "native")]
pub mod policy_db;
#[cfg(feature = "native")]
pub mod queries;
#[cfg(feature = "native")]
pub mod subscriptions;
#[cfg(feature = "native")]
pub mod unknown_ids;
#[cfg(feature = "native")]
#[allow(clippy::type_complexity)]
pub mod worker;

#[cfg(feature = "native")]
#[allow(unused_imports)]
pub use worker::{start_ndb_worker, take_event_receiver};

use nostr_ndb::NdbDatabase;
use std::sync::OnceLock;

#[cfg(feature = "native")]
use lru::LruCache;

#[cfg(feature = "native")]
use nostr::event::{EventId, Kind};

#[cfg(feature = "native")]
use std::num::NonZeroUsize;

#[cfg(feature = "native")]
use dioxus::prelude::*;

#[cfg(feature = "native")]
pub static NDB_LIVE_EVENTS: GlobalSignal<Vec<nostr::event::Event>> = Signal::global(Vec::new);

#[cfg(feature = "native")]
static RAW_NDB: OnceLock<NdbDatabase> = OnceLock::new();

#[cfg(feature = "native")]
pub fn get_ndb() -> Option<&'static NdbDatabase> {
    RAW_NDB.get()
}

#[cfg(feature = "native")]
pub fn set_ndb(db: NdbDatabase) -> Result<(), NdbDatabase> {
    RAW_NDB.set(db)
}

#[cfg(feature = "native")]
pub fn start_ndb_event_processor() {
    use crate::stores::ndb::commands::NdbEvent;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_GEN: AtomicU64 = AtomicU64::new(1);
    static RUNNING_GEN: AtomicU64 = AtomicU64::new(0);

    struct NdbEventProcessorGuard {
        my_gen: u64,
        receiver: Option<tokio::sync::mpsc::UnboundedReceiver<NdbEvent>>,
    }

    impl Drop for NdbEventProcessorGuard {
        fn drop(&mut self) {
            // Return the receiver BEFORE clearing `RUNNING_GEN` so any next
            // `VirtualDom` winning the latch immediately finds `Some(rx)` (`W3-P1-03`).
            if let Some(rx) = self.receiver.take() {
                worker::put_event_receiver(rx);
            }
            let _ = RUNNING_GEN.compare_exchange(
                self.my_gen,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
    }

    let mut my_gen = NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    if my_gen == 0 {
        my_gen = NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    }
    if RUNNING_GEN
        .compare_exchange(0, my_gen, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    let receiver = match take_event_receiver() {
        Some(rx) => rx,
        None => {
            let _ = RUNNING_GEN.compare_exchange(my_gen, 0, Ordering::SeqCst, Ordering::SeqCst);
            log::warn!("NDB event receiver already taken");
            return;
        }
    };

    let mut guard = NdbEventProcessorGuard {
        my_gen,
        receiver: Some(receiver),
    };

    crate::platform::spawn::spawn_forever_catch_unwind("ndb_event_processor", async move {
        let process_event = |event: NdbEvent, out: &mut Vec<nostr::event::Event>| {
            match event {
                NdbEvent::SubscriptionUpdated { key, new_notes } => {
                    for note_data in new_notes {
                        match crate::stores::ndb::queries::note_data_to_event(&note_data) {
                            Ok(e) => {
                                if crate::stores::ndb::policy_db::is_event_suppressed_by_policy(&e) {
                                    continue;
                                }
                                log::debug!(
                                    "NDB live event for subscription '{}': kind={}",
                                    key,
                                    note_data.kind
                                );
                                out.push(e);
                            }
                            Err(e) => {
                                log::warn!("Failed to convert NDB note to event: {}", e);
                            }
                        }
                    }
                }
            }
        };

        let Some(receiver) = guard.receiver.as_mut() else {
            return;
        };

        while let Some(first) = receiver.recv().await {
            let mut new_events = Vec::new();
            process_event(first, &mut new_events);
            while let Ok(next) = receiver.try_recv() {
                process_event(next, &mut new_events);
            }
            if !new_events.is_empty() {
                let mut live = NDB_LIVE_EVENTS.write();
                live.extend(new_events);
                if live.len() > 200 {
                    let excess = live.len() - 200;
                    live.drain(..excess);
                }
            }
        }
    });
}

#[cfg(feature = "native")]
pub fn drain_ndb_live_events() -> Vec<nostr::event::Event> {
    let mut live = NDB_LIVE_EVENTS.write();
    std::mem::take(&mut *live)
}

#[cfg(feature = "native")]
struct BridgeCache {
    lru: LruCache<[u8; 32], nostr::event::Event>,
    reply_index: std::collections::HashMap<[u8; 32], Vec<[u8; 32]>>,
}

#[cfg(feature = "native")]
static EVENT_BRIDGE_CACHE: std::sync::LazyLock<std::sync::Mutex<BridgeCache>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(BridgeCache {
            lru: LruCache::new(NonZeroUsize::new(10000).unwrap()),
            reply_index: std::collections::HashMap::new(),
        })
    });

#[cfg(feature = "native")]
fn index_etag_targets(event: &nostr::event::Event) -> Vec<[u8; 32]> {
    let mut targets: Vec<[u8; 32]> = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "e")
        .filter_map(|tag| {
            let hex = tag.content()?;
            let id = EventId::from_hex(hex).ok()?;
            Some(id.to_bytes())
        })
        .collect();
    // E10: Deduplicate `e` targets so duplicate tags on one event cannot bloat `reply_index`.
    targets.sort_unstable();
    targets.dedup();
    targets
}

#[cfg(feature = "native")]
fn insert_bridge_event(guard: &mut BridgeCache, event: &nostr::event::Event) {
    let targets = index_etag_targets(event);
    let event_id = event.id.to_bytes();
    let already_present = guard.lru.contains(&event_id);
    if let Some((evicted_id, evicted_event)) = guard.lru.push(event_id, event.clone())
        && evicted_id != event_id
    {
        let evicted_targets = index_etag_targets(&evicted_event);
        for target in &evicted_targets {
            if let Some(list) = guard.reply_index.get_mut(target) {
                list.retain(|id| id != &evicted_id);
                if list.is_empty() {
                    guard.reply_index.remove(target);
                }
            }
        }
    }
    if !already_present {
        for target in targets {
            let list = guard.reply_index.entry(target).or_default();
            if !list.contains(&event_id) {
                list.push(event_id);
            }
        }
    }
}

/// Clear `EVENT_BRIDGE_CACHE` on logout or database wipe so private/deleted
/// events never linger across sessions (`E10`).
#[cfg(feature = "native")]
pub fn clear_bridge_cache() {
    if let Ok(mut guard) = EVENT_BRIDGE_CACHE.lock() {
        guard.lru.clear();
        guard.reply_index.clear();
    }
}

#[cfg(feature = "native")]
pub fn cache_event(event: &nostr::event::Event) {
    if let Ok(mut guard) = EVENT_BRIDGE_CACHE.lock() {
        insert_bridge_event(&mut guard, event);
    }
}

/// Insert many events under ONE lock acquisition. The notification
/// dispatcher processes reconnect backfills of hundreds of events per
/// second; per-event locking starves main-thread readers contending on the
/// same mutex (std Mutex is not fair). Batching collapses N lock/unlock
/// cycles into one.
#[cfg(feature = "native")]
pub fn cache_events_batch(events: &[nostr::event::Event]) {
    if events.is_empty() {
        return;
    }
    let Ok(mut guard) = EVENT_BRIDGE_CACHE.lock() else {
        return;
    };
    for event in events {
        insert_bridge_event(&mut guard, event);
    }
}

#[cfg(feature = "native")]
pub fn get_cached_event(id: &[u8; 32]) -> Option<nostr::event::Event> {
    let ev = EVENT_BRIDGE_CACHE
        .lock()
        .ok()
        .and_then(|mut guard| guard.lru.get(id).cloned())?;
    if policy_db::is_event_suppressed_by_policy(&ev) {
        return None;
    }
    Some(ev)
}

#[cfg(feature = "native")]
pub fn get_cached_replies(event_id: &EventId, kinds: &[Kind]) -> Vec<nostr::event::Event> {
    let Ok(mut guard) = EVENT_BRIDGE_CACHE.lock() else {
        return Vec::new();
    };
    let parent_id = event_id.to_bytes();
    let Some(child_ids) = guard.reply_index.get(&parent_id).cloned() else {
        return Vec::new();
    };
    child_ids
        .into_iter()
        .filter_map(|id| {
            let event = guard.lru.get(&id).cloned()?;
            if policy_db::is_event_suppressed_by_policy(&event) {
                return None;
            }
            if !kinds.is_empty() && !kinds.contains(&event.kind) {
                return None;
            }
            Some(event)
        })
        .collect()
}
