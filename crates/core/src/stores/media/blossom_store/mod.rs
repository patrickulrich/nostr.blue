//! Modular Blossom media store (BUD-01 through BUD-13, Local Blossom Cache,
//! and Blossom HLS bundle support).

pub mod auth;
pub mod inventory;
pub mod local_cache;
pub mod references;
pub mod servers;
pub mod sync_queue;
pub mod transfer;

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use auth::{
    build_read_auth_event_builder, encode_bud11_auth_header_url_safe,
    is_host_allowed_for_read_auth, normalize_read_auth_host, sign_read_auth_header,
    ReadAuthContext, READ_AUTH_TTL_SECS,
};
pub use inventory::{
    is_fully_mirrored, list_files, BlobPresenceState, ServerPresence, LAST_FETCH_TIME,
    MEDIA_ERROR, MEDIA_ITEMS, MEDIA_LOADING,
};
pub use local_cache::{
    build_local_cache_url, is_local_cache_available, probe_local_blossom_cache, LocalCacheStatus,
    LOCAL_BLOSSOM_CACHE_URL, LOCAL_CACHE_STATUS,
};
pub use references::{find_blob_references, BlobReference, REFERENCED_BLOBS};
pub use servers::{
    add_server, fetch_user_servers, get_primary_server, get_servers, move_server_down,
    move_server_up, parse_server_tags, peek_servers, probe_server, publish_user_servers,
    remove_server, set_as_preferred, set_servers, BlossomServersStoreStoreExt, ServerHealth,
    ServerHealthInfo, BLOSSOM_SERVERS, BLOSSOM_SERVERS_REMOTE_FOUND, DEFAULT_SERVER,
    KIND_USER_BLOSSOM_SERVERS, RECOMMENDED_DEFAULT_SERVERS, RECOMMENDED_SERVER_PRESETS,
    SERVERS_LOADED, SERVER_HEALTH,
};
pub use sync_queue::{
    cancel_sync_queue, clear_finished_sync_jobs, enqueue_mirror_blob, enqueue_mirror_expiring,
    enqueue_mirror_hls_bundle, enqueue_sync_all_gaps, BlossomSyncJobStatus,
    BlossomSyncQueueStoreStoreExt, BLOSSOM_SYNC_QUEUE,
};
pub use transfer::{
    build_blossom_uri, delete_blob_with_keys, delete_file, delete_file_from_server, delete_files,
    dim_from_nip94, download_blob_checked, download_blob_with_payment,
    download_public_blob_unauthenticated, extract_image_placeholder_meta, import_blossom_uri,
    import_from_external_server, is_image_compressible, preflight_upload_check, report_blob_dual,
    upload_audio, upload_encrypted_blob, upload_encrypted_blob_ephemeral,
    upload_encrypted_blob_with_keys, upload_file_with_meta, upload_file_with_options,
    upload_image_with_meta, upload_raw_blob_with_signer, ExternalImportSummary,
    PreflightCheckResult, PreflightStatus, UploadPath, UPLOAD_PROGRESS,
};
#[cfg(feature = "mostro")]
pub use transfer::download_blob;
#[cfg(feature = "code_hosting")]
pub use transfer::upload_file;

/// Upload optimization preference persisted inside `UserPrefsBlob`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlossomOptimizationMode {
    /// Use BUD-05 `PUT /media` on the trusted processing server (or primary)
    /// when supported, falling back to local optimization / raw upload.
    #[default]
    ServerBud05,
    /// Only optimize locally (PNG/JPEG re-encode + EXIF strip), then upload via
    /// BUD-13 `PUT /<sha256>` / BUD-02 `PUT /upload`.
    ClientLocal,
    /// Upload exact original bytes unmodified (no compression, no BUD-05).
    RawOriginal,
}

