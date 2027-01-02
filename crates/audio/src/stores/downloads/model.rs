//! Data model for the on-device media downloads layer.
//!
//! These types are cross-platform so the web build can compile the store and
//! progress helpers (continue-listening works on web too); the download
//! engine itself is native-only (Android + Linux desktop). Many helpers are
//! therefore only consumed on native builds.
#![cfg_attr(feature = "web", allow(dead_code))]

use nostrblue_protocol::CompactSortExt;
use crate::stores::audio::music_player::MusicTrack;
use crate::stores::audio::nostr_music::TrackSource;
use serde::{Deserialize, Serialize};

/// Which library a downloaded file belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    Podcast,
    Music,
    Scripture,
}

impl MediaKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            MediaKind::Podcast => "podcast",
            MediaKind::Music => "music",
            MediaKind::Scripture => "scripture",
        }
    }

    pub fn from_str_value(value: &str) -> Self {
        match value {
            "podcast" => MediaKind::Podcast,
            "scripture" => MediaKind::Scripture,
            _ => MediaKind::Music,
        }
    }

    pub fn for_track(track: &MusicTrack) -> Self {
        match track.source {
            TrackSource::Bible { .. } | TrackSource::Quran { .. } => MediaKind::Scripture,
            TrackSource::NostrPodcast { .. } | TrackSource::RssPodcast { .. } => MediaKind::Podcast,
            TrackSource::Wavlake { .. }
            | TrackSource::Nostr { .. }
            | TrackSource::RssMusic { .. }
            | TrackSource::Radio { .. } => MediaKind::Music,
        }
    }
}

/// Lifecycle status of a download item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
}

impl DownloadStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            DownloadStatus::Queued => "queued",
            DownloadStatus::Downloading => "downloading",
            DownloadStatus::Paused => "paused",
            DownloadStatus::Completed => "completed",
            DownloadStatus::Failed => "failed",
        }
    }

    pub fn from_str_value(value: &str) -> Self {
        match value {
            "downloading" => DownloadStatus::Downloading,
            "paused" => DownloadStatus::Paused,
            "completed" => DownloadStatus::Completed,
            "failed" => DownloadStatus::Failed,
            _ => DownloadStatus::Queued,
        }
    }
}

/// A single downloadable unit, keyed by canonical track ID.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DownloadItem {
    pub id: String,
    pub kind: MediaKind,
    pub status: DownloadStatus,
    pub remote_url: String,
    /// File path relative to the media root dir (posix separators).
    pub file_path: Option<String>,
    /// Cached offline artwork path relative to media root dir (optional).
    #[serde(default)]
    pub artwork_path: Option<String>,
    pub bytes_downloaded: u64,
    pub bytes_total: Option<u64>,
    pub error: Option<String>,
    /// Whether this was auto-downloaded (subject to retention/LRU eviction).
    pub auto: bool,
    pub created_at: u64,
    pub completed_at: Option<u64>,
    /// Unix timestamp when this item was last played (for LRU / grace-period cleanup).
    #[serde(default)]
    pub last_played_at: Option<u64>,
    /// True once playback reached ≥95% or ended naturally.
    #[serde(default)]
    pub play_completed: bool,
    /// Snapshot of the track for offline hydration.
    pub track: MusicTrack,
}

impl DownloadItem {
    /// Progress in `[0.0, 1.0]` when computable.
    pub fn progress(&self) -> Option<f64> {
        self.bytes_total
            .filter(|total| *total > 0)
            .map(|total| (self.bytes_downloaded as f64 / total as f64).clamp(0.0, 1.0))
    }
}

/// Device-local download management settings. Persisted via
/// `platform::storage` (localStorage on web, settings.json on native) —
/// deliberately NOT part of the synced NIP-78 preference blobs because
/// storage policy is per-device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DownloadSettings {
    #[serde(default = "default_wifi_only")]
    pub wifi_only: bool,
    /// How many of the newest episodes to auto-download per show that has
    /// auto-download enabled (show-page toggle). 0 disables enqueuing.
    #[serde(default = "default_episodes_per_show")]
    pub episodes_per_show: u32,
    /// Retention: keep at most this many auto-downloaded episodes per show;
    /// older ones are evicted during sync. Manual downloads are never
    /// evicted.
    #[serde(default = "default_keep_per_show")]
    pub keep_per_show: u32,
    /// Master switch; when false no new download starts.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Optional total auto-download storage ceiling in MiB (`None` = unlimited).
    /// Manual downloads are never evicted by this ceiling.
    #[serde(default)]
    pub storage_cap_mb: Option<u64>,
    /// Delete auto-downloaded episodes after playback completes (≥95%).
    #[serde(default)]
    pub auto_delete_after_played: bool,
    /// Grace period in hours after playback completion before auto-deletion.
    #[serde(default = "default_grace_hours")]
    pub auto_delete_grace_hours: u32,
    /// Also cache show/album cover artwork locally alongside audio files.
    #[serde(default = "default_true")]
    pub include_offline_artwork: bool,
    /// Also cache chapters & transcripts locally alongside podcast audio.
    #[serde(default = "default_true")]
    pub include_offline_extras: bool,
}

