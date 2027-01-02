//! Download engine (native only): DB-driven queue with a background worker.
//!
//! - Max 2 concurrent downloads (semaphore-free: an atomic active counter).
//! - Streaming reqwest → `.tmp` file → atomic rename on completion.
//! - Pause/resume with HTTP `Range` continuation when the server allows it.
//! - Cooperative cancellation via per-item atomic flags.
//! - Wi-Fi-only gating on Android (`ConnectivityManager.isActiveNetworkMetered`).
//! - Per-show retention during sync (Keep-per-show setting) evicts the
//!   oldest AUTO-downloaded episodes; storage is otherwise manually managed.
//! - Progress is throttled into the reactive store for UI, and periodically
//!   flushed to SQLite so restarts resume cleanly.

use super::identity;
use super::model::{
    extension_for_url, safe_component, select_cleanup_victims, show_key_for_track, DownloadItem,
    DownloadStatus, MediaKind, OfflineBundle,
};
use crate::platform::timestamp::{now_millis, now_secs};
use crate::stores::audio::music_player::MusicTrack;
use dioxus::prelude::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const MAX_CONCURRENT: usize = 2;
/// Cancel flag values.
const CANCEL_RUN: u8 = 0;
const CANCEL_PAUSE: u8 = 1;
const CANCEL_DELETE: u8 = 2;
/// Throttle: minimum ms between store progress updates.
const STORE_UPDATE_MS: u64 = 400;
/// Throttle: minimum ms between DB progress flushes.
const DB_FLUSH_MS: u64 = 2500;
/// When metered, hold off re-picking queued items for this long.
const METERED_HOLD_MS: u64 = 60_000;

static WORKER_STARTED: OnceLock<()> = OnceLock::new();
static WAKE_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<()>> = OnceLock::new();
static ACTIVE_COUNT: AtomicUsize = AtomicUsize::new(0);
static METERED_HOLD_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

type CancelFlag = std::sync::Arc<AtomicU8>;
static CANCEL_FLAGS: Mutex<Option<HashMap<String, CancelFlag>>> = Mutex::new(None);

fn with_cancel_registry<R>(f: impl FnOnce(&mut HashMap<String, CancelFlag>) -> R) -> R {
    let mut guard = CANCEL_FLAGS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

fn now_ms() -> u64 {
    now_millis()
}

#[cfg(all(target_os = "android", feature = "mobile_platform"))]
fn network_metered() -> bool {
    crate::platform::mobile::is_network_metered()
}

#[cfg(not(all(target_os = "android", feature = "mobile_platform")))]
fn network_metered() -> bool {
    false
}

fn download_client() -> Result<reqwest::Client, String> {
    crate::platform::http::download_http_client()
}

/// Relative file path (posix separators) for a track under the media root.
pub fn file_path_for(track: &MusicTrack) -> String {
    let canonical = identity::canonical_track_id(track);
    let ext = extension_for_url(&track.media_url);
    let name = format!("{}.{}", safe_component(&canonical), ext);
    let kind = MediaKind::for_track(track);
    match (kind, show_key_for_track(track)) {
        (MediaKind::Podcast, Some(show)) => {
            format!("podcasts/{}/{}", safe_component(&show), name)
        }
        (MediaKind::Scripture, Some(collection)) => {
            format!("scripture/{}/{}", safe_component(&collection), name)
        }
        (MediaKind::Scripture, None) => format!("scripture/{name}"),
        _ => format!("music/{name}"),
    }
}

fn artwork_path_for(track: &MusicTrack, art_url: &str) -> String {
    let key = show_key_for_track(track).unwrap_or_else(|| identity::canonical_track_id(track));
    let path = art_url.split(['?', '#']).next().unwrap_or(art_url);
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| matches!(e.as_str(), "jpg" | "jpeg" | "png" | "webp"))
        .unwrap_or_else(|| "jpg".to_string());
    format!("artwork/{}.{}", safe_component(&key), ext)
}

fn absolute_media_path(rel: &str) -> PathBuf {
    super::resolver::media_dir().join(rel)
}

fn tmp_path_for(rel: &str) -> PathBuf {
    let mut s = std::path::PathBuf::from(rel).into_os_string();
    s.push(".tmp");
    super::resolver::media_dir().join(s)
}

fn validator_path_for(rel: &str) -> PathBuf {
    let mut s = std::path::PathBuf::from(rel).into_os_string();
    s.push(".tmp.meta");
    super::resolver::media_dir().join(s)
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct ResumeValidator {
    etag: Option<String>,
    last_modified: Option<String>,
}

impl ResumeValidator {
    fn if_range_value(&self) -> Option<&str> {
        self.etag
            .as_deref()
            .filter(|e| !e.is_empty() && !e.starts_with("W/"))
            .or_else(|| self.last_modified.as_deref().filter(|v| !v.is_empty()))
    }

    fn from_headers(headers: &reqwest::header::HeaderMap) -> Option<Self> {
        let etag = headers
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.starts_with("W/"))
            .map(str::to_string);
        let last_modified = headers
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        if etag.is_none() && last_modified.is_none() {
            None
        } else {
            Some(Self {
                etag,
                last_modified,
            })
        }
    }
}

/// Parse RFC 9110 `Content-Range: bytes <start>-<end>/<total_or_*>` and return `Some(start)`
/// only when `<start> <= <end>` (and if total is numeric, `<end> < total`).
fn parse_content_range_start(header: &str) -> Option<u64> {
    let rest = header.trim().strip_prefix("bytes ")?.trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_str, end_str) = range_part.split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    if start > end {
        return None;
    }
    let total_str = total_part.trim();
    if total_str != "*" {
        let total: u64 = total_str.parse().ok()?;
        if end >= total {
            return None;
        }
    }
    Some(start)
}

async fn read_resume_validator(path: &std::path::Path) -> Option<ResumeValidator> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn write_resume_validator(path: &std::path::Path, validator: &ResumeValidator) {
    if let Ok(bytes) = serde_json::to_vec(validator) {
        let _ = tokio::fs::write(path, bytes).await;
    }
}

