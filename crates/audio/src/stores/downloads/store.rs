//! Global reactive state and cross-platform actions for the unified downloads layer.
//!
//! Works across both Native (SQLite WAL v2) and Web WASM (OPFS manual downloads).

use nostrblue_protocol::CompactSortExt;
use super::identity;
use super::model::{DownloadItem, DownloadSettings, DownloadStatus, MediaKind};
use crate::stores::audio::music_player::MusicTrack;
use dioxus::prelude::*;
use dioxus_stores::Store;
use std::sync::atomic::{AtomicBool, Ordering};

const SETTINGS_KEY: &str = "downloads_settings";

/// Process-global mirror of `DownloadSettings::wifi_only`, defaulting to `true`
/// (fail-closed) so `DownloadsRuntimePort::is_wifi_only()` works safely before
/// the Dioxus runtime mounts and across Activity recreation.
static WIFI_ONLY_PREF: AtomicBool = AtomicBool::new(true);
static WIFI_ONLY_HYDRATED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, PartialEq, Store)]
pub struct DownloadsState {
    pub items: Vec<DownloadItem>,
    pub settings: DownloadSettings,
    /// Total bytes occupied by downloaded audio media.
    pub storage_used_bytes: u64,
    /// True while a library sync pass is running (native).
    pub sync_running: bool,
    pub last_sync_at: Option<u64>,
    /// True when browser OPFS is supported on Web WASM (always false on native).
    pub web_opfs_supported: bool,
}

#[allow(clippy::derivable_impls)]
impl Default for DownloadsState {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            settings: DownloadSettings::default(),
            storage_used_bytes: 0,
            sync_running: false,
            last_sync_at: None,
            web_opfs_supported: cfg!(feature = "web"),
        }
    }
}

pub static DOWNLOADS: GlobalStore<DownloadsState> = Global::new(DownloadsState::default);

/// Grouped downloaded collection (podcast show, Bible book, or Quran surah).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub struct DownloadedCollection {
    pub collection_key: String,
    pub title: String,
    pub image: Option<String>,
    pub downloaded_count: usize,
    pub bytes: u64,
    pub latest_at: Option<u64>,
    pub tracks: Vec<MusicTrack>,
}

/// Boot-time initialization. On native opens pooled SQLite WAL v2 and hydrates
/// the store; on web loads settings and hydrates the browser OPFS manifest.
///
/// Safe to call before the Dioxus runtime launches (e.g. from native
/// `lifecycle_wiring::register_all()`): persisted preferences and SQLite are
/// initialized immediately, while reactive `GlobalStore` writes and
/// runtime-bound loaders run once a Dioxus runtime is active.
pub fn init_downloads() {
    let settings = hydrate_settings_from_storage();
    #[cfg(feature = "native")]
    {
        if let Err(e) = super::db::init_db() {
            log::error!("Failed to initialize downloads database: {}", e);
        }
    }
    if dioxus::core::Runtime::try_current().is_some() {
        DOWNLOADS.write().settings = settings;
        #[cfg(feature = "native")]
        super::manager::spawn_loader();
        #[cfg(feature = "web")]
        super::web_media::spawn_web_loader();
    }
}

fn hydrate_settings_from_storage() -> DownloadSettings {
    let settings = crate::platform::storage::get::<DownloadSettings>(SETTINGS_KEY)
        .unwrap_or_default();
    WIFI_ONLY_PREF.store(settings.wifi_only, Ordering::Release);
    WIFI_ONLY_HYDRATED.store(true, Ordering::Release);
    settings
}

/// Read the active `wifi_only` policy without requiring a mounted Dioxus
/// runtime. Lazily hydrates from device storage if not yet loaded, defaulting
/// to `true` (fail-closed).
pub fn current_wifi_only() -> bool {
    if !WIFI_ONLY_HYDRATED.load(Ordering::Acquire) {
        return hydrate_settings_from_storage().wifi_only;
    }
    WIFI_ONLY_PREF.load(Ordering::Acquire)
}