fn default_wifi_only() -> bool {
    true
}

fn default_episodes_per_show() -> u32 {
    3
}

fn default_keep_per_show() -> u32 {
    3
}

fn default_enabled() -> bool {
    true
}

fn default_grace_hours() -> u32 {
    24
}

fn default_true() -> bool {
    true
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            wifi_only: default_wifi_only(),
            episodes_per_show: default_episodes_per_show(),
            keep_per_show: default_keep_per_show(),
            enabled: default_enabled(),
            storage_cap_mb: None,
            auto_delete_after_played: false,
            auto_delete_grace_hours: default_grace_hours(),
            include_offline_artwork: true,
            include_offline_extras: true,
        }
    }
}

/// Per-show playback & offline preferences persisted in SQLite `show_settings`
/// (native) or `platform::storage` (web).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ShowSettings {
    pub show_key: String,
    pub playback_speed: Option<f64>,
    pub skip_intro_secs: u32,
    pub skip_outro_secs: u32,
    pub auto_download: bool,
    pub auto_queue: bool,
    pub keep_episodes: Option<u32>,
}

/// Offline sidecar metadata bundle cached alongside a downloaded podcast episode
/// so chapters, transcripts, and show notes open instantly with no network.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct OfflineBundle {
    pub track_id: String,
    pub chapters_json: Option<String>,
    pub transcript_text: Option<String>,
    pub show_notes_html: Option<String>,
    pub updated_at: u64,
}

/// Cached show (podcast feed) record for offline browsing and auto-download.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ShowCacheEntry {
    /// Stable key: `rss:{guid}`, `rss:{feed_url}`, or `nostr:{coordinate}`.
    pub show_key: String,
    pub title: Option<String>,
    pub image: Option<String>,
    pub feed_url: Option<String>,
    pub auto_download: bool,
    pub last_synced_at: Option<u64>,
    /// High-water mark: newest episode publish date already seen (unix secs).
    pub last_episode_date: Option<u64>,
}

/// A persisted playback position for continue-listening.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaybackPosition {
    pub position_secs: f64,
    pub duration_secs: Option<f64>,
    pub updated_at: u64,
}

/// Derive the stable cache key for a show/collection from a track's source routing.
pub fn show_key_for_track(track: &MusicTrack) -> Option<String> {
    super::identity::canonical_collection_key(track)
}

/// Pure, unit-tested planner deciding which new episodes from a show feed
/// should be enqueued for automatic download.
///
/// Honors `settings.enabled`, per-show `episodes_per_show` quota, skips live
/// streams and non-HTTP URLs, skips items already known in `known_ids` (by any
/// canonical or legacy candidate ID), and picks newest episodes first.
pub fn plan_auto_downloads<'a>(
    episodes: &'a [MusicTrack],
    known_ids: &std::collections::HashSet<String>,
    settings: &DownloadSettings,
    per_show_override: Option<u32>,
) -> Vec<&'a MusicTrack> {
    let target = per_show_override.unwrap_or(settings.episodes_per_show) as usize;
    if !settings.enabled || target == 0 {
        return Vec::new();
    }
    let mut candidates: Vec<&MusicTrack> = episodes
        .iter()
        .filter(|t| !t.is_live_stream && t.media_url.starts_with("http"))
        .collect();
    candidates.sort_compact_by_key(|t| std::cmp::Reverse(t.created_at.unwrap_or(0)));
    let mut chosen = Vec::new();
    for track in candidates {
        if chosen.len() >= target {
            break;
        }
        let already_known = super::identity::lookup_id_candidates(track)
            .iter()
            .any(|cand| known_ids.contains(cand));
        if already_known {
            continue;
        }
        chosen.push(track);
    }
    chosen
}