/// RAII guard for an active download transfer slot: guarantees `ACTIVE_COUNT` is
/// decremented, the cancel registry entry is removed, and the worker is woken even
/// if `run_download` returns early or unwinds on panic.
struct ActiveDownloadGuard {
    id: String,
}

impl Drop for ActiveDownloadGuard {
    fn drop(&mut self) {
        cleanup_cancel(&self.id);
        ACTIVE_COUNT.fetch_sub(1, Ordering::SeqCst);
        wake_worker();
    }
}

// ---------------------------------------------------------------------------
// Boot + public API
// ---------------------------------------------------------------------------

/// Spawn an engine task on the Dioxus runtime.
///
/// Tasks that touch Dioxus `Global` signals MUST be polled with the Dioxus
/// runtime context (it is thread-local). `tokio::spawn` polls on worker
/// threads without it, panicking at `Runtime::current()` (verified against
/// an Android tombstone). `spawn_forever` attaches the task to the app
/// runtime — the documented pattern for long-lived background engines —
/// and the catch_unwind wrapper logs panics instead of aborting (same as
/// the user_prefs sidecar). Pure-IO closures (SQLite writes, file deletes)
/// stay on `spawn_detached`.
pub(crate) fn spawn_engine<F>(name: &'static str, future: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    crate::platform::spawn::spawn_forever_catch_unwind(name, future);
}

/// Called once at boot: hydrate the store from the DB and start the worker.
pub fn spawn_loader() {
    if WORKER_STARTED.get().is_some()
        && (ACTIVE_COUNT.load(Ordering::SeqCst) > 0
            || !super::store::DOWNLOADS.peek().items.is_empty())
    {
        wake_worker();
        return;
    }
    spawn_engine("downloads-loader", async move {
        match super::db::get_items().await {
            Ok(mut items) => {
                // A "downloading" status at boot means we were interrupted.
                let mut restored = false;
                for item in items.iter_mut() {
                    if item.status == DownloadStatus::Downloading {
                        item.status = DownloadStatus::Queued;
                        restored = true;
                    }
                    // Drop entries whose files vanished (e.g. user cleared app data).
                    if item.status == DownloadStatus::Completed {
                        let exists = item
                            .file_path
                            .as_deref()
                            .is_some_and(|rel| absolute_media_path(rel).is_file());
                        if !exists {
                            item.status = DownloadStatus::Failed;
                            item.error = Some("File missing".to_string());
                            restored = true;
                        }
                    }
                }
                let used = compute_storage_used().await;
                {
                    let mut state = super::store::DOWNLOADS.write();
                    state.items = items;
                    state.storage_used_bytes = used;
                }
                refresh_downloads_browse_cache();
                // The boot-time queue restore (init_player) runs before this
                // loader finishes, so re-resolve local media for the restored
                // queue now (only meaningful while playback has not started).
                {
                    let player = crate::stores::audio::music_player::MUSIC_PLAYER.read();
                    if !player.is_playing && !player.playlist.is_empty() {
                        let mut playlist = player.playlist.clone();
                        super::resolver::rewrite_playlist(&mut playlist);
                        drop(player);
                        let mut player =
                            crate::stores::audio::music_player::MUSIC_PLAYER.write();
                        player.playlist = playlist;
                        let idx = player
                            .current_index
                            .min(player.playlist.len().saturating_sub(1));
                        player.current_track = player.playlist.get(idx).cloned();
                    }
                }
                if restored {
                    let snapshot = super::store::DOWNLOADS.read().items.clone();
                    for item in snapshot {
                        let _ = super::db::upsert_item(&item).await;
                    }
                }
            }
            Err(e) => log::error!("Failed to load downloads from DB: {}", e),
        }
        ensure_worker();
        wake_worker();
    });
}

/// Maximum allowed file size for manual native media downloads (1 GiB).
const MAX_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum allowed file size for automatic background podcast downloads (512 MiB).
const MAX_AUTO_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum allowed size for cached offline artwork (5 MiB).
const MAX_ARTWORK_BYTES: usize = 5 * 1024 * 1024;
/// Maximum allowed size for cached offline chapter/transcript JSON/text (2 MiB).
const MAX_EXTRAS_BYTES: usize = 2 * 1024 * 1024;

/// Enqueue a track for download. Returns `false` when it cannot be enqueued
/// (live stream, empty URL, unsafe/private SSRF URL, or already known).
pub fn enqueue(track: &MusicTrack, auto: bool) -> bool {
    enqueue_many(std::slice::from_ref(track), auto) > 0
}

/// Bulk enqueue a collection of tracks (e.g. "Download Album", "Download Playlist",
/// "Download Surah") in a single DB transaction. Returns the number newly enqueued.
pub fn enqueue_many(tracks: &[MusicTrack], auto: bool) -> usize {
    let mut new_items = Vec::new();
    let now = now_secs();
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
                    "Refusing to enqueue download for unsafe URL ({}): {}",
                    track.id,
                    reason
                );
                continue;
            }
            let candidates = identity::lookup_id_candidates(track);
            let existing_non_failed = state.items.iter().any(|i| {
                candidates.iter().any(|c| c == &i.id) && i.status != DownloadStatus::Failed
            });
            if existing_non_failed {
                continue;
            }
            let canonical_id = identity::canonical_track_id(track);
            let mut normalized_track = track.clone();
            normalized_track.id = canonical_id.clone();
            let item = DownloadItem {
                id: canonical_id.clone(),
                kind: MediaKind::for_track(&normalized_track),
                status: DownloadStatus::Queued,
                remote_url: normalized_track.media_url.clone(),
                file_path: Some(file_path_for(&normalized_track)),
                artwork_path: None,
                bytes_downloaded: 0,
                bytes_total: None,
                error: None,
                auto,
                created_at: now,
                completed_at: None,
                last_played_at: None,
                play_completed: false,
                track: normalized_track,
            };
            match state.items.iter().position(|i| i.id == item.id) {
                Some(idx) => state.items[idx] = item.clone(),
                None => state.items.push(item.clone()),
            }
            new_items.push(item);
        }
    }
    let count = new_items.len();
    if count > 0 {
        crate::platform::spawn::spawn_detached(async move {
            let _ = super::db::upsert_items_batch(new_items).await;
        });
        ensure_worker();
        wake_worker();
    }
    count
}