#[cfg(feature = "native")]
pub fn save_settings(settings: DownloadSettings) {
    WIFI_ONLY_PREF.store(settings.wifi_only, Ordering::Release);
    WIFI_ONLY_HYDRATED.store(true, Ordering::Release);
    if let Err(e) = crate::platform::storage::set(SETTINGS_KEY, &settings) {
        log::warn!("Failed to persist download settings: {}", e);
    }
    DOWNLOADS.write().settings = settings;
    super::manager::wake_worker();
    super::manager::run_cleanup_pass();
}

#[cfg(feature = "native")]
pub fn update_settings(mut apply: impl FnMut(&mut DownloadSettings)) {
    let mut state = DOWNLOADS.write();
    apply(&mut state.settings);
    let settings = state.settings.clone();
    drop(state);
    save_settings(settings);
}

pub fn remove_item_from_store(id: &str) {
    DOWNLOADS.write().items.retain(|i| i.id != id);
}

pub fn get_item_from_store(id: &str) -> Option<DownloadItem> {
    DOWNLOADS
        .read()
        .items
        .iter()
        .find(|i| i.id == id)
        .cloned()
}

/// Find a download item matching `track` by canonical ID or any legacy alias.
pub fn find_item_for_track(track: &MusicTrack) -> Option<DownloadItem> {
    let candidates = identity::lookup_id_candidates(track);
    let state = DOWNLOADS.read();
    for cand in &candidates {
        if let Some(item) = state.items.iter().find(|i| i.id == *cand) {
            return Some(item.clone());
        }
    }
    None
}

/// Return the stored download ID if `track` has a completed download (by canonical or legacy ID).
#[allow(dead_code)]
pub fn completed_download_id_for_track(track: &MusicTrack) -> Option<String> {
    find_item_for_track(track)
        .filter(|i| i.status == DownloadStatus::Completed)
        .map(|i| i.id)
}

/// Cross-platform manual enqueue for a single track (Native SQLite or Web OPFS).
pub fn enqueue_manual(track: &MusicTrack) -> bool {
    #[cfg(feature = "native")]
    {
        super::manager::enqueue(track, false)
    }
    #[cfg(feature = "web")]
    {
        super::web_media::enqueue_web(track)
    }
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    {
        let _ = track;
        false
    }
}

/// Cross-platform bulk manual enqueue (e.g. "Download Album", "Download Playlist", "Download Surah").
#[allow(dead_code)]
pub fn enqueue_many_manual(tracks: &[MusicTrack]) -> usize {
    #[cfg(feature = "native")]
    {
        super::manager::enqueue_many(tracks, false)
    }
    #[cfg(feature = "web")]
    {
        super::web_media::enqueue_many_web(tracks)
    }
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    {
        let _ = tracks;
        0
    }
}

/// Cross-platform pause (native pauses Range stream; web cancels active transfer).
pub fn pause_download(id: &str) {
    #[cfg(feature = "native")]
    super::manager::pause(id);
    #[cfg(feature = "web")]
    super::web_media::delete_web(id);
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    let _ = id;
}

/// Cross-platform resume.
pub fn resume_download(id: &str) {
    #[cfg(feature = "native")]
    super::manager::resume(id);
    #[cfg(feature = "web")]
    super::web_media::retry_web(id);
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    let _ = id;
}

/// Cross-platform retry.
pub fn retry_download(id: &str) {
    #[cfg(feature = "native")]
    super::manager::retry(id);
    #[cfg(feature = "web")]
    super::web_media::retry_web(id);
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    let _ = id;
}

/// Cross-platform delete of a single downloaded item.
pub fn delete_download(id: &str) {
    #[cfg(feature = "native")]
    super::manager::delete(id);
    #[cfg(feature = "web")]
    super::web_media::delete_web(id);
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    let _ = id;
}