/// Pure, unit-tested eviction planner selecting AUTO-downloaded items to delete
/// based on:
/// 1. Per-show `keep_per_show` retention (keeps newest `keep` auto items per show)
/// 2. `auto_delete_after_played` + `auto_delete_grace_hours` for finished auto items
/// 3. Optional `storage_cap_mb` ceiling (evicts oldest/least-recently-played auto items)
///
/// **Invariant**: Manual downloads (`item.auto == false`) are NEVER returned as victims.
pub fn select_cleanup_victims(
    items: &[DownloadItem],
    settings: &DownloadSettings,
    now_secs: u64,
    per_show_keep: &std::collections::HashMap<String, u32>,
) -> Vec<String> {
    let mut victims = std::collections::HashSet::<String>::new();

    // 1. Played auto-downloads past grace window.
    if settings.auto_delete_after_played {
        let grace_secs = (settings.auto_delete_grace_hours as u64).saturating_mul(3600);
        for item in items {
            if !item.auto || !item.play_completed {
                continue;
            }
            let played_at = item
                .last_played_at
                .or(item.completed_at)
                .unwrap_or(item.created_at);
            if now_secs.saturating_sub(played_at) >= grace_secs {
                victims.insert(item.id.clone());
            }
        }
    }

    // 2. Per-show retention for auto-downloaded episodes.
    let mut by_show: std::collections::HashMap<String, Vec<&DownloadItem>> =
        std::collections::HashMap::new();
    for item in items {
        if !item.auto || victims.contains(&item.id) {
            continue;
        }
        if let Some(show_key) = show_key_for_track(&item.track) {
            by_show.entry(show_key).or_default().push(item);
        }
    }
    for (show_key, mut group) in by_show {
        let keep = per_show_keep
            .get(&show_key)
            .copied()
            .unwrap_or(settings.keep_per_show) as usize;
        if keep == 0 || group.len() <= keep {
            continue;
        }
        group.sort_compact_by_key(|i| {
            std::cmp::Reverse(
                i.track
                    .created_at
                    .unwrap_or_else(|| i.completed_at.unwrap_or(i.created_at)),
            )
        });
        for extra in group.into_iter().skip(keep) {
            victims.insert(extra.id.clone());
        }
    }

    // 3. Optional total storage cap (evict oldest auto-downloaded items until under cap).
    if let Some(cap_mb) = settings.storage_cap_mb
        && cap_mb > 0
    {
        let cap_bytes = cap_mb.saturating_mul(1024 * 1024);
        let mut remaining_bytes: u64 = items
            .iter()
            .filter(|i| !victims.contains(&i.id))
            .map(|i| i.bytes_downloaded)
            .sum();
        if remaining_bytes > cap_bytes {
            let mut auto_pool: Vec<&DownloadItem> = items
                .iter()
                .filter(|i| i.auto && !victims.contains(&i.id))
                .collect();
            // Evict completed-play items first, then oldest completed/created.
            auto_pool.sort_compact_by_key(|i| {
                (
                    !i.play_completed,
                    i.last_played_at
                        .or(i.completed_at)
                        .unwrap_or(i.created_at),
                )
            });
            for cand in auto_pool {
                if remaining_bytes <= cap_bytes {
                    break;
                }
                victims.insert(cand.id.clone());
                remaining_bytes = remaining_bytes.saturating_sub(cand.bytes_downloaded);
            }
        }
    }

    let mut ordered: Vec<String> = victims.into_iter().collect();
    ordered.sort();
    ordered
}

/// Sanitize an arbitrary identifier into a filesystem-safe path component.
/// A short deterministic hash suffix guards against collisions after
/// character replacement.
pub fn safe_component(raw: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    raw.hash(&mut hasher);
    let hash = hasher.finish();
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    format!("{sanitized}-{hash:016x}")
}