/// Record that a track completed playback (≥95% or natural end). Updates
/// `play_completed` + `last_played_at` and runs cleanup if auto-delete is enabled.
pub fn on_track_playback_completed(track_id: &str) {
    let now = now_secs();
    let matched_id = {
        let mut state = super::store::DOWNLOADS.write();
        let mut found = None;
        for item in state.items.iter_mut() {
            if item.id == track_id || item.track.id == track_id {
                item.play_completed = true;
                item.last_played_at = Some(now);
                found = Some(item.id.clone());
                break;
            }
        }
        found
    };
    if let Some(id) = matched_id {
        let id_for_db = id.clone();
        crate::platform::spawn::spawn_detached(async move {
            let _ = super::db::mark_item_played(&id_for_db, now).await;
        });
        run_cleanup_pass();
    }
}

/// Evaluate pure retention / auto-delete-played / storage-cap cleanup rules
/// over all downloaded items (manual downloads are NEVER evicted).
pub fn run_cleanup_pass() {
    spawn_engine("downloads-cleanup", async move {
        let (items, settings) = {
            let state = super::store::DOWNLOADS.read();
            (state.items.clone(), state.settings.clone())
        };
        let per_show_keep: HashMap<String, u32> = super::db::get_all_show_settings()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| s.keep_episodes.map(|k| (s.show_key, k)))
            .collect();
        let victims = select_cleanup_victims(&items, &settings, now_secs(), &per_show_keep);
        if !victims.is_empty() {
            log::info!("Downloads cleanup evicting {} auto-downloaded item(s)", victims.len());
            for id in victims {
                delete(&id);
            }
        }
        sweep_orphaned_artwork().await;
    });
}

pub fn pause(id: &str) {
    let active = request_cancel(id, CANCEL_PAUSE);
    if !active {
        // Not currently transferring: flip Queued (or a stale Downloading
        // marker) straight to Paused so the worker stops picking it up.
        let mut updated = None;
        {
            let mut state = super::store::DOWNLOADS.write();
            for item in state.items.iter_mut() {
                if item.id == id
                    && matches!(
                        item.status,
                        DownloadStatus::Queued | DownloadStatus::Downloading
                    )
                {
                    item.status = DownloadStatus::Paused;
                    updated = Some(item.clone());
                }
            }
        }
        if let Some(item) = updated {
            crate::platform::spawn::spawn_detached(async move {
                let _ = super::db::upsert_item(&item).await;
            });
        }
    }
}

pub fn retry(id: &str) {
    set_status(id, DownloadStatus::Queued, None);
}

pub fn resume(id: &str) {
    set_status(id, DownloadStatus::Queued, None);
}

pub fn delete(id: &str) {
    let active = request_cancel(id, CANCEL_DELETE);
    if !active {
        delete_now(id);
    }
}

pub fn pause_all() {
    let ids: Vec<String> = super::store::DOWNLOADS
        .read()
        .items
        .iter()
        .filter(|i| {
            matches!(
                i.status,
                DownloadStatus::Queued | DownloadStatus::Downloading
            )
        })
        .map(|i| i.id.clone())
        .collect();
    for id in ids {
        pause(&id);
    }
}

pub fn resume_all() {
    let ids: Vec<String> = super::store::DOWNLOADS
        .read()
        .items
        .iter()
        .filter(|i| i.status == DownloadStatus::Paused)
        .map(|i| i.id.clone())
        .collect();
    for id in ids {
        resume(&id);
    }
}

/// Delete every downloaded file and row (settings page "Clear all").
pub fn delete_all() {
    let ids: Vec<String> = super::store::DOWNLOADS
        .peek()
        .items
        .iter()
        .map(|i| i.id.clone())
        .collect();
    for id in ids {
        delete(&id);
    }
    spawn_engine("downloads-delete-all-art-sweep", async move {
        sweep_orphaned_artwork().await;
        refresh_storage_used().await;
    });
}

/// Nudge the worker (e.g. after settings changed).
pub fn wake_worker() {
    ensure_worker();
    if let Some(tx) = WAKE_TX.get() {
        let _ = tx.send(());
    }
}

// ---------------------------------------------------------------------------
// Status plumbing
// ---------------------------------------------------------------------------

fn set_status(id: &str, status: DownloadStatus, error: Option<String>) {
    let mut updated = None;
    {
        let mut state = super::store::DOWNLOADS.write();
        for item in state.items.iter_mut() {
            if item.id == id {
                item.status = status;
                item.error = error.clone();
                if status == DownloadStatus::Queued {
                    item.error = None;
                }
                updated = Some(item.clone());
            }
        }
    }
    if let Some(item) = updated {
        crate::platform::spawn::spawn_detached(async move {
            let _ = super::db::upsert_item(&item).await;
        });
    }
    wake_worker();
}

/// Request cancellation of an active download. Returns whether it was active.
fn request_cancel(id: &str, mode: u8) -> bool {
    with_cancel_registry(|registry| match registry.get(id) {
        Some(flag) => {
            flag.store(mode, Ordering::SeqCst);
            true
        }
        None => false,
    })
}

/// Atomically check whether `CANCEL_DELETE` arrived for `id` before committing
/// completion. Returns `true` when deletion was requested (caller must abort
/// completion and clean up); otherwise removes `id` from `CANCEL_FLAGS` so any
/// subsequent `delete(id)` takes the immediate `delete_now(id)` path.
fn take_cancel_if_not_deleted(id: &str, flag: &CancelFlag) -> bool {
    with_cancel_registry(|registry| {
        if flag.load(Ordering::SeqCst) == CANCEL_DELETE {
            return true;
        }
        registry.remove(id);
        false
    })
}