impl BlossomOptimizationMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::ServerBud05 => "Server Optimize (BUD-05)",
            Self::ClientLocal => "Client Optimize",
            Self::RawOriginal => "Raw Exact Bytes",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::ServerBud05 => "Optimize supported media via BUD-05 /media before mirroring.",
            Self::ClientLocal => "Compress PNG/JPEG and strip EXIF locally, then upload exact bytes.",
            Self::RawOriginal => "Preserve every byte untouched (best for originals & archives).",
        }
    }
}

/// Gallery presentation layout on `/blossom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlossomViewMode {
    #[default]
    Grid,
    Table,
}

/// Grid card density on `/blossom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlossomZoomDensity {
    Small,
    #[default]
    Medium,
    Large,
}

/// Sort order on `/blossom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlossomSort {
    #[default]
    Newest,
    Largest,
    MostReplicated,
    GapsFirst,
    ExpiringSoon,
}

/// Persisted Blossom preferences stored inside encrypted `UserPrefsBlob`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlossomPrefsData {
    #[serde(default)]
    pub optimization_mode: BlossomOptimizationMode,
    /// Optional designated BUD-05 trusted processing server URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_media_server: Option<String>,
    /// Auto-probe `http://127.0.0.1:24242` local Blossom cache on native/localhost.
    #[serde(default = "default_true")]
    pub use_local_blossom_cache: bool,
    #[serde(default)]
    pub view_mode: BlossomViewMode,
    #[serde(default)]
    pub zoom_density: BlossomZoomDensity,
}

fn default_true() -> bool {
    true
}

impl Default for BlossomPrefsData {
    fn default() -> Self {
        Self {
            optimization_mode: BlossomOptimizationMode::ServerBud05,
            trusted_media_server: None,
            use_local_blossom_cache: true,
            view_mode: BlossomViewMode::Grid,
            zoom_density: BlossomZoomDensity::Medium,
        }
    }
}

/// Active Blossom preferences (synced in `UserPrefsBlob`).
pub static BLOSSOM_PREFS: GlobalSignal<BlossomPrefsData> = Signal::global(BlossomPrefsData::default);

/// Legacy boolean toggle mirrored from `BLOSSOM_PREFS.optimization_mode` so
/// existing call sites stay 100% compatible.
pub static MEDIA_OPTIMIZATION_ENABLED: GlobalSignal<bool> = Signal::global(|| true);

/// Update Blossom preferences, sync legacy signal, and enqueue encrypted
/// `UserPrefsBlob` persistence.
pub async fn update_blossom_prefs(prefs: BlossomPrefsData) {
    let opt_enabled = prefs.optimization_mode != BlossomOptimizationMode::RawOriginal;
    *MEDIA_OPTIMIZATION_ENABLED.write() = opt_enabled;
    *BLOSSOM_PREFS.write() = prefs;
    crate::lifecycle::run_prefs_cache_snapshot_hooks();
    if crate::stores::auth_store::is_authenticated() {
        crate::lifecycle::run_prefs_enqueue_main_hooks().await;
    }
}

/// Apply Blossom preferences loaded from `UserPrefsBlob`.
pub fn apply_blossom_prefs(prefs: BlossomPrefsData) {
    let opt_enabled = prefs.optimization_mode != BlossomOptimizationMode::RawOriginal;
    *MEDIA_OPTIMIZATION_ENABLED.write() = opt_enabled;
    *BLOSSOM_PREFS.write() = prefs;
}

/// Snapshot current Blossom preferences for `UserPrefsBlob`.
pub fn snapshot_blossom_prefs() -> Option<BlossomPrefsData> {
    Some(BLOSSOM_PREFS.peek().clone())
}

/// Convert a UI server selector's chosen URL into the `Option<String>` expected
/// by `upload_image` / `upload_file` / `upload_audio`: returns `None` when the
/// user kept their primary server so multi-server failover and BUD-13/BUD-04
/// auto-mirroring stay active, and `Some(url)` only when explicitly overriding
/// with a non-primary server.
pub fn upload_target_for_selection(selected_server: &str) -> Option<String> {
    let trimmed = selected_server.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let primary = get_primary_server();
    let primary_trimmed = primary.trim().trim_end_matches('/');
    if trimmed.eq_ignore_ascii_case(primary_trimmed) {
        None
    } else {
        Some(selected_server.to_string())
    }
}

