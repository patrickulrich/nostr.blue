//! Web WASM OPFS manual offline audio downloads (`#[cfg(feature = "web")]`).
//!
//! Lazily loads `/vendor/podcast-storage.js` via `platform::dom::ensure_script_loaded`
//! and executes manual direct-CORS downloads into the browser's Origin Private File
//! System (OPFS). Zero media bytes ever touch the NIP-98 worker.

use super::identity;
use super::model::{DownloadItem, DownloadStatus, MediaKind};
use crate::platform::timestamp::now_secs;
use crate::stores::audio::music_player::MusicTrack;
use dioxus::prelude::*;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct WebManifestSnapshot {
    #[serde(default)]
    supported: bool,
    #[serde(default)]
    items: Vec<DownloadItem>,
    #[serde(default)]
    used_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct WebDownloadResult {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    cancelled: bool,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    bytes_downloaded: u64,
    #[serde(default)]
    bytes_total: Option<u64>,
    #[serde(default)]
    completed_at: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WebProgress {
    downloaded: u64,
    total: Option<u64>,
}

pub async fn ensure_storage_script() -> Result<(), String> {
    crate::platform::dom::ensure_script_loaded("/vendor/podcast-storage.js").await?;
    for _ in 0..10 {
        let check = document::eval("return typeof window.podcastStorage !== 'undefined'")
            .await
            .map_err(|e| format!("Failed to confirm OPFS storage script: {e:?}"))?;
        if check.as_bool().unwrap_or(false) {
            return Ok(());
        }
        crate::platform::timer::sleep_ms(25).await;
    }
    Err("OPFS storage script unavailable".to_string())
}

/// Hydrate the reactive `DOWNLOADS` store from the browser's OPFS manifest at boot.
pub fn spawn_web_loader() {
    crate::platform::spawn::spawn_forever_catch_unwind("web-downloads-loader", async move {
        if ensure_storage_script().await.is_err() {
            return;
        }
        refresh_from_opfs().await;
    });
}

async fn refresh_from_opfs() {
    let val = match document::eval(
        "return window.podcastStorage ? await window.podcastStorage.listItemsJson() : null;",
    )
    .await
    {
        Ok(v) => v,
        Err(_) => return,
    };
    let Some(json) = val.as_str() else {
        return;
    };
    if let Ok(snap) = serde_json::from_str::<WebManifestSnapshot>(json) {
        let mut state = super::store::DOWNLOADS.write();
        state.web_opfs_supported = snap.supported;
        // Preserve any currently in-flight downloads while syncing completed items from OPFS.
        let active: Vec<DownloadItem> = state
            .items
            .iter()
            .filter(|i| matches!(i.status, DownloadStatus::Downloading | DownloadStatus::Queued))
            .cloned()
            .collect();
        let mut merged = snap.items;
        for act in active {
            if !merged.iter().any(|i| i.id == act.id) {
                merged.push(act);
            }
        }
        state.items = merged;
        state.storage_used_bytes = snap.used_bytes;
    }
}

/// Start a manual browser OPFS download for a single track.
pub fn enqueue_web(track: &MusicTrack) -> bool {
    enqueue_many_web(std::slice::from_ref(track)) > 0
}

const MAX_WEB_CONCURRENT: usize = 2;
static WEB_ACTIVE_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static WEB_PENDING_QUEUE: std::sync::LazyLock<std::sync::Mutex<std::collections::VecDeque<DownloadItem>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::VecDeque::new()));

struct WebActiveGuard;
impl Drop for WebActiveGuard {
    fn drop(&mut self) {
        WEB_ACTIVE_COUNT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        pump_web_download_queue();
    }
}