/// Return `Some(art_rel)` when no remaining item in `remaining_items` references
/// `artwork_path`, indicating the cached artwork file can be unlinked safely.
fn unreferenced_artwork_path(
    artwork_path: Option<&str>,
    remaining_items: &[DownloadItem],
) -> Option<String> {
    let art = artwork_path?;
    let still_referenced = remaining_items
        .iter()
        .any(|item| item.artwork_path.as_deref() == Some(art));
    if still_referenced {
        None
    } else {
        Some(art.to_string())
    }
}

/// Find files inside `media/artwork/` that are no longer referenced by any
/// download item (skipping in-flight `.tmp` writes).
fn find_orphaned_artwork_files(
    artwork_dir: &std::path::Path,
    referenced_rel_paths: &std::collections::HashSet<String>,
) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(artwork_dir) else {
        return Vec::new();
    };
    let mut orphans = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(".tmp") {
            continue;
        }
        let rel = format!("artwork/{name}");
        if !referenced_rel_paths.contains(&rel) {
            orphans.push(path);
        }
    }
    orphans
}

async fn sweep_orphaned_artwork() {
    // Never sweep while downloads are in flight: an active transfer may have
    // just written a show's artwork file before attaching `item.artwork_path`.
    if ACTIVE_COUNT.load(Ordering::SeqCst) > 0 {
        return;
    }
    let referenced: std::collections::HashSet<String> = super::store::DOWNLOADS
        .peek()
        .items
        .iter()
        .filter_map(|i| i.artwork_path.clone())
        .collect();
    let art_dir = super::resolver::media_dir().join("artwork");
    let orphans = tokio::task::spawn_blocking(move || {
        find_orphaned_artwork_files(&art_dir, &referenced)
    })
    .await
    .unwrap_or_default();
    for path in orphans {
        let _ = tokio::fs::remove_file(path).await;
    }
}