/// Represents a media item stored on Blossom servers (BUD-01 through BUD-13).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    /// SHA-256 hash of the file (unique identifier).
    pub sha256: String,
    /// MIME type (e.g., `"image/png"`, `"video/mp4"`).
    pub mime_type: String,
    /// Primary URL where file is hosted.
    pub url: String,
    /// File size in bytes.
    pub size: u64,
    /// Upload timestamp (Unix epoch seconds).
    pub uploaded: u64,
    /// List of mirror URLs where file is also available.
    #[serde(default)]
    pub mirrors: Vec<String>,
    /// Per-server presence matrix (including advisory BUD-01 `Sunset`).
    #[serde(default)]
    pub presence: Vec<ServerPresence>,
    /// Server-returned BUD-08 `nip94` metadata tags.
    #[serde(default)]
    pub nip94: Vec<Vec<String>>,
    /// Optional BUD-02 `magnet` URI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnet: Option<String>,
    /// Optional BUD-02 BitTorrent `infohash`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infohash: Option<String>,
    /// Optional BUD-02 IPFS CID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipfs: Option<String>,
    /// Whether this blob is referenced as an encrypted DM/Marmot/Close-Friends payload.
    #[serde(default)]
    pub is_encrypted: bool,
    /// Relative `<sha256>` segment/variant hashes when this blob is a Blossom HLS `.m3u8` playlist.
    #[serde(default)]
    pub hls_segments: Vec<String>,
}

/// Parse an advisory RFC 8594 `Sunset` HTTP header value into Unix epoch seconds.
///
/// Supports RFC 9110 IMF-fixdate (`"Sat, 31 Dec 2026 23:59:59 GMT"`), RFC 2822,
/// RFC 3339 / ISO-8601, and bare Unix epoch seconds.
pub fn parse_sunset_timestamp(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.timestamp());
    }
    if let Some(prefix) = trimmed.strip_suffix(" GMT") {
        let normalized = format!("{prefix} +0000");
        if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(&normalized) {
            return Some(dt.timestamp());
        }
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp());
    }
    trimmed.parse::<i64>().ok()
}

impl MediaItem {
    /// True if any server advertised a BUD-01 advisory `Sunset` expiration header.
    pub fn has_sunset(&self) -> bool {
        self.presence
            .iter()
            .any(|p| matches!(&p.state, BlobPresenceState::Present { sunset: Some(_) }))
    }

    /// Earliest parsed advisory `Sunset` Unix timestamp across all servers.
    pub fn earliest_sunset_timestamp(&self) -> Option<i64> {
        self.presence
            .iter()
            .filter_map(|p| match &p.state {
                BlobPresenceState::Present { sunset: Some(s) } => parse_sunset_timestamp(s),
                _ => None,
            })
            .min()
    }

    /// Earliest advisory `Sunset` raw string across servers, ordered by parsed
    /// timestamp (falling back to the first present header if none parse).
    pub fn earliest_sunset(&self) -> Option<&str> {
        let mut best_parsed: Option<(i64, &str)> = None;
        let mut first_raw: Option<&str> = None;
        for p in &self.presence {
            if let BlobPresenceState::Present { sunset: Some(s) } = &p.state {
                if first_raw.is_none() {
                    first_raw = Some(s.as_str());
                }
                if let Some(ts) = parse_sunset_timestamp(s)
                    && best_parsed.is_none_or(|(best_ts, _)| ts < best_ts)
                {
                    best_parsed = Some((ts, s.as_str()));
                }
            }
        }
        best_parsed.map(|(_, s)| s).or(first_raw)
    }

    /// True when this blob is an HLS playlist (`.m3u8` / `mpegurl`).
    pub fn is_hls_playlist(&self) -> bool {
        let m = self.mime_type.to_ascii_lowercase();
        m.contains("mpegurl") || self.url.to_ascii_lowercase().ends_with(".m3u8")
    }