/// Guess a file extension from a remote media URL.
pub fn extension_for_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp3" | "m4a" | "aac" | "ogg" | "oga" | "opus" | "wav" | "flac" | "webm" | "mp4" => ext,
        _ => "mp3".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_safe_component_is_deterministic_and_fs_safe() {
        let a = safe_component("rss-podcast:https://example.com/feed.xml:guid#1");
        let b = safe_component("rss-podcast:https://example.com/feed.xml:guid#1");
        assert_eq!(a, b);
        assert!(!a.contains(':') && !a.contains('/') && !a.contains('#') && !a.contains('.'));
        assert!(a.len() > 16);
    }

    #[test]
    fn test_safe_component_strips_consecutive_dots() {
        for raw in ["ep..1", "a..b", "...", "part...2", "../secret"] {
            let out = safe_component(raw);
            assert!(!out.contains(".."), "{raw} -> {out} must not contain '..'");
            assert!(!out.contains('.'), "{raw} -> {out} must not contain '.'");
        }
    }

    #[test]
    fn test_extension_for_url() {
        assert_eq!(extension_for_url("https://x.com/a/b.mp3?token=1"), "mp3");
        assert_eq!(extension_for_url("https://x.com/audio.Enclosure.M4A"), "m4a");
        assert_eq!(extension_for_url("https://x.com/no-ext"), "mp3");
    }

    #[test]
    fn test_status_roundtrip() {
        for status in [
            DownloadStatus::Queued,
            DownloadStatus::Downloading,
            DownloadStatus::Paused,
            DownloadStatus::Completed,
            DownloadStatus::Failed,
        ] {
            assert_eq!(
                DownloadStatus::from_str_value(status.as_str()),
                status,
                "roundtrip failed for {status:?}"
            );
        }
    }

    #[test]
    fn test_settings_defaults_deserialize_minimal() {
        let parsed: DownloadSettings = serde_json::from_str("{}").unwrap();
        assert!(parsed.wifi_only);
        assert_eq!(parsed.episodes_per_show, 3);
        assert_eq!(parsed.keep_per_show, 3);
        assert!(parsed.enabled);
    }

    #[test]
    fn test_settings_ignores_legacy_max_storage_field() {
        // Settings persisted before the storage cap was removed still
        // contain max_storage_mb; serde must ignore it.
        let json = r#"{"wifi_only":false,"max_storage_mb":4096,"episodes_per_show":5,"keep_per_show":2,"enabled":true}"#;
        let parsed: DownloadSettings = serde_json::from_str(json).unwrap();
        assert!(!parsed.wifi_only);
        assert_eq!(parsed.episodes_per_show, 5);
        assert_eq!(parsed.keep_per_show, 2);
    }

    #[test]
    fn test_media_kind_classifies_scripture_separately_from_podcast() {
        let mut t = MusicTrack {
            id: "bible-BSB-GEN-1-gilbert".to_string(),
            title: "Genesis 1".to_string(),
            artist: "gilbert".to_string(),
            album: None,
            media_url: "https://bible.helloao.org/audio.mp3".to_string(),
            album_art_url: None,
            artist_art_url: None,
            duration: Some(300),
            artist_id: None,
            album_id: None,
            artist_npub: None,
            source: TrackSource::Bible {
                translation: "BSB".to_string(),
                book: "GEN".to_string(),
                chapter: 1,
                reader: "gilbert".to_string(),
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
        };
        assert_eq!(MediaKind::for_track(&t), MediaKind::Scripture);
        t.source = TrackSource::Quran {
            reciter: "ar.alafasy".to_string(),
            surah: 1,
            ayah: Some(1),
        };
        assert_eq!(MediaKind::for_track(&t), MediaKind::Scripture);
    }

    #[test]
    fn test_cleanup_victims_never_evicts_manual_downloads() {
        let make_item = |id: &str, auto: bool, bytes: u64, created: u64, played: bool| {
            let track = MusicTrack {
                id: id.to_string(),
                title: id.to_string(),
                artist: "Show".to_string(),
                album: None,
                media_url: format!("https://cdn.example.com/{id}.mp3"),
                album_art_url: None,
                artist_art_url: None,
                duration: Some(600),
                artist_id: None,
                album_id: None,
                artist_npub: None,
                source: TrackSource::RssPodcast {
                    feed_url: "https://example.com/feed.xml".to_string(),
                    podcast_id: None,
                    episode_guid: id.to_string(),
                    podcast_title: "Show".to_string(),
                },
                msat_total: None,
                created_at: Some(created),
                is_podcast: true,
                is_live_stream: false,
                value_block: None,
                chapters_url: None,
                transcripts: Vec::new(),
                description: None,
                alternate_enclosures: Vec::new(),
            };
            DownloadItem {
                id: id.to_string(),
                kind: MediaKind::Podcast,
                status: DownloadStatus::Completed,
                remote_url: track.media_url.clone(),
                file_path: Some(format!("podcasts/{id}.mp3")),
                artwork_path: None,
                bytes_downloaded: bytes,
                bytes_total: Some(bytes),
                error: None,
                auto,
                created_at: created,
                completed_at: Some(created),
                last_played_at: played.then_some(created),
                play_completed: played,
                track,
            }
        };
        let items = vec![
            make_item("manual-1", false, 50 * 1024 * 1024, 100, true),
            make_item("auto-old-played", true, 20 * 1024 * 1024, 200, true),
            make_item("auto-mid", true, 20 * 1024 * 1024, 300, false),
            make_item("auto-new", true, 20 * 1024 * 1024, 400, false),
        ];
        let settings = DownloadSettings {
            keep_per_show: 2,
            auto_delete_after_played: true,
            auto_delete_grace_hours: 1,
            storage_cap_mb: Some(80),
            ..DownloadSettings::default()
        };
        let victims = select_cleanup_victims(
            &items,
            &settings,
            10_000,
            &std::collections::HashMap::new(),
        );
        assert!(victims.contains(&"auto-old-played".to_string()));
        assert!(victims.contains(&"auto-mid".to_string()));
        assert!(!victims.contains(&"manual-1".to_string()));
        assert!(!victims.contains(&"auto-new".to_string()));
    }
}
