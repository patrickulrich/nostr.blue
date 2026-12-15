use super::types::QueuedEvent;

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
mod web_idb {
    use super::QueuedEvent;
    use crate::platform::indexeddb::IdbKvDb;
    use std::cell::RefCell;
    use std::rc::Rc;

    const DB_NAME: &str = "nostr_blue_publish_queue";
    const DB_VERSION: u32 = 1;
    const STORE_NAME: &str = "queued_events";

    thread_local! {
        static QUEUE_DB: RefCell<Option<Rc<IdbKvDb>>> = const { RefCell::new(None) };
    }

    async fn get_db() -> Result<Rc<IdbKvDb>, String> {
        if let Some(existing) = QUEUE_DB.with(|cell| cell.borrow().clone()) {
            return Ok(existing);
        }
        let opened = Rc::new(IdbKvDb::open(DB_NAME, DB_VERSION, &[STORE_NAME], &[]).await?);
        QUEUE_DB.with(|cell| {
            let mut slot = cell.borrow_mut();
            if let Some(existing) = slot.as_ref() {
                existing.clone()
            } else {
                *slot = Some(opened.clone());
                opened
            }
        });
        Ok(QUEUE_DB
            .with(|cell| cell.borrow().clone())
            .expect("publish queue IndexedDB initialized"))
    }

    pub async fn add_queued_event(event: &QueuedEvent) -> Result<(), String> {
        let db = get_db().await?;
        db.put_json(STORE_NAME, &event.id, event).await
    }

    pub async fn get_all_queued_events() -> Result<Vec<QueuedEvent>, String> {
        let db = get_db().await?;
        let mut events = db.get_all_json::<QueuedEvent>(STORE_NAME).await?;
        events.sort_by_key(|e| e.created_at);
        Ok(events)
    }

    pub async fn remove_queued_event(event_id: &str) -> Result<(), String> {
        let db = get_db().await?;
        db.delete(STORE_NAME, event_id).await
    }

    pub async fn update_queued_event(event: &QueuedEvent) -> Result<(), String> {
        let db = get_db().await?;
        db.put_json(STORE_NAME, &event.id, event).await
    }

    pub async fn flush_pending_writes() {}
}

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
pub use web_idb::{
    add_queued_event, flush_pending_writes, get_all_queued_events, remove_queued_event,
    update_queued_event,
};

#[cfg(feature = "native")]
mod native {
    use super::QueuedEvent;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    /// Coalescing window for batching bursts of native queue status/removal
    /// writes into a single atomic `.json.tmp` → `publish_queue.json` rename.
    const BATCH_FLUSH_DELAY: Duration = Duration::from_millis(75);

    static FILE_LOCK: Mutex<()> = Mutex::new(());
    static QUEUE_CACHE: Mutex<Option<Vec<QueuedEvent>>> = Mutex::new(None);
    static DIRTY_GEN: AtomicU64 = AtomicU64::new(0);
    static FLUSHED_GEN: AtomicU64 = AtomicU64::new(0);
    static FLUSHER_RUNNING: AtomicBool = AtomicBool::new(false);

    fn queue_path() -> std::path::PathBuf {
        crate::platform::storage::data_dir()
            .join("nostr-blue")
            .join("publish_queue.json")
    }

    fn load_queue_from_disk() -> Vec<QueuedEvent> {
        let path = queue_path();
        match std::fs::read_to_string(&path) {
            Ok(contents) => serde_json::from_str(&contents).unwrap_or_else(|e| {
                log::warn!("Failed to parse publish_queue.json, starting fresh: {}", e);
                vec![]
            }),
            Err(_) => vec![],
        }
    }