    /// Number of configured servers currently holding this blob.
    pub fn present_server_count(&self) -> usize {
        let from_presence = self
            .presence
            .iter()
            .filter(|p| matches!(p.state, BlobPresenceState::Present { .. }))
            .count();
        if from_presence > 0 {
            from_presence
        } else {
            1 + self.mirrors.len()
        }
    }
}

/// Media type filter for `/blossom` toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum MediaFilter {
    #[default]
    All,
    Images,
    Videos,
    Hls,
    Audio,
    Files,
    Unused,
    Expiring,
    Encrypted,
}

impl MediaFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Images => "Images",
            Self::Videos => "Videos",
            Self::Hls => "HLS",
            Self::Audio => "Audio",
            Self::Files => "Files",
            Self::Unused => "Unused",
            Self::Expiring => "Expiring",
            Self::Encrypted => "Encrypted",
        }
    }

    pub fn matches_item(
        &self,
        item: &MediaItem,
        referenced_hashes: &std::collections::HashSet<String>,
    ) -> bool {
        match self {
            Self::All => true,
            Self::Images => item.mime_type.starts_with("image/"),
            Self::Videos => item.mime_type.starts_with("video/") || item.is_hls_playlist(),
            Self::Hls => item.is_hls_playlist(),
            Self::Audio => item.mime_type.starts_with("audio/"),
            Self::Files => {
                !item.mime_type.starts_with("image/")
                    && !item.mime_type.starts_with("video/")
                    && !item.mime_type.starts_with("audio/")
                    && !item.is_hls_playlist()
            }
            Self::Unused => !referenced_hashes.contains(&item.sha256.to_ascii_lowercase()),
            Self::Expiring => item.has_sunset(),
            Self::Encrypted => item.is_encrypted,
        }
    }
}

/// Extract origin tuple `(scheme, host, port)` from URL string for comparison.
pub(crate) fn get_url_origin(url_str: &str) -> Option<(String, String, Option<u16>)> {
    url::Url::parse(url_str).ok().and_then(|u| {
        u.host_str().map(|host| {
            (
                u.scheme().to_ascii_lowercase(),
                host.to_ascii_lowercase(),
                u.port_or_known_default(),
            )
        })
    })
}

/// Validate SHA256 hash format (64 hex characters per BUD-01 spec).
pub(crate) fn is_valid_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())
}

/// Calculate lowercase hex SHA-256 hash of `data`.
#[cfg_attr(not(feature = "full"), allow(dead_code))]
pub fn calculate_sha256(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Canonical file extension for MIME types used in BUD-02 / BUD-10 URLs.
pub fn extension_for_mime(mime: &str) -> Option<&'static str> {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/avif" => Some("avif"),
        "image/heic" => Some("heic"),
        "image/bmp" => Some("bmp"),
        "image/svg+xml" => Some("svg"),
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        "video/quicktime" => Some("mov"),
        "video/x-matroska" => Some("mkv"),
        "video/mp2t" => Some("ts"),
        "application/vnd.apple.mpegurl" | "application/x-mpegurl" => Some("m3u8"),
        "audio/mpeg" => Some("mp3"),
        "audio/mp4" => Some("m4a"),
        "audio/wav" | "audio/x-wav" => Some("wav"),
        "audio/ogg" | "application/ogg" => Some("ogg"),
        "audio/flac" => Some("flac"),
        "audio/opus" => Some("opus"),
        "audio/aac" => Some("aac"),
        "application/pdf" => Some("pdf"),
        "text/html" => Some("html"),
        "text/css" => Some("css"),
        "application/javascript" | "text/javascript" => Some("js"),
        "application/json" => Some("json"),
        "application/wasm" => Some("wasm"),
        _ => None,
    }
}

/// Get total storage used across all deduplicated media items.
pub fn get_total_storage() -> u64 {
    MEDIA_ITEMS.read().iter().map(|i| i.size).sum()
}

