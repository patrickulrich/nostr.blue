//! Playback & artwork URL resolution: swap remote media and artwork URLs for
//! local ones when a completed download exists.
//!
//! - Android: `file://` URIs into app-internal storage (ExoPlayer reads
//!   these directly through `NativeAudioBridge`).
//! - Linux desktop: `http://127.0.0.1:{port}/{token}/...` served by the
//!   embedded Range-capable media server (WebView `<audio>` cannot load `file://`).
//! - Web: resolved asynchronously via `web_media` OPFS object URLs.

use super::identity;
use super::model::{DownloadItem, DownloadStatus};
use crate::stores::audio::music_player::MusicTrack;
use dioxus::prelude::ReadableExt;
use std::path::PathBuf;

/// Root directory for downloaded media (native only).
pub fn media_dir() -> PathBuf {
    crate::platform::storage::data_dir()
        .join("nostr-blue")
        .join("media")
}

/// Find a completed download item matching `track` by canonical ID or any legacy alias.
#[cfg(feature = "native")]
pub fn find_completed_item_for_track(track: &MusicTrack) -> Option<DownloadItem> {
    let candidates = identity::lookup_id_candidates(track);
    let state = super::store::DOWNLOADS.read();
    for cand in &candidates {
        if let Some(item) = state
            .items
            .iter()
            .find(|i| i.id == *cand && i.status == DownloadStatus::Completed)
        {
            return Some(item.clone());
        }
    }
    None
}

/// Absolute path of a completed download for `id`, if the file exists.
#[cfg(feature = "native")]
#[allow(dead_code)]
pub fn local_path_for(id: &str) -> Option<PathBuf> {
    let item = super::store::get_item_from_store(id)?;
    if item.status != DownloadStatus::Completed {
        return None;
    }
    let rel = item.file_path.as_ref()?;
    let path = media_dir().join(rel);
    path.is_file().then_some(path)
}

#[cfg(feature = "native")]
fn local_url_for_path(path: &std::path::Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    #[cfg(feature = "mobile_platform")]
    {
        Some(format!("file://{}", path.display()))
    }
    #[cfg(all(not(feature = "mobile_platform"), feature = "desktop"))]
    {
        let root = media_dir();
        let rel = path.strip_prefix(&root).ok()?;
        let rel_posix = rel.to_string_lossy().replace('\\', "/");
        super::server::local_url_for_rel(&rel_posix)
    }
    #[cfg(all(not(feature = "mobile_platform"), not(feature = "desktop")))]
    {
        let _ = path;
        None
    }
}

/// Resolve the playable URL for a track: local URL when downloaded, `None`
/// when the remote URL should be used.
#[cfg(feature = "native")]
pub fn resolve_playable_url(track: &MusicTrack) -> Option<String> {
    if track.is_live_stream || track.media_url.is_empty() {
        return None;
    }
    let item = find_completed_item_for_track(track)?;
    let rel = item.file_path.as_ref()?;
    let path = media_dir().join(rel);
    local_url_for_path(&path)
}

/// Resolve cached local cover artwork URL for a downloaded track, if cached.
#[cfg(feature = "native")]
pub fn resolve_local_artwork_url(track: &MusicTrack) -> Option<String> {
    let item = find_completed_item_for_track(track)?;
    let rel = item.artwork_path.as_ref()?;
    let path = media_dir().join(rel);
    local_url_for_path(&path)
}

/// Rewrite a track's `media_url` (and `album_art_url` when cached) in place
/// when a local copy exists.
#[cfg(feature = "native")]
pub fn rewrite_track(track: &mut MusicTrack) {
    if let Some(local) = resolve_playable_url(track) {
        log::info!("Using local media for {}: {}", track.id, local);
        track.media_url = local;
    }
    if let Some(local_art) = resolve_local_artwork_url(track) {
        track.album_art_url = Some(local_art);
    }
}

/// Rewrite every track of a playlist in place.
#[cfg(feature = "native")]
pub fn rewrite_playlist(playlist: &mut [MusicTrack]) {
    for track in playlist.iter_mut() {
        rewrite_track(track);
    }
}