/// Cross-platform clear of all downloaded audio items.
pub fn delete_all_downloads() {
    #[cfg(feature = "native")]
    super::manager::delete_all();
    #[cfg(feature = "web")]
    super::web_media::delete_all_web();
}

/// Completed downloaded items grouped by show/book/surah for a given `MediaKind`.
#[allow(dead_code)]
pub fn downloaded_collections(kind: MediaKind) -> Vec<DownloadedCollection> {
    let items: Vec<DownloadItem> = {
        let state = DOWNLOADS.read();
        state
            .items
            .iter()
            .filter(|i| i.kind == kind && i.status == DownloadStatus::Completed)
            .cloned()
            .collect()
    };
    let mut collections: Vec<DownloadedCollection> = Vec::new();
    for item in items {
        let collection_key = identity::canonical_collection_key(&item.track)
            .unwrap_or_else(|| kind.as_str().to_string());
        let title = match kind {
            MediaKind::Scripture => item
                .track
                .album
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| item.track.title.clone()),
            _ => {
                if item.track.artist.is_empty() {
                    item.track
                        .album
                        .clone()
                        .unwrap_or_else(|| "Unknown Show".to_string())
                } else {
                    item.track.artist.clone()
                }
            }
        };
        let image = item.track.album_art_url.clone();
        let ts = item.completed_at.or(item.track.created_at);
        let entry = match collections
            .iter_mut()
            .find(|c| c.collection_key == collection_key)
        {
            Some(existing) => existing,
            None => {
                collections.push(DownloadedCollection {
                    collection_key,
                    title,
                    image,
                    downloaded_count: 0,
                    bytes: 0,
                    latest_at: None,
                    tracks: Vec::new(),
                });
                collections.last_mut().expect("just pushed")
            }
        };
        entry.downloaded_count += 1;
        entry.bytes = entry.bytes.saturating_add(item.bytes_downloaded);
        entry.latest_at = entry.latest_at.max(ts);
        entry.tracks.push(item.track);
    }
    collections.sort_compact_by_key(|c| std::cmp::Reverse(c.latest_at));
    collections
}

/// Completed downloaded music tracks, newest completion first.
pub fn downloaded_music_tracks() -> Vec<MusicTrack> {
    let mut items: Vec<DownloadItem> = {
        let state = DOWNLOADS.read();
        state
            .items
            .iter()
            .filter(|i| i.kind == MediaKind::Music && i.status == DownloadStatus::Completed)
            .cloned()
            .collect()
    };
    items.sort_compact_by_key(|item| std::cmp::Reverse(item.completed_at));
    items.into_iter().map(|i| i.track).collect()
}

/// Original remote URL for a track whose in-memory `media_url` may have been
/// rewritten to a local one by the resolver. Falls back to the given URL.
#[cfg(feature = "native")]
pub fn original_track_url(track: &MusicTrack) -> String {
    if !track.media_url.starts_with("file://")
        && !track.media_url.starts_with("http://127.0.0.1:")
    {
        return track.media_url.clone();
    }
    find_item_for_track(track)
        .map(|i| i.remote_url)
        .unwrap_or_else(|| track.media_url.clone())
}

#[allow(dead_code)]
pub fn is_downloaded(id: &str) -> bool {
    DOWNLOADS
        .read()
        .items
        .iter()
        .any(|i| i.id == id && i.status == DownloadStatus::Completed)
}

#[allow(dead_code)]
pub fn set_storage_used(bytes: u64) {
    DOWNLOADS.write().storage_used_bytes = bytes;
}

#[allow(dead_code)]
pub fn set_sync_running(running: bool) {
    DOWNLOADS.write().sync_running = running;
}

#[allow(dead_code)]
pub fn set_last_sync(now: u64) {
    DOWNLOADS.write().last_sync_at = Some(now);
}