/// Format bytes using the shared app-wide formatter while preserving the
/// existing Blossom `u64` call sites.
pub fn format_bytes(bytes: u64) -> String {
    match usize::try_from(bytes) {
        Ok(size) => crate::utils::format_bytes(size),
        Err(_) => {
            let units = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
            let mut value = bytes as f64;
            let mut unit_index = 0usize;
            while value >= 1024.0 && unit_index < units.len() - 1 {
                value /= 1024.0;
                unit_index += 1;
            }
            if unit_index == 0 {
                format!("{} {}", bytes, units[unit_index])
            } else {
                format!("{value:.1} {}", units[unit_index])
            }
        }
    }
}

/// Drop every in-memory, account-scoped piece of Blossom state for the
/// logout registry (`stores::account_reset`).
pub fn clear_in_memory_state() {
    use crate::stores::entity_store::EntityStoreExt;

    *BLOSSOM_SERVERS.resolve().data().write() = vec![DEFAULT_SERVER.to_string()];
    *SERVERS_LOADED.write() = false;
    *BLOSSOM_SERVERS_REMOTE_FOUND.write() = false;
    SERVER_HEALTH.resolve().clear_entries();
    MEDIA_ITEMS.with_mut(|items| items.clear());
    *MEDIA_LOADING.write() = false;
    *MEDIA_ERROR.write() = None;
    *LAST_FETCH_TIME.write() = 0;
    REFERENCED_BLOBS.write().clear();
    references::clear_hls_segments_cache();
    *BLOSSOM_PREFS.write() = BlossomPrefsData::default();
    *MEDIA_OPTIMIZATION_ENABLED.write() = true;
    auth::clear_list_auth_cache();
    sync_queue::reset_sync_queue();
}