fn delete_now(id: &str) {
    let removed = {
        let state = super::store::DOWNLOADS.peek();
        state.items.iter().find(|i| i.id == id).cloned()
    };
    let Some(item) = removed else {
        return;
    };
    super::store::remove_item_from_store(id);
    let unreferenced_art = {
        let state = super::store::DOWNLOADS.peek();
        unreferenced_artwork_path(item.artwork_path.as_deref(), &state.items)
    };
    let rel = item.file_path.clone();
    let id_for_db = id.to_string();
    // Touches signals at the tail (refresh_storage_used + browse cache), so
    // it must run on the Dioxus runtime.
    spawn_engine("downloads-delete", async move {
        let _ = super::db::delete_item(&id_for_db).await;
        let _ = super::db::mark_episode_downloaded(&id_for_db, false).await;
        if let Some(rel) = rel {
            let _ = tokio::fs::remove_file(absolute_media_path(&rel)).await;
            let _ = tokio::fs::remove_file(tmp_path_for(&rel)).await;
            let _ = tokio::fs::remove_file(validator_path_for(&rel)).await;
        }
        if let Some(art_rel) = unreferenced_art {
            let _ = tokio::fs::remove_file(absolute_media_path(&art_rel)).await;
        }
        refresh_storage_used().await;
        refresh_downloads_browse_cache();
    });
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

fn ensure_worker() {
    if WORKER_STARTED.get().is_some() {
        return;
    }
    if WORKER_STARTED.set(()).is_err() {
        return;
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let _ = WAKE_TX.set(tx);
    spawn_engine("downloads-worker", async move {
        loop {
            let tick = tokio::time::sleep(Duration::from_secs(5));
            tokio::select! {
                _ = rx.recv() => {}
                _ = tick => {}
            }
            run_tick().await;
        }
    });
}

async fn run_tick() {
    if !super::store::DOWNLOADS.read().settings.enabled {
        return;
    }
    if now_ms() < METERED_HOLD_UNTIL_MS.load(Ordering::SeqCst) {
        return;
    }
    // Wi-Fi gate: when metered and wifi_only, hold off entirely.
    let settings = super::store::DOWNLOADS.read().settings.clone();
    if settings.wifi_only && network_metered() {
        METERED_HOLD_UNTIL_MS
            .store(now_ms() + METERED_HOLD_MS, Ordering::SeqCst);
        return;
    }
    loop {
        let active = ACTIVE_COUNT.load(Ordering::SeqCst);
        if active >= MAX_CONCURRENT {
            return;
        }
        // Atomically claim the next Queued item AND register its cancel flag
        // synchronously before spawning so the next loop iteration (or a concurrent
        // pause()/delete()) can never spawn a duplicate task or miss cancellation.
        let claimed: Option<(String, CancelFlag)> = {
            let mut state = super::store::DOWNLOADS.write();
            if let Some(item) = state
                .items
                .iter_mut()
                .find(|i| i.status == DownloadStatus::Queued)
            {
                let id = item.id.clone();
                let flag = std::sync::Arc::new(AtomicU8::new(CANCEL_RUN));
                with_cancel_registry(|registry| registry.insert(id.clone(), flag.clone()));
                item.status = DownloadStatus::Downloading;
                item.error = None;
                Some((id, flag))
            } else {
                None
            }
        };
        let Some((id, flag)) = claimed else {
            return;
        };
        ACTIVE_COUNT.fetch_add(1, Ordering::SeqCst);
        spawn_engine("downloads-transfer", async move {
            let _slot_guard = ActiveDownloadGuard { id: id.clone() };
            run_download(&id, flag).await;
        });
    }
}

/// How to proceed after a resume request response, classified from
/// (status, current offset, whether the no-range retry already happened).
#[derive(Debug, PartialEq, Eq)]
enum ResumeAction {
    /// Stream this response body, appending when `partial` (206).
    Stream { partial: bool },
    /// 2xx that ignored the `Range` header: discard the stale partial and
    /// stream this full-body response from byte 0.
    DiscardPartialAndStream,
    /// 416 with a resume offset: discard the partial and re-request once
    /// WITHOUT a `Range` header. Streaming the 416 error body into the
    /// media file (the old behavior) silently corrupted "completed"
    /// downloads.
    RetryWithoutRange,
    /// Fail the item with this message.
    Fail(String),
}

fn classify_resume_response(
    status: reqwest::StatusCode,
    start_offset: u64,
    retried_without_range: bool,
) -> ResumeAction {
    use reqwest::StatusCode;
    if status == StatusCode::PARTIAL_CONTENT {
        return ResumeAction::Stream { partial: true };
    }
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        // The server cannot serve from our offset (stale/changed upstream
        // file). Retry once from byte 0 without a Range header; a second
        // 416 — or one on a fresh start — is a hard failure.
        if start_offset > 0 && !retried_without_range {
            return ResumeAction::RetryWithoutRange;
        }
        return ResumeAction::Fail(format!("HTTP {status}"));
    }
    if status.is_success() {
        // Full-body 2xx: when a partial existed the server ignored the
        // range; truncate before streaming so the file only holds the new
        // body.
        if start_offset > 0 {
            return ResumeAction::DiscardPartialAndStream;
        }
        return ResumeAction::Stream { partial: false };
    }
    ResumeAction::Fail(format!("HTTP {status}"))
}

/// Delete the partial temp file and reopen it fresh (append mode), so a
/// restarted download only holds the new bytes. The caller must drop its
/// old file handle first.
async fn truncate_and_reopen(
    tmp_path: &std::path::Path,
) -> Result<tokio::fs::File, String> {
    let _ = tokio::fs::remove_file(tmp_path).await;
    tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(tmp_path)
        .await
        .map_err(|e| format!("Failed to reopen temp file: {e}"))
}

async fn run_download(id: &str, flag: CancelFlag) {
    let item = match super::store::get_item_from_store(id) {
        Some(item) => item,
        None => return,
    };
    let Some(rel_path) = item.file_path.clone() else {
        set_status(id, DownloadStatus::Failed, Some("No file path".into()));
        return;
    };

    let final_path = absolute_media_path(&rel_path);
    let tmp_path = tmp_path_for(&rel_path);
    let validator_path = validator_path_for(&rel_path);

    let initial_cancel = flag.load(Ordering::SeqCst);
    if initial_cancel != CANCEL_RUN {
        match initial_cancel {
            CANCEL_DELETE => {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                let _ = tokio::fs::remove_file(&validator_path).await;
                delete_now(id);
            }
            _ => {
                set_status(id, DownloadStatus::Paused, None);
            }
        }
        return;
    }

    if let Some(parent) = final_path.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }

    let mut start_offset: u64;
    let mut file = match tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&tmp_path)
        .await
    {
        Ok(file) => file,
        Err(e) => {
            finish_with_error(id, format!("Failed to open temp file: {e}"));
            return;
        }
    };
    start_offset = file.metadata().await.map(|meta| meta.len()).unwrap_or(0);

    // Re-validate the target URL right before fetching so persisted queue
    // entries from earlier versions cannot bypass SSRF / credential checks.
    if let Err(reason) = crate::platform::http::validate_media_download_url(&item.remote_url, true)
    {
        drop(file);
        let _ = tokio::fs::remove_file(&tmp_path).await;
        let _ = tokio::fs::remove_file(&validator_path).await;
        finish_with_error(id, format!("Blocked unsafe download URL: {reason}"));
        return;
    }
    let max_bytes = if item.auto {
        MAX_AUTO_DOWNLOAD_BYTES
    } else {
        MAX_DOWNLOAD_BYTES
    };
    if start_offset > max_bytes {
        drop(file);
        let _ = tokio::fs::remove_file(&tmp_path).await;
        let _ = tokio::fs::remove_file(&validator_path).await;
        finish_with_error(
            id,
            format!(
                "Download exceeds maximum allowed size ({} MiB)",
                max_bytes / (1024 * 1024)
            ),
        );
        return;
    }

    // Load persisted ETag/Last-Modified validator for conditional `If-Range` resume.
    // Without a validator we cannot safely prove the remote object is unchanged, so
    // discard any unvalidated partial and restart cleanly from byte 0.
    let mut validator = if start_offset > 0 {
        read_resume_validator(&validator_path).await
    } else {
        None
    };
    if start_offset > 0
        && validator
            .as_ref()
            .and_then(ResumeValidator::if_range_value)
            .is_none()
    {
        drop(file);
        let _ = tokio::fs::remove_file(&validator_path).await;
        file = match truncate_and_reopen(&tmp_path).await {
            Ok(f) => f,
            Err(e) => {
                finish_with_error(id, e);
                return;
            }
        };
        start_offset = 0;
        validator = None;
    }

    // Request phase: honor a conditional `Range` + `If-Range` when a validated
    // partial exists, verify `Content-Range` on 206, handle 416 (retry once from
    // byte 0 without Range), and truncate on 2xx full-body responses.
    let mut retried_without_range = false;
    let (response, partial) = loop {
        let cancel_now = flag.load(Ordering::SeqCst);
        if cancel_now != CANCEL_RUN {
            drop(file);
            match cancel_now {
                CANCEL_DELETE => {
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    let _ = tokio::fs::remove_file(&validator_path).await;
                    delete_now(id);
                }
                _ => {
                    set_status(id, DownloadStatus::Paused, None);
                }
            }
            return;
        }
        let client = match download_client() {
            Ok(c) => c,
            Err(e) => {
                finish_with_error(id, format!("HTTP client error: {e}"));
                return;
            }
        };
        let mut request = client.get(&item.remote_url);
        if start_offset > 0 {
            request = request.header("Range", format!("bytes={start_offset}-"));
            if let Some(if_range) = validator.as_ref().and_then(ResumeValidator::if_range_value) {
                request = request.header(reqwest::header::IF_RANGE, if_range);
            }
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(e) => {
                finish_with_error(id, format!("Network error: {e}"));
                return;
            }
        };
        match classify_resume_response(response.status(), start_offset, retried_without_range) {
            ResumeAction::Stream { partial } => {
                if partial {
                    let cr_start = response
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(parse_content_range_start);
                    if cr_start != Some(start_offset) {
                        if !retried_without_range {
                            drop(file);
                            let _ = tokio::fs::remove_file(&validator_path).await;
                            file = match truncate_and_reopen(&tmp_path).await {
                                Ok(f) => f,
                                Err(e) => {
                                    finish_with_error(id, e);
                                    return;
                                }
                            };
                            start_offset = 0;
                            validator = None;
                            retried_without_range = true;
                            continue;
                        }
                        finish_with_error(
                            id,
                            "Server returned 206 Partial Content with invalid Content-Range"
                                .to_string(),
                        );
                        return;
                    }
                }
                break (response, partial);
            }
            ResumeAction::DiscardPartialAndStream => {
                drop(file);
                let _ = tokio::fs::remove_file(&validator_path).await;
                file = match truncate_and_reopen(&tmp_path).await {
                    Ok(f) => f,
                    Err(e) => {
                        finish_with_error(id, e);
                        return;
                    }
                };
                start_offset = 0;
                break (response, false);
            }
            ResumeAction::RetryWithoutRange => {
                drop(file);
                let _ = tokio::fs::remove_file(&validator_path).await;
                file = match truncate_and_reopen(&tmp_path).await {
                    Ok(f) => f,
                    Err(e) => {
                        finish_with_error(id, e);
                        return;
                    }
                };
                start_offset = 0;
                validator = None;
                retried_without_range = true;
            }
            ResumeAction::Fail(msg) => {
                finish_with_error(id, msg);
                return;
            }
        }
    };
    if let Some(next_validator) = ResumeValidator::from_headers(response.headers()) {
        write_resume_validator(&validator_path, &next_validator).await;
    }
    let content_length_total: Option<Result<u64, ()>> = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .map(|len| {
            let offset = if partial { start_offset } else { 0 };
            len.checked_add(offset).ok_or(())
        });
    let total_from_server: Option<u64> = match content_length_total {
        Some(Err(())) => {
            drop(file);
            let _ = tokio::fs::remove_file(&tmp_path).await;
            let _ = tokio::fs::remove_file(&validator_path).await;
            finish_with_error(id, "Invalid Content-Length (size overflow)".to_string());
            return;
        }
        Some(Ok(total)) if total > max_bytes => {
            drop(file);
            let _ = tokio::fs::remove_file(&tmp_path).await;
            let _ = tokio::fs::remove_file(&validator_path).await;
            finish_with_error(
                id,
                format!(
                    "Download exceeds maximum allowed size ({} MiB)",
                    max_bytes / (1024 * 1024)
                ),
            );
            return;
        }
        Some(Ok(total)) => Some(total),
        None => item.bytes_total,
    };

    update_item(id, |stored| {
        stored.bytes_downloaded = start_offset;
        stored.bytes_total = total_from_server;
    });

    let mut downloaded = start_offset;
    let mut last_store_ms: u64 = 0;
    let mut last_db_ms: u64 = 0;
    let mut stream = response.bytes_stream();
    use futures::StreamExt;
    let mut io_error: Option<String> = None;
    let mut size_exceeded = false;
    let mut cancelled: Option<u8> = None;
    while let Some(chunk) = stream.next().await {
        let cancel = flag.load(Ordering::SeqCst);
        if cancel != CANCEL_RUN {
            cancelled = Some(cancel);
            break;
        }
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(e) => {
                io_error = Some(format!("Stream error: {e}"));
                break;
            }
        };
        let next_downloaded = match downloaded.checked_add(chunk.len() as u64) {
            Some(n) if n <= max_bytes => n,
            _ => {
                size_exceeded = true;
                io_error = Some(format!(
                    "Download exceeded maximum allowed size ({} MiB)",
                    max_bytes / (1024 * 1024)
                ));
                break;
            }
        };
        if let Err(e) = file.write_all(&chunk).await {
            io_error = Some(format!("Disk write error: {e}"));
            break;
        }
        downloaded = next_downloaded;
        let now = now_ms();
        if now.saturating_sub(last_store_ms) >= STORE_UPDATE_MS {
            last_store_ms = now;
            update_item(id, |stored| {
                stored.bytes_downloaded = downloaded;
                stored.bytes_total = total_from_server;
            });
        }
        if now.saturating_sub(last_db_ms) >= DB_FLUSH_MS {
            last_db_ms = now;
            flush_item_to_db(id);
        }
    }
    drop(file);
    if size_exceeded {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        let _ = tokio::fs::remove_file(&validator_path).await;
    }

    if let Some(mode) = cancelled {
        match mode {
            CANCEL_DELETE => {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                let _ = tokio::fs::remove_file(&validator_path).await;
                delete_now(id);
            }
            _ => {
                update_item(id, |stored| {
                    stored.bytes_downloaded = downloaded;
                    stored.status = DownloadStatus::Paused;
                });
                flush_item_to_db(id);
            }
        }
        return;
    }
    if let Some(err) = io_error {
        update_item(id, |stored| {
            stored.bytes_downloaded = downloaded;
            stored.status = DownloadStatus::Failed;
            stored.error = Some(err.clone());
        });
        flush_item_to_db(id);
        return;
    }

    if let Err(e) = tokio::fs::rename(&tmp_path, &final_path).await {
        finish_with_error(id, format!("Failed to finalize file: {e}"));
        let _ = tokio::fs::remove_file(&tmp_path).await;
        let _ = tokio::fs::remove_file(&validator_path).await;
        return;
    }
    let _ = tokio::fs::remove_file(&validator_path).await;
    if flag.load(Ordering::SeqCst) == CANCEL_DELETE {
        let _ = tokio::fs::remove_file(&final_path).await;
        delete_now(id);
        return;
    }
    let completed_at = now_secs();
    let settings = super::store::DOWNLOADS.peek().settings.clone();
    let cached_art = if settings.include_offline_artwork {
        cache_offline_artwork(&item.track).await
    } else {
        None
    };
    if settings.include_offline_extras {
        cache_offline_extras(id, &item.track).await;
    }
    if take_cancel_if_not_deleted(id, &flag) {
        let _ = tokio::fs::remove_file(&final_path).await;
        if let Some(art_rel) = cached_art.as_deref() {
            let unreferenced = {
                let state = super::store::DOWNLOADS.peek();
                let others: Vec<DownloadItem> = state
                    .items
                    .iter()
                    .filter(|i| i.id != id)
                    .cloned()
                    .collect();
                unreferenced_artwork_path(Some(art_rel), &others)
            };
            if let Some(rel) = unreferenced {
                let _ = tokio::fs::remove_file(absolute_media_path(&rel)).await;
            }
        }
        delete_now(id);
        return;
    }
    let committed = update_item(id, |stored| {
        stored.status = DownloadStatus::Completed;
        stored.bytes_downloaded = downloaded;
        stored.completed_at = Some(completed_at);
        if cached_art.is_some() {
            stored.artwork_path = cached_art.clone();
        }
        stored.error = None;
    });
    if !committed {
        let _ = tokio::fs::remove_file(&final_path).await;
        return;
    }
    flush_item_to_db(id);
    let id_owned = id.to_string();
    crate::platform::spawn::spawn_detached(async move {
        let _ = super::db::mark_episode_downloaded(&id_owned, true).await;
    });
    refresh_storage_used().await;
    refresh_downloads_browse_cache();
    run_cleanup_pass();
}

