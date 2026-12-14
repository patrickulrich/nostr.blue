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
}

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
pub use web_idb::{add_queued_event, get_all_queued_events, remove_queued_event, update_queued_event};

#[cfg(feature = "native")]
mod native {
    use super::QueuedEvent;
    use std::sync::Mutex;

    static FILE_LOCK: Mutex<()> = Mutex::new(());

    fn queue_path() -> std::path::PathBuf {
        crate::platform::storage::data_dir().join("nostr-blue").join("publish_queue.json")
    }

    fn load_queue() -> Vec<QueuedEvent> {
        let path = queue_path();
        match std::fs::read_to_string(&path) {
            Ok(contents) => serde_json::from_str(&contents).unwrap_or_else(|e| {
                log::warn!("Failed to parse publish_queue.json, starting fresh: {}", e);
                vec![]
            }),
            Err(_) => vec![],
        }
    }

    fn save_queue(events: &[QueuedEvent]) -> Result<(), String> {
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

    pub async fn add_queued_event(event: &QueuedEvent) -> Result<(), String> {
        let event = event.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut queue = load_queue();
            queue.retain(|e| e.id != event.id);
            queue.push(event);
            save_queue(&queue)
        })
        .await
        .map_err(|e| format!("publish queue persist join error: {e}"))?
    }

    pub async fn get_all_queued_events() -> Result<Vec<QueuedEvent>, String> {
        tokio::task::spawn_blocking(|| {
            let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            Ok(load_queue())
        })
        .await
        .map_err(|e| format!("publish queue load join error: {e}"))?
    }

    pub async fn remove_queued_event(event_id: &str) -> Result<(), String> {
        let event_id = event_id.to_string();
        tokio::task::spawn_blocking(move || {
            let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut queue = load_queue();
            queue.retain(|e| e.id != event_id);
            save_queue(&queue)
        })
        .await
        .map_err(|e| format!("publish queue remove join error: {e}"))?
    }

    pub async fn update_queued_event(event: &QueuedEvent) -> Result<(), String> {
        let event = event.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut queue = load_queue();
            if let Some(existing) = queue.iter_mut().find(|e| e.id == event.id) {
                *existing = event;
            }
            save_queue(&queue)
        })
        .await
        .map_err(|e| format!("publish queue update join error: {e}"))?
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
}

#[cfg(not(any(
    all(target_arch = "wasm32", feature = "web", not(feature = "native")),
    feature = "native"
)))]
pub use fallback::*;