#[cfg(test)]
mod tests {
    use super::auth::bud11_server_domain;
    use super::*;
    use base64::{engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as BASE64URL}, Engine as _};

    #[test]
    fn auth_header_encoding_supports_standard_with_base64url_fallback() {
        let json = r#"{"id":"??>>==","content":"+/_PAD"}"#;
        let std_encoded = STANDARD.encode(json.as_bytes());
        let header = reqwest::header::HeaderValue::try_from(format!("Nostr {std_encoded}")).unwrap();
        let reencoded = nostr_blossom::client::BlossomClient::reencode_auth_header_url_safe_no_pad(&header)
            .expect("standard base64 with +/=/ should re-encode to base64url");
        let token = reencoded.to_str().unwrap().strip_prefix("Nostr ").unwrap();
        assert!(
            !token.contains('+') && !token.contains('/') && !token.contains('='),
            "base64url alphabet expected, got {token}"
        );
        assert_eq!(
            BASE64URL.decode(token.as_bytes()).unwrap(),
            json.as_bytes()
        );
    }

    #[test]
    fn mime_extension_map_covers_upload_and_hls_types() {
        assert_eq!(extension_for_mime("image/png"), Some("png"));
        assert_eq!(extension_for_mime("image/jpeg"), Some("jpg"));
        assert_eq!(extension_for_mime("image/gif"), Some("gif"));
        assert_eq!(extension_for_mime("image/webp"), Some("webp"));
        assert_eq!(extension_for_mime("image/avif"), Some("avif"));
        assert_eq!(extension_for_mime("image/svg+xml"), Some("svg"));
        assert_eq!(extension_for_mime("video/mp4"), Some("mp4"));
        assert_eq!(extension_for_mime("video/webm"), Some("webm"));
        assert_eq!(extension_for_mime("application/vnd.apple.mpegurl"), Some("m3u8"));
        assert_eq!(extension_for_mime("video/mp2t"), Some("ts"));
        assert_eq!(extension_for_mime("audio/mpeg"), Some("mp3"));
        assert_eq!(extension_for_mime("application/pdf"), Some("pdf"));
        assert_eq!(extension_for_mime("application/x-unknown"), None);
    }

    #[test]
    fn parses_dim_from_nip94_fields() {
        let nip94 = vec![
            vec!["m".to_string(), "image/gif".to_string()],
            vec!["dim".to_string(), "480x270".to_string()],
        ];
        assert_eq!(dim_from_nip94(&nip94), Some((480, 270)));
        assert_eq!(dim_from_nip94(&[]), None);
        assert_eq!(
            dim_from_nip94(&[vec!["dim".to_string(), "bogus".to_string()]]),
            None
        );
    }

    #[test]
    fn bud11_server_domain_extracts_bare_lowercase_host() {
        assert_eq!(
            bud11_server_domain("https://Blossom.Example.COM/").as_deref(),
            Some("blossom.example.com")
        );
        assert_eq!(
            bud11_server_domain("https://cdn.example.com:8443/upload").as_deref(),
            Some("cdn.example.com")
        );
        assert_eq!(
            bud11_server_domain("MEDIA.EXAMPLE.NET").as_deref(),
            Some("media.example.net")
        );
        assert_eq!(bud11_server_domain("   "), None);
    }

    #[test]
    fn blossom_prefs_round_trip_json() {
        let prefs = BlossomPrefsData {
            optimization_mode: BlossomOptimizationMode::RawOriginal,
            trusted_media_server: Some("https://media.example.com".to_string()),
            use_local_blossom_cache: false,
            view_mode: BlossomViewMode::Table,
            zoom_density: BlossomZoomDensity::Large,
        };
        let json = serde_json::to_string(&prefs).unwrap();
        let decoded: BlossomPrefsData = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, prefs);
    }

    #[test]
    fn parse_sunset_timestamp_handles_imf_rfc2822_rfc3339_and_epoch() {
        // RFC 9110 / RFC 8594 IMF-fixdate ("GMT")
        assert_eq!(
            parse_sunset_timestamp("Thu, 31 Dec 2026 23:59:59 GMT"),
            Some(1_798_761_599)
        );
        // RFC 2822 numeric offset
        assert_eq!(
            parse_sunset_timestamp("Thu, 31 Dec 2026 23:59:59 +0000"),
            Some(1_798_761_599)
        );
        // RFC 3339 / ISO-8601
        assert_eq!(
            parse_sunset_timestamp("2026-06-15T12:00:00Z"),
            Some(1_781_524_800)
        );
        // Unix epoch seconds
        assert_eq!(parse_sunset_timestamp("1750000000"), Some(1_750_000_000));
        // Invalid / empty
        assert_eq!(parse_sunset_timestamp(""), None);
        assert_eq!(parse_sunset_timestamp("soon"), None);
    }

    #[test]
    fn earliest_sunset_picks_minimum_timestamp_across_servers() {
        let item = MediaItem {
            sha256: "aa".repeat(32),
            url: "https://a.example/blob.png".to_string(),
            size: 100,
            mime_type: "image/png".to_string(),
            uploaded: 1_700_000_000,
            mirrors: vec![],
            presence: vec![
                ServerPresence {
                    server: "https://later.example".to_string(),
                    state: BlobPresenceState::Present {
                        sunset: Some("Thu, 31 Dec 2026 23:59:59 GMT".to_string()),
                    },
                    url: None,
                },
                ServerPresence {
                    server: "https://sooner.example".to_string(),
                    state: BlobPresenceState::Present {
                        sunset: Some("2026-06-15T12:00:00Z".to_string()),
                    },
                    url: None,
                },
                ServerPresence {
                    server: "https://bogus.example".to_string(),
                    state: BlobPresenceState::Present {
                        sunset: Some("not-a-date".to_string()),
                    },
                    url: None,
                },
            ],
            nip94: vec![],
            magnet: None,
            infohash: None,
            ipfs: None,
            is_encrypted: false,
            hls_segments: vec![],
        };
        assert_eq!(item.earliest_sunset_timestamp(), Some(1_781_524_800));
        assert_eq!(item.earliest_sunset(), Some("2026-06-15T12:00:00Z"));
    }
}