async fn cache_offline_artwork(track: &MusicTrack) -> Option<String> {
    let art_url = track
        .album_art_url
        .as_deref()
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))?;
    if crate::platform::http::validate_media_download_url(art_url, true).is_err() {
        return None;
    }
    let rel = artwork_path_for(track, art_url);
    let dest = absolute_media_path(&rel);
    if dest.is_file() {
        return Some(rel);
    }
    let client = download_client().ok()?;
    let resp = crate::platform::http::send_with_timeout(client.get(art_url), "fetch artwork")
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = crate::platform::http::read_response_bytes_bounded(resp, MAX_ARTWORK_BYTES)
        .await
        .ok()?;
    if bytes.is_empty() {
        return None;
    }
    if let Some(parent) = dest.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    let tmp = tmp_path_for(&rel);
    if tokio::fs::write(&tmp, &bytes).await.is_ok()
        && tokio::fs::rename(&tmp, &dest).await.is_ok()
    {
        return Some(rel);
    }
    let _ = tokio::fs::remove_file(&tmp).await;
    None
}

async fn fetch_bounded_text(url: &str, max_bytes: usize) -> Option<String> {
    if crate::platform::http::validate_media_download_url(url, true).is_err() {
        return None;
    }
    let client = download_client().ok()?;
    let resp = crate::platform::http::send_with_timeout(client.get(url), "fetch offline extras")
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = crate::platform::http::read_response_bytes_bounded(resp, max_bytes)
        .await
        .ok()?;
    if bytes.is_empty() {
        return None;
    }
    String::from_utf8(bytes).ok()
}