    fn save_queue_to_disk(events: &[QueuedEvent]) -> Result<(), String> {
        let _file_guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = queue_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string(events).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn ensure_cache_loaded() -> Result<(), String> {
        let already_loaded = QUEUE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if already_loaded {
            return Ok(());
        }
        let loaded = tokio::task::spawn_blocking(|| {
            let _file_guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            load_queue_from_disk()
        })
        .await
        .map_err(|e| format!("publish queue load join error: {e}"))?;
        let mut cache = QUEUE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.is_none() {
            *cache = Some(loaded);
        }
        Ok(())
    }

    async fn flush_snapshot_once() -> Result<(), String> {
        let (target_gen, snapshot) = {
            let cache = QUEUE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let dirty_gen = DIRTY_GEN.load(Ordering::Acquire);
            if dirty_gen <= FLUSHED_GEN.load(Ordering::Acquire) {
                return Ok(());
            }
            let Some(ref list) = *cache else {
                return Ok(());
            };
            (dirty_gen, list.clone())
        };
        let res = tokio::task::spawn_blocking(move || save_queue_to_disk(&snapshot))
            .await
            .map_err(|e| format!("publish queue persist join error: {e}"))?;
        if res.is_ok() {
            FLUSHED_GEN.fetch_max(target_gen, Ordering::Release);
        }
        res
    }

    fn schedule_batched_flush() {
        if FLUSHER_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        crate::platform::spawn::spawn_forever_catch_unwind(
            "publish_queue_batched_flush",
            async move {
                loop {
                    crate::platform::timer::sleep(BATCH_FLUSH_DELAY).await;
                    if let Err(e) = flush_snapshot_once().await {
                        log::warn!("Batched publish_queue persistence flush failed: {e}");
                    }
                    if FLUSHED_GEN.load(Ordering::Acquire) >= DIRTY_GEN.load(Ordering::Acquire) {
                        FLUSHER_RUNNING.store(false, Ordering::Release);
                        // Re-check after releasing the running bit to close the race window.
                        if FLUSHED_GEN.load(Ordering::Acquire) < DIRTY_GEN.load(Ordering::Acquire)
                            && FLUSHER_RUNNING
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                        {
                            continue;
                        }
                        break;
                    }
                }
            },
        );
    }

    fn mutate_cache(f: impl FnOnce(&mut Vec<QueuedEvent>)) {
        {
            let mut cache = QUEUE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let list = cache.get_or_insert_with(Vec::new);
            f(list);
            DIRTY_GEN.fetch_add(1, Ordering::Release);
        }
        schedule_batched_flush();
    }

    pub async fn add_queued_event(event: &QueuedEvent) -> Result<(), String> {
        ensure_cache_loaded().await?;
        let event = event.clone();
        mutate_cache(|queue| {
            queue.retain(|e| e.id != event.id);
            queue.push(event);
        });
        Ok(())
    }

    pub async fn get_all_queued_events() -> Result<Vec<QueuedEvent>, String> {
        ensure_cache_loaded().await?;
        let mut events = QUEUE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default();
        events.sort_by_key(|e| e.created_at);
        Ok(events)
    }

    pub async fn remove_queued_event(event_id: &str) -> Result<(), String> {
        ensure_cache_loaded().await?;
        let event_id = event_id.to_string();
        mutate_cache(|queue| {
            queue.retain(|e| e.id != event_id);
        });
        Ok(())
    }

    pub async fn update_queued_event(event: &QueuedEvent) -> Result<(), String> {
        ensure_cache_loaded().await?;
        let event = event.clone();
        mutate_cache(|queue| {
            if let Some(existing) = queue.iter_mut().find(|e| e.id == event.id) {
                *existing = event;
            }
        });
        Ok(())
    }

    /// Force any dirty batched queue mutations to disk immediately (used on
    /// logout / graceful shutdown so no queued event is left unwritten).
    pub async fn flush_pending_writes() {
        while FLUSHED_GEN.load(Ordering::Acquire) < DIRTY_GEN.load(Ordering::Acquire) {
            if let Err(e) = flush_snapshot_once().await {
                log::warn!("Forced publish_queue flush failed: {e}");
                break;
            }
        }
    }
}

#[cfg(feature = "native")]
pub use native::*;

#[cfg(not(any(
    all(target_arch = "wasm32", feature = "web", not(feature = "native")),
    feature = "native"
)))]
mod fallback {
    use super::QueuedEvent;

    pub async fn add_queued_event(_event: &QueuedEvent) -> Result<(), String> {
        Ok(())
    }

    pub async fn get_all_queued_events() -> Result<Vec<QueuedEvent>, String> {
        Ok(vec![])
    }

    pub async fn remove_queued_event(_event_id: &str) -> Result<(), String> {
        Ok(())
    }

    pub async fn update_queued_event(_event: &QueuedEvent) -> Result<(), String> {
        Ok(())
    }

    pub async fn flush_pending_writes() {}
}

#[cfg(not(any(
    all(target_arch = "wasm32", feature = "web", not(feature = "native")),
    feature = "native"
)))]
pub use fallback::*;