struct DoneFlagGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for DoneFlagGuard {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

fn pump_web_download_queue() {
    loop {
        let active = WEB_ACTIVE_COUNT.load(std::sync::atomic::Ordering::SeqCst);
        if active >= MAX_WEB_CONCURRENT {
            return;
        }
        let next = {
            let mut q = WEB_PENDING_QUEUE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            q.pop_front()
        };
        let Some(item) = next else {
            return;
        };
        // Skip items deleted while queued.
        let still_queued = super::store::DOWNLOADS
            .read()
            .items
            .iter()
            .any(|i| i.id == item.id && i.status == DownloadStatus::Queued);
        if !still_queued {
            continue;
        }
        {
            let mut state = super::store::DOWNLOADS.write();
            if let Some(entry) = state.items.iter_mut().find(|i| i.id == item.id) {
                entry.status = DownloadStatus::Downloading;
            }
        }
        WEB_ACTIVE_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        run_web_download_task(item);
    }
}

/// Start manual browser OPFS downloads for a batch of tracks.
pub fn enqueue_many_web(tracks: &[MusicTrack]) -> usize {
    let now = now_secs();
    let mut queued = Vec::new();
    {
        let mut state = super::store::DOWNLOADS.write();
        for track in tracks {
            if track.is_live_stream || track.media_url.is_empty() {
                continue;
            }
            if let Err(reason) =
                crate::platform::http::validate_media_download_url(&track.media_url, true)
            {
                log::warn!(
                    "Refusing to enqueue web download for unsafe URL ({}): {}",
                    track.id,
                    reason
                );
                continue;
            }
            let candidates = identity::lookup_id_candidates(track);
            let exists = state.items.iter().any(|i| {
                candidates.iter().any(|c| c == &i.id) && i.status != DownloadStatus::Failed
            });
            if exists {
                continue;
            }
            let canonical_id = identity::canonical_track_id(track);
            let mut normalized = track.clone();
            normalized.id = canonical_id.clone();
            let item = DownloadItem {
                id: canonical_id,
                kind: MediaKind::for_track(&normalized),
                status: DownloadStatus::Queued,
                remote_url: normalized.media_url.clone(),
                file_path: None,
                artwork_path: None,
                bytes_downloaded: 0,
                bytes_total: None,
                error: None,
                auto: false,
                created_at: now,
                completed_at: None,
                last_played_at: None,
                play_completed: false,
                track: normalized,
            };
            match state.items.iter().position(|i| i.id == item.id) {
                Some(idx) => state.items[idx] = item.clone(),
                None => state.items.push(item.clone()),
            }
            queued.push(item);
        }
    }
    let count = queued.len();
    if count > 0 {
        {
            let mut q = WEB_PENDING_QUEUE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            q.extend(queued);
        }
        pump_web_download_queue();
    }
    count
}

fn run_web_download_task(item: DownloadItem) {
    crate::platform::spawn::spawn_forever_catch_unwind("web-download-item", async move {
        let _active_guard = WebActiveGuard;
        if let Err(e) = ensure_storage_script().await {
            mark_web_failed(&item.id, e);
            return;
        }
        let id_for_poll = item.id.clone();
        let done_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _done_guard = DoneFlagGuard(done_flag.clone());
        let poll_done = done_flag.clone();
        crate::platform::spawn::spawn_forever_catch_unwind("web-download-progress", async move {
            let id_json = serde_json::to_string(&id_for_poll).unwrap_or_else(|_| "\"\"".into());
            while !poll_done.load(std::sync::atomic::Ordering::SeqCst) {
                crate::platform::timer::sleep_ms(350).await;
                if poll_done.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let script = format!(
                    "return window.podcastStorage ? window.podcastStorage.getProgressJson({id_json}) : null;"
                );
                if let Ok(val) = document::eval(&script).await
                    && let Some(s) = val.as_str()
                    && let Ok(prog) = serde_json::from_str::<WebProgress>(s)
                {
                    let mut state = super::store::DOWNLOADS.write();
                    if let Some(entry) = state.items.iter_mut().find(|i| i.id == id_for_poll) {
                        entry.bytes_downloaded = prog.downloaded;
                        entry.bytes_total = prog.total;
                    }
                }
            }
        });

        let id_json = serde_json::to_string(&item.id).unwrap_or_else(|_| "\"\"".into());
        let url_json = serde_json::to_string(&item.remote_url).unwrap_or_else(|_| "\"\"".into());
        let item_json_str = serde_json::to_string(&item).unwrap_or_else(|_| "{}".into());
        let item_json_arg = serde_json::to_string(&item_json_str).unwrap_or_else(|_| "\"{}\"".into());
        let script = format!(
            "return window.podcastStorage ? await window.podcastStorage.download({id_json}, {url_json}, {item_json_arg}) : null;"
        );
        let eval_res = document::eval(&script).await;
        done_flag.store(true, std::sync::atomic::Ordering::SeqCst);

        match eval_res {
            Ok(val) => {
                let parsed = val
                    .as_str()
                    .and_then(|s| serde_json::from_str::<WebDownloadResult>(s).ok());
                match parsed {
                    Some(res) if res.ok => {
                        {
                            let mut state = super::store::DOWNLOADS.write();
                            if let Some(entry) = state.items.iter_mut().find(|i| i.id == item.id) {
                                entry.status = DownloadStatus::Completed;
                                entry.file_path = res.file_path;
                                entry.bytes_downloaded = res.bytes_downloaded;
                                entry.bytes_total = res.bytes_total;
                                entry.completed_at = res.completed_at;
                                entry.error = None;
                            }
                        }
                        refresh_from_opfs().await;
                    }
                    Some(res) if res.cancelled => {
                        super::store::remove_item_from_store(&item.id);
                    }
                    Some(res) => {
                        mark_web_failed(
                            &item.id,
                            res.error.unwrap_or_else(|| "Download failed".to_string()),
                        );
                    }
                    None => mark_web_failed(&item.id, "Unexpected OPFS response".to_string()),
                }
            }
            Err(e) => mark_web_failed(&item.id, format!("Download error: {e:?}")),
        }
    });
}

fn mark_web_failed(id: &str, message: String) {
    let mut state = super::store::DOWNLOADS.write();
    if let Some(entry) = state.items.iter_mut().find(|i| i.id == id) {
        entry.status = DownloadStatus::Failed;
        entry.error = Some(message);
    }
}

pub fn retry_web(id: &str) {
    let track = super::store::get_item_from_store(id).map(|i| i.track);
    if let Some(track) = track {
        super::store::remove_item_from_store(id);
        enqueue_web(&track);
    }
}

pub fn delete_web(id: &str) {
    {
        let mut q = WEB_PENDING_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.retain(|item| item.id != id);
    }
    super::store::remove_item_from_store(id);
    let id = id.to_string();
    crate::platform::spawn::spawn_forever_catch_unwind("web-download-delete", async move {
        if ensure_storage_script().await.is_err() {
            return;
        }
        let id_json = serde_json::to_string(&id).unwrap_or_else(|_| "\"\"".into());
        let script = format!(
            "if (window.podcastStorage) {{ await window.podcastStorage.deleteItem({id_json}); }}"
        );
        let _ = document::eval(&script).await;
        refresh_from_opfs().await;
    });
}

pub fn delete_all_web() {
    {
        let mut q = WEB_PENDING_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.clear();
    }
    {
        let mut state = super::store::DOWNLOADS.write();
        state.items.clear();
        state.storage_used_bytes = 0;
    }
    crate::platform::spawn::spawn_forever_catch_unwind("web-download-clear", async move {
        if ensure_storage_script().await.is_err() {
            return;
        }
        let _ = document::eval(
            "if (window.podcastStorage) { await window.podcastStorage.clearAll(); }",
        )
        .await;
    });
}

/// Resolve a downloaded track's OPFS file into an object URL for `<audio>`.
pub async fn resolve_blob_url(id: &str) -> Option<String> {
    if ensure_storage_script().await.is_err() {
        return None;
    }
    let id_json = serde_json::to_string(id).ok()?;
    let script = format!(
        "return window.podcastStorage ? await window.podcastStorage.getBlobUrl({id_json}) : null;"
    );
    let val = document::eval(&script).await.ok()?;
    val.as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

#[derive(Debug, Deserialize)]
struct WebStorageEstimate {
    #[serde(default)]
    usage: u64,
    #[serde(default)]
    quota: u64,
}

/// Query browser storage estimate `(usage_bytes, quota_bytes)` if supported.
pub async fn get_storage_estimate() -> Option<(u64, u64)> {
    if ensure_storage_script().await.is_err() {
        return None;
    }
    let val = document::eval(
        "return window.podcastStorage ? await window.podcastStorage.getEstimateJson() : null;",
    )
    .await
    .ok()?;
    let json = val.as_str()?;
    let est = serde_json::from_str::<WebStorageEstimate>(json).ok()?;
    Some((est.usage, est.quota))
}