async fn cache_offline_extras(track_id: &str, track: &MusicTrack) {
    let chapters_json = match track.chapters_url.as_deref() {
        Some(url) if !url.is_empty() => fetch_bounded_text(url, MAX_EXTRAS_BYTES).await,
        _ => None,
    };
    let transcript_text = match track.transcripts.first() {
        Some(t) if !t.url.is_empty() => fetch_bounded_text(&t.url, MAX_EXTRAS_BYTES).await,
        _ => None,
    };
    if chapters_json.is_none() && transcript_text.is_none() {
        return;
    }
    let bundle = OfflineBundle {
        track_id: track_id.to_string(),
        chapters_json,
        transcript_text,
        show_notes_html: None,
        updated_at: now_secs(),
    };
    let _ = super::db::upsert_offline_bundle(&bundle).await;
}

fn cleanup_cancel(id: &str) {
    with_cancel_registry(|registry| registry.remove(id));
}

fn finish_with_error(id: &str, message: String) {
    update_item(id, |stored| {
        stored.status = DownloadStatus::Failed;
        stored.error = Some(message.clone());
    });
    flush_item_to_db(id);
}

fn update_item(id: &str, mut apply: impl FnMut(&mut DownloadItem)) -> bool {
    let mut state = super::store::DOWNLOADS.write();
    let mut matched = false;
    for item in state.items.iter_mut() {
        if item.id == id {
            apply(item);
            matched = true;
        }
    }
    matched
}

fn flush_item_to_db(id: &str) {
    if let Some(item) = super::store::get_item_from_store(id) {
        crate::platform::spawn::spawn_detached(async move {
            let _ = super::db::upsert_item(&item).await;
        });
    }
}

// ---------------------------------------------------------------------------
// Storage accounting + eviction
// ---------------------------------------------------------------------------

async fn compute_storage_used() -> u64 {
    let root = super::resolver::media_dir();
    tokio::task::spawn_blocking(move || dir_size(&root))
        .await
        .unwrap_or(0)
}

fn dir_size(dir: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total += dir_size(&entry.path());
        } else {
            total += meta.len();
        }
    }
    total
}

async fn refresh_storage_used() {
    let used = compute_storage_used().await;
    super::store::set_storage_used(used);
}

// ---------------------------------------------------------------------------
// Android Auto browse cache mirror
// ---------------------------------------------------------------------------

/// Regenerate the "downloads" Android Auto browse cache from completed items.
fn refresh_downloads_browse_cache() {
    #[cfg(feature = "android_auto")]
    {
        let tracks: Vec<MusicTrack> = {
            let state = super::store::DOWNLOADS.read();
            state
                .items
                .iter()
                .filter(|i| i.status == DownloadStatus::Completed)
                .map(|i| {
                    let mut track = i.track.clone();
                    if let Some(rel) = &i.file_path {
                        track.media_url =
                            format!("file://{}", absolute_media_path(rel).display());
                    }
                    if let Some(art_rel) = &i.artwork_path {
                        track.album_art_url =
                            Some(format!("file://{}", absolute_media_path(art_rel).display()));
                    }
                    track
                })
                .collect()
        };
        if let Ok(json) = serde_json::to_string(&tracks) {
            std::mem::drop(tokio::task::spawn_blocking(move || {
                let _ = crate::platform::android_media::save_browse_cache("downloads", &json);
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_206_streams_partial() {
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::PARTIAL_CONTENT, 1024, false),
            ResumeAction::Stream { partial: true }
        );
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::PARTIAL_CONTENT, 0, true),
            ResumeAction::Stream { partial: true }
        );
    }

    #[test]
    fn classify_200_with_offset_discards_partial() {
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::OK, 500, false),
            ResumeAction::DiscardPartialAndStream
        );
    }

    #[test]
    fn classify_200_fresh_streams() {
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::OK, 0, false),
            ResumeAction::Stream { partial: false }
        );
    }

    #[test]
    fn classify_416_retries_once_then_fails() {
        // First 416 with a resume offset: discard the partial and re-request
        // without the Range header (must not stream the error body).
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::RANGE_NOT_SATISFIABLE, 500, false),
            ResumeAction::RetryWithoutRange
        );
        // A 416 after the no-range retry is a hard failure.
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::RANGE_NOT_SATISFIABLE, 0, true),
            ResumeAction::Fail("HTTP 416 Range Not Satisfiable".to_string())
        );
        // A 416 on a fresh start (no Range sent) is a hard failure.
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::RANGE_NOT_SATISFIABLE, 0, false),
            ResumeAction::Fail("HTTP 416 Range Not Satisfiable".to_string())
        );
    }

    #[test]
    fn classify_error_statuses_fail() {
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::FORBIDDEN, 500, false),
            ResumeAction::Fail("HTTP 403 Forbidden".to_string())
        );
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::NOT_FOUND, 0, false),
            ResumeAction::Fail("HTTP 404 Not Found".to_string())
        );
        assert_eq!(
            classify_resume_response(reqwest::StatusCode::INTERNAL_SERVER_ERROR, 0, true),
            ResumeAction::Fail("HTTP 500 Internal Server Error".to_string())
        );
    }

    fn dummy_download_item(id: &str, artwork_path: Option<&str>) -> DownloadItem {
        DownloadItem {
            id: id.to_string(),
            kind: MediaKind::Podcast,
            status: DownloadStatus::Completed,
            remote_url: format!("https://cdn.example/{id}.mp3"),
            file_path: Some(format!("podcasts/show/{id}.mp3")),
            artwork_path: artwork_path.map(str::to_string),
            bytes_downloaded: 1024,
            bytes_total: Some(1024),
            error: None,
            auto: false,
            created_at: 1,
            completed_at: Some(2),
            last_played_at: None,
            play_completed: false,
            track: MusicTrack {
                id: id.to_string(),
                title: id.to_string(),
                artist: "Show".to_string(),
                album: None,
                media_url: format!("https://cdn.example/{id}.mp3"),
                album_art_url: None,
                artist_art_url: None,
                duration: Some(60),
                artist_id: None,
                album_id: None,
                artist_npub: None,
                source: crate::stores::nostr_music::TrackSource::RssPodcast {
                    feed_url: "https://show.example/rss.xml".to_string(),
                    podcast_id: None,
                    episode_guid: id.to_string(),
                    podcast_title: "Show".to_string(),
                },
                msat_total: None,
                created_at: None,
                is_podcast: true,
                is_live_stream: false,
                value_block: None,
                chapters_url: None,
                transcripts: Vec::new(),
                description: None,
                alternate_enclosures: Vec::new(),
            },
        }
    }

    #[test]
    fn late_cancel_delete_aborts_completion_commit_and_non_deleted_clears_registry() {
        let deleted_id = format!("test-late-del-{}", std::process::id());
        let flag = std::sync::Arc::new(AtomicU8::new(CANCEL_RUN));
        with_cancel_registry(|reg| {
            reg.insert(deleted_id.clone(), flag.clone());
        });
        assert!(request_cancel(&deleted_id, CANCEL_DELETE));
        assert!(
            take_cancel_if_not_deleted(&deleted_id, &flag),
            "CANCEL_DELETE arriving during artwork/extras fetch must abort Completed commit"
        );
        cleanup_cancel(&deleted_id);

        let ok_id = format!("test-complete-ok-{}", std::process::id());
        let ok_flag = std::sync::Arc::new(AtomicU8::new(CANCEL_RUN));
        with_cancel_registry(|reg| {
            reg.insert(ok_id.clone(), ok_flag.clone());
        });
        assert!(!take_cancel_if_not_deleted(&ok_id, &ok_flag));
        // Registry entry was atomically removed, so subsequent delete() takes immediate delete_now().
        assert!(!request_cancel(&ok_id, CANCEL_DELETE));
    }

    #[test]
    fn artwork_ref_counting_preserves_shared_and_cleans_unreferenced() {
        let shared_art = "artwork/show-abc.jpg";
        let ep2 = dummy_download_item("ep-2", Some(shared_art));
        let other = dummy_download_item("ep-other", Some("artwork/other.jpg"));

        // Deleting ep-1 while ep-2 still references the show artwork must preserve it.
        assert_eq!(
            unreferenced_artwork_path(Some(shared_art), &[ep2.clone(), other.clone()]),
            None
        );

        // Once ep-2 is also removed, the artwork is unreferenced and eligible for deletion.
        assert_eq!(
            unreferenced_artwork_path(Some(shared_art), &[other]),
            Some(shared_art.to_string())
        );

        // Missing artwork path is always None.
        assert_eq!(unreferenced_artwork_path(None, &[ep2]), None);
    }

    #[test]
    fn find_orphaned_artwork_files_sweeps_only_unreferenced_non_tmp_files() {
        let tmp = std::env::temp_dir().join(format!(
            "nostrblue-dl-art-sweep-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp artwork dir");
        let keep = tmp.join("keep.jpg");
        let orphan = tmp.join("orphan.jpg");
        let in_flight = tmp.join("writing.jpg.tmp");
        std::fs::write(&keep, b"keep").unwrap();
        std::fs::write(&orphan, b"orphan").unwrap();
        std::fs::write(&in_flight, b"tmp").unwrap();

        let mut referenced = std::collections::HashSet::new();
        referenced.insert("artwork/keep.jpg".to_string());

        let found = find_orphaned_artwork_files(&tmp, &referenced);
        assert_eq!(found, vec![orphan]);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
