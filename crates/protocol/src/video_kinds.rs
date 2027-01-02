//! NIP-71 video event protocol support: kinds, multi-`imeta` track selection,
//! playback failover ladders, timed-text captions, credits, two-stage
//! deduplication, and single-step wheel gesture paging.
//!
//! Regular video kinds (non-addressable):
//! - Kind 21: Horizontal video
//! - Kind 22: Vertical / short video (verts)
//!
//! Addressable video kinds (NIP-71):
//! - Kind 34235: Horizontal video (addressable)
//! - Kind 34236: Vertical / short video (addressable)
//!
//! Related NIP-71 / NIP-51 kinds:
//! - Kind 39307: Addressable timed-text subtitle / caption track
//! - Kind 30005: NIP-51 Videos Curation Set (curated video playlist)

use crate::sort::CompactSortExt;
use std::collections::{HashMap, HashSet};

use nostr::event::{Event, EventId, Kind};
use nostr::key::PublicKey;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::{Nip19Coordinate, ToBech32};
use nostr::types::url::RelayUrl;

use crate::duration::format_duration_timecode;
use crate::event::{imeta_fields, imeta_tags, parse_dimensions, tag_value, tag_values};
use crate::nips::nip36;

/// Regular horizontal video kind (NIP-71).
pub const VIDEO_HORIZONTAL: u16 = 21;
/// Regular vertical / short video kind (NIP-71).
pub const VIDEO_VERTICAL: u16 = 22;
/// Addressable horizontal video kind (NIP-71).
pub const VIDEO_HORIZONTAL_ADDR: u16 = 34235;
/// Addressable vertical / short video kind (NIP-71).
pub const VIDEO_VERTICAL_ADDR: u16 = 34236;
/// Addressable timed-text caption / subtitle track event.
pub const KIND_TEXT_TRACK: u16 = 39307;
/// NIP-51 Videos Curation Set (playlist of videos).
pub const KIND_VIDEO_CURATION_SET: u16 = 30005;

/// Default MIME type for NIP-71 timed-text caption files.
pub const DEFAULT_CAPTION_MIME: &str = "text/vtt";
/// Canonical HLS playlist MIME type.
pub const HLS_MIME_TYPE: &str = "application/vnd.apple.mpegurl";

/// Known unreachable legacy delivery hosts kept only as a last-resort fallback.
const DEPRIORITIZED_MEDIA_HOSTS: &[&str] = &["stream.divine.video"];

/// All horizontal video kinds (regular + addressable).
pub fn horizontal_kinds() -> Vec<Kind> {
    vec![
        Kind::Custom(VIDEO_HORIZONTAL),
        Kind::Custom(VIDEO_HORIZONTAL_ADDR),
    ]
}

/// All vertical video kinds (regular + addressable).
pub fn vertical_kinds() -> Vec<Kind> {
    vec![
        Kind::Custom(VIDEO_VERTICAL),
        Kind::Custom(VIDEO_VERTICAL_ADDR),
    ]
}

/// All NIP-71 video kinds.
pub fn all_video_kinds() -> Vec<Kind> {
    vec![
        Kind::Custom(VIDEO_HORIZONTAL),
        Kind::Custom(VIDEO_VERTICAL),
        Kind::Custom(VIDEO_HORIZONTAL_ADDR),
        Kind::Custom(VIDEO_VERTICAL_ADDR),
    ]
}

/// Check if a kind represents a vertical/portrait video.
pub fn is_vertical_video(kind: u16) -> bool {
    kind == VIDEO_VERTICAL || kind == VIDEO_VERTICAL_ADDR
}

/// Check if a kind represents a horizontal/landscape video.
pub fn is_horizontal_video(kind: u16) -> bool {
    kind == VIDEO_HORIZONTAL || kind == VIDEO_HORIZONTAL_ADDR
}

/// Check if a kind represents an addressable video.
pub fn is_addressable_video(kind: u16) -> bool {
    kind == VIDEO_HORIZONTAL_ADDR || kind == VIDEO_VERTICAL_ADDR
}

/// Check if a kind is any NIP-71 video kind.
pub fn is_video_kind(kind: u16) -> bool {
    is_horizontal_video(kind) || is_vertical_video(kind)
}

/// Playback selection strategy by viewing surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PlaybackPreference {
    /// Prefer adaptive HLS master playlists (unlocking bitrate switching and
    /// quality pickers) for longer landscape videos.
    #[default]
    Adaptive,
    /// Prefer progressive MP4 for ultra-short looping vertical videos so the
    /// first frame loads in a single HTTP request, falling back to HLS.
    ShortLoop,
}

/// One media variant parsed from an `imeta` tag or top-level NIP-71 tags.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoVariant {
    pub url: String,
    pub mime_type: Option<String>,
    pub dimensions: Option<(u32, u32)>,
    pub duration_secs: Option<f64>,
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
    pub thumbnails: Vec<String>,
    pub blurhash: Option<String>,
    pub thumbhash: Option<String>,
    pub alt: Option<String>,
    pub fallbacks: Vec<String>,
    pub hls_url: Option<String>,
}

impl VideoVariant {
    /// Pixel area (`width * height`) when dimensions are declared, else `-1`.
    fn pixel_count(&self) -> i64 {
        match self.dimensions {
            Some((w, h)) if w > 0 && h > 0 => i64::from(w) * i64::from(h),
            _ => -1,
        }
    }

    /// Whether this entry represents an HLS playlist manifest.
    ///
    /// Consults declared MIME first (including legacy `audio/mpegurl` and
    /// `audio/x-mpegurl` aliases). When the MIME is absent or an uninformative
    /// default (`application/octet-stream`), checks only the URL path (never
    /// query parameters) for `.m3u8`.
    pub fn is_hls(&self) -> bool {
        is_hls_candidate(&self.url, self.mime_type.as_deref())
    }

    /// Whether this entry is an image poster rather than playable video.
    pub fn is_poster_image(&self) -> bool {
        if self.is_hls() {
            return false;
        }
        if let Some(mime) = self.mime_type.as_deref().map(str::trim)
            && !is_uninformative_mime(mime)
        {
            return mime.to_ascii_lowercase().starts_with("image/");
        }
        has_image_path_extension(&self.url)
    }

    /// Whether this entry is a standalone audio track (split audio per NIP-71).
    ///
    /// Legacy HLS playlist MIME aliases (`audio/mpegurl`, `audio/x-mpegurl`)
    /// are NOT treated as audio-only tracks.
    pub fn is_audio_only(&self) -> bool {
        if self.is_hls() {
            return false;
        }
        if let Some(mime) = self.mime_type.as_deref().map(str::trim)
            && !is_uninformative_mime(mime)
        {
            return mime.to_ascii_lowercase().starts_with("audio/");
        }
        has_audio_path_extension(&self.url)
    }

    /// Whether this entry can be handed to a video player.
    pub fn can_be_video(&self) -> bool {
        !self.url.is_empty() && !self.is_poster_image() && !self.is_audio_only()
    }
}

/// One ordered playback URL entry in a video's failover ladder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackCandidate {
    pub url: String,
    pub mime_type: Option<String>,
    pub is_hls: bool,
    pub dimensions: Option<(u32, u32)>,
}

/// A timed-text subtitle/caption track ready for HTML5 `<track>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptionTrack {
    pub url: String,
    pub mime_type: String,
    pub language: Option<String>,
    pub kind: String,
    /// Optional inline WebVTT payload (from a resolved kind-39307 event's content).
    pub inline_content: Option<String>,
}

/// An unresolved `text-track` coordinate pointing at a kind-39307 event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingCaptionTrack {
    pub coordinate: String,
    pub kind: u16,
    pub pubkey_hex: String,
    pub d_tag: String,
    pub relay_hint: Option<String>,
    pub language: Option<String>,
    pub track_type: String,
}

/// Split of a video event's `text-track` tags into directly loadable tracks and
/// addressable coordinates requiring a relay/DB lookup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedCaptionTracks {
    pub direct: Vec<CaptionTrack>,
    pub pending: Vec<PendingCaptionTrack>,
}

/// Attribution / credit tagged on a NIP-71 video event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoCreditTarget {
    Person { pubkey_hex: String },
    Video { coordinate: String },
    Event { event_id: String },
}

/// One credited collaborator, audio source, or inspiration reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoCredit {
    pub target: VideoCreditTarget,
    pub label: String,
    pub relay_hint: Option<String>,
}

/// One NIP-71 chapter segment parsed from a `["segment", start, end, title, (thumb)]` tag.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoSegment {
    pub start_secs: f64,
    pub end_secs: f64,
    pub title: String,
    pub thumbnail: Option<String>,
}

impl VideoSegment {
    /// Convert this chapter segment into a canonical NIP-71 `["segment", ...]` tag.
    pub fn to_tag(&self) -> nostr::event::Tag {
        let start = format_segment_timestamp(self.start_secs);
        let end = format_segment_timestamp(self.end_secs.max(self.start_secs));
        let title = self.title.trim().to_string();
        if let Some(ref thumb) = self.thumbnail
            && let Some(safe) = sanitize_playable_url(thumb)
        {
            nostr::event::Tag::custom("segment", [start, end, title, safe])
        } else {
            nostr::event::Tag::custom("segment", [start, end, title])
        }
    }
}

/// Network throughput tier used to rank multi-rendition progressive MP4 tracks
/// under [`PlaybackPreference::ShortLoop`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BandwidthTier {
    /// `< 2.0 Mbps`: prefer `<= 480p` renditions to avoid startup stalls.
    Low,
    /// `2.0..4.0 Mbps`: prefer `<= 720p` renditions.
    Medium,
    /// `>= 4.0 Mbps`: pick the highest available resolution.
    High,
}

/// Dedicated audio reference parsed from `["e", <event-id>, <relay-hint?>, "audio"]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoAudioRef {
    pub event_id: String,
    pub relay_hint: Option<String>,
}

/// Event-declared media provenance tags (ProofMode / C2PA / device attestation).
///
/// Strictly represents *event-declared* metadata; cryptographic verification is
/// tracked separately via `cryptographically_verified`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoProvenanceMeta {
    pub verification: Option<String>,
    pub has_proofmode: bool,
    pub has_c2pa: bool,
    pub has_device_attestation: bool,
    pub cryptographically_verified: bool,
}

/// One parsed WebVTT cue with plain XSS-safe text for custom subtitle overlays.
#[derive(Clone, Debug, PartialEq)]
pub struct VttCue {
    pub start_secs: f64,
    pub end_secs: f64,
    pub text: String,
}

/// Canonical parsed representation of a NIP-71 video event (kinds 21, 22, 34235, 34236).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedVideo {
    pub kind: u16,
    pub event_id: String,
    pub pubkey: String,
    pub d_tag: Option<String>,
    /// Canonical `kind:pubkey:d` coordinate for addressable videos (`34235`/`34236`).
    pub coordinate: Option<String>,
    /// Encoded `naddr1...` for addressable videos (with up to 3 relay hints).
    pub naddr: Option<String>,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub description: String,
    /// Effective publish timestamp (`published_at` tag if valid, else `created_at`).
    pub published_at: u64,
    pub created_at: u64,
    /// Ordered failover ladder of playable URLs (best candidate first).
    pub playback_candidates: Vec<PlaybackCandidate>,
    /// Primary playback URL (`playback_candidates.first()`).
    pub primary_url: Option<String>,
    /// Declared MIME type of the primary candidate.
    pub primary_mime: Option<String>,
    /// Whether the primary candidate is an HLS `.m3u8` stream.
    pub primary_is_hls: bool,
    /// Best static poster thumbnail URL.
    pub thumbnail: Option<String>,
    /// All valid poster/thumbnail candidate URLs.
    pub thumbnails: Vec<String>,
    /// Optional animated GIF preview URL (kept separate from static poster).
    pub preview_gif: Option<String>,
    pub blurhash: Option<String>,
    pub thumbhash: Option<String>,
    pub alt: Option<String>,
    pub dimensions: Option<(u32, u32)>,
    pub duration_secs: Option<f64>,
    /// Human-readable media timecode (e.g. `"0:06"`, `"2:14"`, `"1:02:05"`).
    pub formatted_duration: Option<String>,
    /// Content SHA-256 hash (`x` tag/field) for Blossom dedup & mirror fallback.
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
    /// Deduplicated lowercase hashtags (`t` tags).
    pub hashtags: Vec<String>,
    /// Optional NIP-36 content warning (`Some(reason)` where `reason` may be `None`).
    pub content_warning: Option<Option<String>>,
    /// All NIP-32 `["l", label, "content-warning"]` labels (in tag order, deduped).
    pub content_warning_labels: Vec<String>,
    /// Dedicated `["e", id, relay, "audio"]` audio reference if declared.
    pub audio_ref: Option<VideoAudioRef>,
    /// Optional event-declared loop count (`["loops", "<n>"]`).
    pub original_loops: Option<u64>,
    /// Optional event-declared ProofMode / C2PA / device attestation metadata.
    pub provenance: Option<VideoProvenanceMeta>,
    /// Timed-text caption/subtitle tracks (direct URLs + pending kind-39307 coords).
    pub captions: ResolvedCaptionTracks,
    /// Collaborator, audio, and inspiration credits.
    pub credits: Vec<VideoCredit>,
    /// Chronologically ordered NIP-71 chapter segments (`["segment", ...]`).
    pub segments: Vec<VideoSegment>,
    /// Referenced NIP-51 series coordinate (`a` tag with `series` marker).
    pub series_coordinate: Option<String>,
    /// Relay hints found on tags (`r` relay tags or `text-track` hints).
    pub relay_hints: Vec<String>,
    /// Whether the video is vertical/portrait (by kind or declared dimensions).
    pub is_vertical: bool,
}

impl ParsedVideo {
    /// Best human-readable display title (falls back to first 80 chars of description).
    pub fn display_title(&self) -> String {
        if let Some(ref title) = self.title {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let desc = self.description.trim();
        if !desc.is_empty() {
            let first_line = desc.lines().next().unwrap_or(desc).trim();
            if !first_line.is_empty() {
                return first_line.chars().take(80).collect();
            }
        }
        if self.is_vertical {
            "Untitled Short".to_string()
        } else {
            "Untitled Video".to_string()
        }
    }

    /// Whether the video should expand to `object-cover` inside a 9:16 portrait stage.
    ///
    /// Portrait clips (`height > width`, or vertical kind with unknown dims) cover the
    /// viewport; square (`1:1`) and landscape clips use `object-contain` so footage is
    /// never awkwardly cropped.
    #[cfg(test)]
    pub fn should_cover_portrait_stage(&self) -> bool {
        match self.dimensions {
            Some((w, h)) if w > 0 && h > 0 => h > w,
            _ => self.is_vertical,
        }
    }

    /// Formatted `"WxH"` dimensions string if known.
    pub fn dimensions_label(&self) -> Option<String> {
        self.dimensions.map(|(w, h)| format!("{w}x{h}"))
    }

    /// Whether the video carries any direct or resolvable caption track.
    pub fn has_captions(&self) -> bool {
        !self.captions.direct.is_empty() || !self.captions.pending.is_empty()
    }
}

/// Normalize known legacy media URL typos without altering valid hosts.
pub fn normalize_media_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("apt.openvine.co") {
        trimmed.replace("apt.openvine.co", "api.openvine.co")
    } else {
        trimmed.to_string()
    }
}

/// Check whether `url` points at a permanently dead legacy domain that must be ignored.
pub fn is_dead_legacy_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("//vine.co/")
        || lower.contains("//www.vine.co/")
        || lower.starts_with("vine.co/")
}

/// Check whether `url` points at a known unreliable delivery host (kept only as last resort).
pub fn is_deprioritized_media_host(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    DEPRIORITIZED_MEDIA_HOSTS
        .iter()
        .any(|h| host.eq_ignore_ascii_case(h))
}

/// Validate and normalize a public HTTP(S) media URL for playback or thumbnails.
fn sanitize_playable_url(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let normalized = normalize_media_url(raw);
    if normalized.is_empty()
        || normalized.bytes().any(|b| b.is_ascii_control())
        || !(normalized
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            || normalized
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://")))
        || is_dead_legacy_url(&normalized)
    {
        return None;
    }
    let parsed =
        crate::validation::validate_public_media_download_url(&normalized, false).ok()?;
    Some(parsed.as_str().to_string())
}

/// Check whether a MIME string carries no real media-type information.
pub fn is_uninformative_mime(mime: &str) -> bool {
    let m = mime.trim().to_ascii_lowercase();
    m.is_empty() || m == "application/octet-stream" || m == "binary/octet-stream"
}

/// Check whether a MIME string identifies an HLS playlist (including legacy aliases).
pub fn is_hls_mime(mime: &str) -> bool {
    let base = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "application/vnd.apple.mpegurl"
            | "application/x-mpegurl"
            | "audio/mpegurl"
            | "audio/x-mpegurl"
    )
}

/// Check whether a URL path (stripping query and fragment) ends with a given extension.
fn url_path_ends_with(url: &str, ext: &str) -> bool {
    let path = url
        .split('#')
        .next()
        .unwrap_or(url)
        .split('?')
        .next()
        .unwrap_or(url);
    path.to_ascii_lowercase().ends_with(ext)
}

/// Determine whether a `(url, mime)` pair represents an HLS playlist.
pub fn is_hls_candidate(url: &str, mime: Option<&str>) -> bool {
    if let Some(m) = mime {
        if is_hls_mime(m) {
            return true;
        }
        if !is_uninformative_mime(m) {
            return false;
        }
    }
    url_path_ends_with(url, ".m3u8")
}

fn has_image_path_extension(url: &str) -> bool {
    [".jpg", ".jpeg", ".png", ".webp", ".gif", ".avif", ".bmp", ".svg"]
        .iter()
        .any(|ext| url_path_ends_with(url, ext))
}

fn has_audio_path_extension(url: &str) -> bool {
    [".mp3", ".ogg", ".opus", ".m4a", ".wav", ".flac", ".aac"]
        .iter()
        .any(|ext| url_path_ends_with(url, ext))
}

/// Parse a raw duration string (seconds, possibly float, or `MM:SS` / `HH:MM:SS`) into seconds.
pub fn parse_duration_secs(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<f64>()
        && secs.is_finite()
        && secs > 0.0
    {
        return Some(secs);
    }
    // Support already-formatted timecodes (`MM:SS` or `HH:MM:SS`)
    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.as_slice() {
        [m, s] => {
            let mins: f64 = m.trim().parse().ok()?;
            let secs: f64 = s.trim().parse().ok()?;
            let total = mins * 60.0 + secs;
            (total.is_finite() && total > 0.0).then_some(total)
        }
        [h, m, s] => {
            let hours: f64 = h.trim().parse().ok()?;
            let mins: f64 = m.trim().parse().ok()?;
            let secs: f64 = s.trim().parse().ok()?;
            let total = hours * 3600.0 + mins * 60.0 + secs;
            (total.is_finite() && total > 0.0).then_some(total)
        }
        _ => None,
    }
}

/// Format a positive duration in seconds as a clean timecode (`"0:06"`, `"2:14"`, `"1:02:05"`).
pub fn format_video_duration(secs: f64) -> Option<String> {
    if !secs.is_finite() || secs <= 0.0 {
        return None;
    }
    let rounded = secs.round().max(1.0) as u64;
    Some(format_duration_timecode(rounded))
}

/// Parse a NIP-71 chapter segment timestamp (`HH:MM:SS.sss`, `HH:MM:SS`,
/// `MM:SS.sss`, `MM:SS`, or non-negative seconds) into seconds (`>= 0.0`).
///
/// Unlike [`parse_duration_secs`], zero (`00:00:00.000` / `0`) is valid since
/// chapters commonly begin at the start of a video.
pub fn parse_segment_timestamp(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains(':') {
        let secs: f64 = trimmed.parse().ok()?;
        return (secs.is_finite() && secs >= 0.0).then_some(secs);
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.as_slice() {
        [m, s] => {
            let mins: f64 = m.trim().parse().ok()?;
            let secs: f64 = s.trim().parse().ok()?;
            if !mins.is_finite()
                || !secs.is_finite()
                || mins < 0.0
                || secs < 0.0
                || secs >= 60.0
            {
                return None;
            }
            let total = mins * 60.0 + secs;
            total.is_finite().then_some(total)
        }
        [h, m, s] => {
            let hours: f64 = h.trim().parse().ok()?;
            let mins: f64 = m.trim().parse().ok()?;
            let secs: f64 = s.trim().parse().ok()?;
            if !hours.is_finite()
                || !mins.is_finite()
                || !secs.is_finite()
                || hours < 0.0
                || mins < 0.0
                || mins >= 60.0
                || secs < 0.0
                || secs >= 60.0
            {
                return None;
            }
            let total = hours * 3600.0 + mins * 60.0 + secs;
            total.is_finite().then_some(total)
        }
        _ => None,
    }
}

/// Format non-negative seconds as canonical NIP-71 `HH:MM:SS.sss` timestamp.
pub fn format_segment_timestamp(secs: f64) -> String {
    let clamped = if secs.is_finite() && secs >= 0.0 {
        secs
    } else {
        0.0
    };
    let total_ms = (clamped * 1000.0).round() as u64;
    let hours = total_ms / 3_600_000;
    let mins = (total_ms % 3_600_000) / 60_000;
    let whole_secs = (total_ms % 60_000) / 1000;
    let millis = total_ms % 1000;
    format!("{hours:02}:{mins:02}:{whole_secs:02}.{millis:03}")
}

fn parse_dim_u32(raw: &str) -> Option<(u32, u32)> {
    parse_dimensions(raw).and_then(|(w, h)| {
        let w = u32::try_from(w).ok()?;
        let h = u32::try_from(h).ok()?;
        (w > 0 && h > 0).then_some((w, h))
    })
}

/// Expand variants that carry an inline `hls` property into a paired HLS variant
/// (without the progressive file's `x` hash or `size`) alongside the original.
fn expand_variant_ladder(variants: Vec<VideoVariant>) -> Vec<VideoVariant> {
    let mut out = Vec::with_capacity(variants.len() + 2);
    for v in variants {
        if let Some(ref hls_url) = v.hls_url
            && !hls_url.is_empty()
            && hls_url != &v.url
        {
            out.push(VideoVariant {
                url: hls_url.clone(),
                mime_type: Some(HLS_MIME_TYPE.to_string()),
                dimensions: v.dimensions,
                duration_secs: v.duration_secs,
                sha256: None,
                size_bytes: None,
                thumbnails: v.thumbnails.clone(),
                blurhash: v.blurhash.clone(),
                thumbhash: v.thumbhash.clone(),
                alt: v.alt.clone(),
                fallbacks: Vec::new(),
                hls_url: None,
            });
            let mut progressive = v;
            progressive.hls_url = None;
            out.push(progressive);
        } else {
            out.push(v);
        }
    }
    out
}

/// Score a playable candidate URL for ranking within a failover ladder.
fn score_candidate(v: &VideoVariant, pref: PlaybackPreference) -> i32 {
    if is_dead_legacy_url(&v.url) {
        return -1000;
    }
    if is_deprioritized_media_host(&v.url) {
        return -100;
    }
    let lower = v.url.to_ascii_lowercase();
    let is_broken_manifest_pattern =
        lower.contains("cdn.divine.video") && lower.contains("/manifest/");
    if is_broken_manifest_pattern {
        return 5;
    }

    let is_hls = v.is_hls();
    let mime_lower = v
        .mime_type
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let is_mp4 = mime_lower.contains("mp4") || url_path_ends_with(&v.url, ".mp4");
    let is_webm = mime_lower.contains("webm") || url_path_ends_with(&v.url, ".webm");
    let is_mov = mime_lower.contains("quicktime") || url_path_ends_with(&v.url, ".mov");
    let is_dash = mime_lower.contains("dash") || url_path_ends_with(&v.url, ".mpd");

    match pref {
        PlaybackPreference::Adaptive => {
            if is_hls {
                130
            } else if is_mp4 {
                110
            } else if is_webm {
                95
            } else if is_mov {
                70
            } else if is_dash {
                20
            } else {
                60
            }
        }
        PlaybackPreference::ShortLoop => {
            if is_mp4 {
                130
            } else if is_hls {
                110
            } else if is_webm {
                95
            } else if is_mov {
                70
            } else if is_dash {
                20
            } else {
                60
            }
        }
    }
}

/// Select the ordered failover ladder of playback candidates from parsed variants.
///
/// Rules:
/// 1. Drop `image/*` posters and NIP-71 split `audio/*` tracks (preserving
///    `audio/mpegurl` and `audio/x-mpegurl` as HLS playlists).
/// 2. Rank by `pref` (`Adaptive` prefers HLS master with highest declared `dim`,
///    earliest tag breaking ties; `ShortLoop` prefers progressive MP4 first, then HLS).
/// 3. Append all remaining playable candidates and `fallback` URLs as failover rungs,
///    deduplicated by URL.
pub fn select_video_tracks(
    raw_variants: Vec<VideoVariant>,
    pref: PlaybackPreference,
) -> (Option<VideoVariant>, Vec<PlaybackCandidate>) {
    select_video_tracks_for_bandwidth(raw_variants, pref, None)
}

/// Bandwidth-aware variant selection: under [`PlaybackPreference::ShortLoop`],
/// constrains preferred progressive MP4 short-edge resolution to `<= 480p` on
/// [`BandwidthTier::Low`] and `<= 720p` on [`BandwidthTier::Medium`] when
/// multi-resolution `imeta` entries are present, while preserving every
/// remaining playable URL as a failover rung.
pub fn select_video_tracks_for_bandwidth(
    raw_variants: Vec<VideoVariant>,
    pref: PlaybackPreference,
    bandwidth: Option<BandwidthTier>,
) -> (Option<VideoVariant>, Vec<PlaybackCandidate>) {
    let expanded = expand_variant_ladder(raw_variants);
    if expanded.is_empty() {
        return (None, Vec::new());
    }

    let playable: Vec<(usize, &VideoVariant)> = expanded
        .iter()
        .enumerate()
        .filter(|(_, v)| v.can_be_video())
        .collect();

    if playable.is_empty() {
        return (None, Vec::new());
    }

    let max_preferred_height = match (pref, bandwidth) {
        (PlaybackPreference::ShortLoop, Some(BandwidthTier::Low)) => Some(480u32),
        (PlaybackPreference::ShortLoop, Some(BandwidthTier::Medium)) => Some(720u32),
        _ => None,
    };

    // Sort playable candidates: highest format score -> bandwidth-appropriate resolution -> earliest tag order.
    let mut ranked = playable.clone();
    ranked.sort_compact_by(|(idx_a, a), (idx_b, b)| {
        let score_a = score_candidate(a, pref);
        let score_b = score_candidate(b, pref);
        score_b
            .cmp(&score_a)
            .then_with(|| match max_preferred_height {
                Some(cap) => {
                    let h_a = a
                        .dimensions
                        .and_then(|(w, h)| (w > 0 && h > 0).then(|| w.min(h)));
                    let h_b = b
                        .dimensions
                        .and_then(|(w, h)| (w > 0 && h > 0).then(|| w.min(h)));
                    let fits_a = h_a.is_some_and(|h| h <= cap);
                    let fits_b = h_b.is_some_and(|h| h <= cap);
                    fits_b.cmp(&fits_a).then_with(|| {
                        if fits_a && fits_b {
                            b.pixel_count().cmp(&a.pixel_count())
                        } else {
                            let non_fit_key = |v: &VideoVariant| {
                                let px = v.pixel_count();
                                if px < 0 { i64::MAX } else { px }
                            };
                            non_fit_key(a).cmp(&non_fit_key(b))
                        }
                    })
                }
                None => b.pixel_count().cmp(&a.pixel_count()),
            })
            .then_with(|| idx_a.cmp(idx_b))
    });

    let mut chosen = ranked[0].1.clone();

    // Backfill presentation metadata from siblings without overriding declared fields.
    // Deliberately take `dimensions` ONLY from playable video entries (never from a 16:9 poster).
    if chosen.dimensions.is_none_or(|(w, h)| w == 0 || h == 0) {
        chosen.dimensions = playable
            .iter()
            .find_map(|(_, v)| v.dimensions.filter(|&(w, h)| w > 0 && h > 0));
    }
    if chosen.duration_secs.is_none() {
        chosen.duration_secs = playable
            .iter()
            .find_map(|(_, v)| v.duration_secs)
            .or_else(|| expanded.iter().find_map(|v| v.duration_secs));
    }
    if chosen.blurhash.is_none() {
        chosen.blurhash = expanded.iter().find_map(|v| v.blurhash.clone());
    }
    if chosen.thumbhash.is_none() {
        chosen.thumbhash = expanded.iter().find_map(|v| v.thumbhash.clone());
    }
    if chosen.alt.is_none() {
        chosen.alt = expanded.iter().find_map(|v| v.alt.clone());
    }
    if chosen.sha256.is_none() {
        chosen.sha256 = playable.iter().find_map(|(_, v)| v.sha256.clone());
    }
    if chosen.size_bytes.is_none() {
        chosen.size_bytes = playable.iter().find_map(|(_, v)| v.size_bytes);
    }
    if chosen.thumbnails.is_empty() {
        let mut thumbs = Vec::new();
        for v in &expanded {
            for t in &v.thumbnails {
                if !thumbs.contains(t) {
                    thumbs.push(t.clone());
                }
            }
            if v.is_poster_image() && !thumbs.contains(&v.url) {
                thumbs.push(v.url.clone());
            }
        }
        chosen.thumbnails = thumbs;
    }

    // Build deduplicated failover ladder: ranked playable URLs first, then declared fallbacks.
    let mut seen = HashSet::new();
    let mut ladder = Vec::new();
    for (_, v) in &ranked {
        if seen.insert(v.url.clone()) {
            ladder.push(PlaybackCandidate {
                url: v.url.clone(),
                mime_type: v.mime_type.clone(),
                is_hls: v.is_hls(),
                dimensions: v.dimensions,
            });
        }
    }
    for (_, v) in &ranked {
        for fb in &v.fallbacks {
            if seen.insert(fb.clone()) {
                ladder.push(PlaybackCandidate {
                    url: fb.clone(),
                    mime_type: None,
                    is_hls: is_hls_candidate(fb, None),
                    dimensions: v.dimensions,
                });
            }
        }
    }

    (Some(chosen), ladder)
}

/// Extract the first valid HTTP(S) media URL embedded in plain text content.
fn extract_url_from_content(content: &str) -> Option<String> {
    for token in content.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| matches!(c, '(' | ')' | '<' | '>' | '"' | '\'' | ',' | ';'));
        if (cleaned.starts_with("https://") || cleaned.starts_with("http://"))
            && let Some(safe) = sanitize_playable_url(cleaned)
        {
            return Some(safe);
        }
    }
    None
}

fn is_bcp47_like(token: &str) -> bool {
    let len = token.len();
    (2..=35).contains(&len)
        && token.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Parse NIP-71 `text-track` tags into directly loadable WebVTT tracks and pending
/// addressable kind-39307 subtitle coordinates.
pub fn parse_caption_tracks(event: &Event) -> ResolvedCaptionTracks {
    let mut direct = Vec::new();
    let mut pending = Vec::new();
    let mut seen_urls = HashSet::new();
    let mut seen_coords = HashSet::new();

    for tag in event.tags.iter() {
        if tag.kind() != "text-track" {
            continue;
        }
        let slice = tag.as_slice();
        let Some(raw_ref) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            continue;
        };

        // Classify optional trailing slots semantically so canonical 4-element
        // `["text-track", url, type, lang]`, 5-element relay-hint forms,
        // 3-element `["text-track", url, "en"]`, empty-slot `["text-track", url, "", "en"]`,
        // and MIME-annotated `["text-track", url, "text/vtt", "en"]` all parse accurately.
        let mut relay_hint: Option<String> = None;
        let mut mime_type: Option<String> = None;
        let mut track_kind: Option<String> = None;
        let mut language: Option<String> = None;

        for raw_slot in slice.iter().skip(2) {
            let slot = raw_slot.trim();
            if slot.is_empty() {
                continue;
            }
            let lower = slot.to_ascii_lowercase();
            if lower.starts_with("wss://") || lower.starts_with("ws://") {
                relay_hint.get_or_insert_with(|| slot.to_string());
            } else if lower.starts_with("text/") {
                mime_type.get_or_insert(lower);
            } else if matches!(
                lower.as_str(),
                "captions" | "subtitles" | "chapters" | "descriptions" | "metadata"
            ) {
                track_kind.get_or_insert(lower);
            } else if is_bcp47_like(slot) {
                language.get_or_insert_with(|| slot.to_string());
            }
        }

        let track_type = track_kind.unwrap_or_else(|| "captions".to_string());
        // Reject explicitly non-caption tracks (`chapters`, `descriptions`, `metadata`).
        if !matches!(track_type.as_str(), "captions" | "subtitles") {
            continue;
        }
        let resolved_mime = mime_type.unwrap_or_else(|| DEFAULT_CAPTION_MIME.to_string());

        if let Some(safe_url) = sanitize_playable_url(raw_ref) {
            if seen_urls.insert(safe_url.clone()) {
                direct.push(CaptionTrack {
                    url: safe_url,
                    mime_type: resolved_mime,
                    language,
                    kind: track_type,
                    inline_content: None,
                });
            }
        } else if let Ok(coord) = Coordinate::parse(raw_ref) {
            let coord_str = coord.to_string();
            if seen_coords.insert(coord_str.clone()) {
                pending.push(PendingCaptionTrack {
                    coordinate: coord_str,
                    kind: coord.kind.as_u16(),
                    pubkey_hex: coord.public_key.to_hex(),
                    d_tag: coord.identifier,
                    relay_hint,
                    language,
                    track_type,
                });
            }
        }
    }

    ResolvedCaptionTracks { direct, pending }
}

/// Convert a fetched kind-39307 timed-text subtitle event into a [`CaptionTrack`].
pub fn parse_text_track_event(
    event: &Event,
    fallback_language: Option<&str>,
    fallback_kind: Option<&str>,
) -> Option<CaptionTrack> {
    if event.kind.as_u16() != KIND_TEXT_TRACK {
        return None;
    }
    let url = tag_value(event, "url")
        .and_then(|u| sanitize_playable_url(&u))
        .unwrap_or_default();
    let inline_content = (!event.content.trim().is_empty()).then(|| event.content.clone());
    if url.is_empty() && inline_content.is_none() {
        return None;
    }
    let mime_type = tag_value(event, "m")
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CAPTION_MIME.to_string());
    let language = tag_value(event, "l")
        .or_else(|| tag_value(event, "lang"))
        .or_else(|| fallback_language.map(str::to_string));
    let kind = fallback_kind
        .filter(|s| !s.is_empty())
        .unwrap_or("captions")
        .to_string();

    Some(CaptionTrack {
        url,
        mime_type,
        language,
        kind,
        inline_content,
    })
}

/// Merge and deduplicate caption tracks by non-empty URL (or language+inline hash
/// when a track carries only inline WebVTT content).
pub fn merge_caption_tracks(
    direct: &[CaptionTrack],
    resolved: &[CaptionTrack],
) -> Vec<CaptionTrack> {
    let mut out: Vec<CaptionTrack> = Vec::with_capacity(direct.len() + resolved.len());
    let mut seen_urls = HashSet::new();

    for track in direct.iter().chain(resolved.iter()) {
        if !track.url.is_empty() {
            if seen_urls.insert(track.url.clone()) {
                out.push(track.clone());
            } else if track.inline_content.is_some()
                && let Some(existing) = out.iter_mut().find(|t| t.url == track.url)
                && existing.inline_content.is_none()
            {
                existing.inline_content = track.inline_content.clone();
            }
        } else if track.inline_content.is_some() {
            out.push(track.clone());
        }
    }
    out
}

/// Build an `naddr1...` coordinate string embedding up to 3 valid relay hints.
fn build_video_naddr(kind: u16, pubkey: PublicKey, d_tag: &str, relay_hints: &[String]) -> Option<String> {
    let coord = Coordinate::new(Kind::Custom(kind), pubkey).identifier(d_tag);
    let relays: Vec<RelayUrl> = relay_hints
        .iter()
        .filter_map(|u| RelayUrl::parse(u.trim()).ok())
        .take(3)
        .collect();
    Nip19Coordinate::new(coord, relays).to_bech32().ok()
}

/// Parse a NIP-71 video event into a canonical [`ParsedVideo`].
pub fn parse_video_event(event: &Event, pref: PlaybackPreference) -> ParsedVideo {
    parse_video_event_with_bandwidth(event, pref, None)
}

/// Bandwidth-aware variant of [`parse_video_event`] for adaptive MP4 rendition ranking.
pub fn parse_video_event_with_bandwidth(
    event: &Event,
    pref: PlaybackPreference,
    bandwidth: Option<BandwidthTier>,
) -> ParsedVideo {
    let kind = event.kind.as_u16();
    let event_id = event.id.to_hex();
    let pubkey = event.pubkey.to_hex();
    let created_at = event.created_at.as_secs();

    let d_tag = tag_value(event, "d").filter(|s| !s.trim().is_empty());
    let title = tag_value(event, "title").filter(|s| !s.trim().is_empty());
    let summary = tag_value(event, "summary").filter(|s| !s.trim().is_empty());
    let published_at = tag_value(event, "published_at")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&ts| ts > 0)
        .unwrap_or(created_at);

    // Top-level media metadata fallbacks
    let top_duration = tag_value(event, "duration").and_then(|s| parse_duration_secs(&s));
    let top_dim = tag_value(event, "dim").and_then(|s| parse_dim_u32(&s));
    let top_mime = tag_value(event, "m").filter(|s| !s.trim().is_empty());
    let top_sha256 = tag_value(event, "x").filter(|s| !s.trim().is_empty());
    let top_size = tag_value(event, "size").and_then(|s| s.trim().parse::<u64>().ok());
    let top_blurhash = tag_value(event, "blurhash").filter(|s| !s.trim().is_empty());
    let top_thumbhash = tag_value(event, "thumbhash").filter(|s| !s.trim().is_empty());
    let top_alt = tag_value(event, "alt").filter(|s| !s.trim().is_empty());

    let mut top_thumbs: Vec<String> = Vec::new();
    for key in ["thumb", "image"] {
        for raw in tag_values(event, key) {
            if let Some(u) = sanitize_playable_url(&raw)
                && !top_thumbs.contains(&u)
            {
                top_thumbs.push(u);
            }
        }
    }
    let preview_gif = tag_value(event, "preview")
        .and_then(|raw| sanitize_playable_url(&raw))
        .filter(|u| url_path_ends_with(u, ".gif"));

    // Parse all `imeta` tags
    let mut variants: Vec<VideoVariant> = Vec::new();
    for tag in imeta_tags(event) {
        let mut v = VideoVariant::default();
        for (key, raw_val) in imeta_fields(tag) {
            let val = raw_val.trim();
            if val.is_empty() {
                continue;
            }
            match key {
                "url" => {
                    if let Some(u) = sanitize_playable_url(val) {
                        if v.url.is_empty() {
                            v.url = u;
                        } else if u != v.url {
                            if is_hls_candidate(&u, None) && v.hls_url.is_none() {
                                v.hls_url = Some(u);
                            } else if v.hls_url.as_deref() != Some(u.as_str())
                                && !v.fallbacks.contains(&u)
                            {
                                v.fallbacks.push(u);
                            }
                        }
                    }
                }
                "hls" | "stream" | "streaming" => {
                    if let Some(u) = sanitize_playable_url(val) {
                        if v.hls_url.is_none() {
                            v.hls_url = Some(u);
                        } else if !v.fallbacks.contains(&u) {
                            v.fallbacks.push(u);
                        }
                    }
                }
                "fallback" | "mp4" | "video" | "dash" => {
                    if let Some(u) = sanitize_playable_url(val)
                        && !v.fallbacks.contains(&u)
                    {
                        v.fallbacks.push(u);
                    }
                }
                "m" => {
                    if v.mime_type.is_none() {
                        v.mime_type = Some(val.to_string());
                    }
                }
                "x" => {
                    if v.sha256.is_none() {
                        v.sha256 = Some(val.to_string());
                    }
                }
                "size" => {
                    if v.size_bytes.is_none() {
                        v.size_bytes = val.parse().ok();
                    }
                }
                "dim" => {
                    if v.dimensions.is_none() {
                        v.dimensions = parse_dim_u32(val);
                    }
                }
                "duration" => {
                    if v.duration_secs.is_none() {
                        v.duration_secs = parse_duration_secs(val);
                    }
                }
                "image" | "thumb" => {
                    if let Some(u) = sanitize_playable_url(val)
                        && !v.thumbnails.contains(&u)
                    {
                        v.thumbnails.push(u);
                    }
                }
                "blurhash" if v.blurhash.is_none() => {
                    v.blurhash = Some(val.to_string());
                }
                "thumbhash" if v.thumbhash.is_none() => {
                    v.thumbhash = Some(val.to_string());
                }
                "alt" if v.alt.is_none() => {
                    v.alt = Some(val.to_string());
                }
                _ => {}
            }
        }
        // Promote `hls_url` or first fallback if an `imeta` omitted `url`.
        if v.url.is_empty() {
            if let Some(hls) = v.hls_url.take() {
                v.url = hls;
                if v.mime_type.is_none() {
                    v.mime_type = Some(HLS_MIME_TYPE.to_string());
                }
            } else if !v.fallbacks.is_empty() {
                v.url = v.fallbacks.remove(0);
            }
        }
        if !v.url.is_empty() {
            variants.push(v);
        }
    }

    // Collect top-level `url`, `streaming`, and unmarked `r` video URLs plus relay hints, credits & chapters
    let mut relay_hints: Vec<String> = Vec::new();
    let mut credits: Vec<VideoCredit> = Vec::new();
    let mut segments: Vec<VideoSegment> = Vec::new();
    let mut series_coordinate: Option<String> = None;
    let mut hashtags: Vec<String> = Vec::new();
    let mut content_warning = nip36::get_content_warning(&event.tags);
    let mut content_warning_labels: Vec<String> = Vec::new();
    let mut audio_ref: Option<VideoAudioRef> = None;
    let mut original_loops: Option<u64> = None;
    let mut provenance = VideoProvenanceMeta::default();

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(String::as_str) else {
            continue;
        };
        let val = slice.get(1).map(|s| s.trim()).unwrap_or("");
        if val.is_empty() {
            continue;
        }
        match name {
            "url" => {
                if let Some(u) = sanitize_playable_url(val)
                    && !variants.iter().any(|v| v.url == u)
                {
                    variants.push(VideoVariant {
                        url: u,
                        mime_type: top_mime.clone(),
                        dimensions: top_dim,
                        duration_secs: top_duration,
                        sha256: top_sha256.clone(),
                        size_bytes: top_size,
                        thumbnails: top_thumbs.clone(),
                        blurhash: top_blurhash.clone(),
                        thumbhash: top_thumbhash.clone(),
                        alt: top_alt.clone(),
                        ..Default::default()
                    });
                }
            }
            "streaming" => {
                if let Some(u) = sanitize_playable_url(val) {
                    let format_hint = slice.get(2).map(|s| s.trim().to_ascii_lowercase());
                    let mime = if format_hint.as_deref() == Some("hls") || url_path_ends_with(&u, ".m3u8") {
                        Some(HLS_MIME_TYPE.to_string())
                    } else {
                        None
                    };
                    if !variants.iter().any(|v| v.url == u) {
                        variants.push(VideoVariant {
                            url: u,
                            mime_type: mime,
                            dimensions: top_dim,
                            duration_secs: top_duration,
                            thumbnails: top_thumbs.clone(),
                            blurhash: top_blurhash.clone(),
                            thumbhash: top_thumbhash.clone(),
                            alt: top_alt.clone(),
                            ..Default::default()
                        });
                    }
                }
            }
            "r" => {
                if val.starts_with("wss://") || val.starts_with("ws://") {
                    if !relay_hints.iter().any(|r| r == val) {
                        relay_hints.push(val.to_string());
                    }
                } else {
                    let marker = slice.get(2).map(|s| s.trim().to_ascii_lowercase());
                    match marker.as_deref() {
                        Some("link") => {} // External web link, not a video source
                        Some("thumbnail") => {
                            if let Some(u) = sanitize_playable_url(val)
                                && !top_thumbs.contains(&u)
                            {
                                top_thumbs.push(u);
                            }
                        }
                        Some("video") | Some("hls") | Some("stream") => {
                            if let Some(u) = sanitize_playable_url(val)
                                && !variants.iter().any(|v| v.url == u)
                            {
                                let mime = if marker.as_deref() == Some("hls")
                                    || url_path_ends_with(&u, ".m3u8")
                                {
                                    Some(HLS_MIME_TYPE.to_string())
                                } else {
                                    top_mime.clone()
                                };
                                variants.push(VideoVariant {
                                    url: u,
                                    mime_type: mime,
                                    dimensions: top_dim,
                                    duration_secs: top_duration,
                                    ..Default::default()
                                });
                            }
                        }
                        // Unmarked `r` tags are NIP-12/NIP-71 webpage reference links,
                        // NOT playable media streams.
                        _ => {}
                    }
                }
            }
            "t" => {
                let normalized = val.trim_start_matches('#').to_ascii_lowercase();
                if !normalized.is_empty() && !hashtags.contains(&normalized) {
                    hashtags.push(normalized);
                }
            }
            "p" => {
                let target_pk = val.to_ascii_lowercase();
                if target_pk.len() == 64
                    && target_pk.chars().all(|c| c.is_ascii_hexdigit())
                    && !target_pk.eq_ignore_ascii_case(&pubkey)
                {
                    let slot2 = slice.get(2).map(|s| s.trim()).unwrap_or("");
                    let slot3 = slice.get(3).map(|s| s.trim()).unwrap_or("");
                    // Handle both `["p", pk, relay, role]` and `["p", pk, role]`
                    let (hint, role) = if !slot3.is_empty() {
                        let h = (slot2.starts_with("wss://") || slot2.starts_with("ws://"))
                            .then(|| slot2.to_string());
                        (h, Some(slot3))
                    } else if !slot2.is_empty()
                        && !slot2.starts_with("wss://")
                        && !slot2.starts_with("ws://")
                    {
                        (None, Some(slot2))
                    } else {
                        (None, None)
                    };
                    if let Some(role_str) = role {
                        let role_lower = role_str.to_ascii_lowercase();
                        if matches!(
                            role_lower.as_str(),
                            "collaborator" | "inspired-by" | "clip-source" | "creator" | "featuring"
                        ) {
                            credits.push(VideoCredit {
                                target: VideoCreditTarget::Person {
                                    pubkey_hex: target_pk,
                                },
                                label: role_str.to_string(),
                                relay_hint: hint,
                            });
                        }
                    }
                }
            }
            "e" => {
                let marker = slice.get(3).map(|s| s.trim().to_ascii_lowercase());
                if marker.as_deref() == Some("audio")
                    && val.len() == 64
                    && val.chars().all(|c| c.is_ascii_hexdigit())
                {
                    let hint = slice
                        .get(2)
                        .map(|s| s.trim().to_string())
                        .filter(|s| s.starts_with("wss://") || s.starts_with("ws://"));
                    let lower = val.to_ascii_lowercase();
                    if audio_ref.is_none() {
                        audio_ref = Some(VideoAudioRef {
                            event_id: lower.clone(),
                            relay_hint: hint.clone(),
                        });
                    }
                    credits.push(VideoCredit {
                        target: VideoCreditTarget::Event { event_id: lower },
                        label: "audio".to_string(),
                        relay_hint: hint,
                    });
                }
            }
            "a" => {
                let marker = slice.get(3).map(|s| s.trim().to_ascii_lowercase());
                let hint = slice
                    .get(2)
                    .map(|s| s.trim().to_string())
                    .filter(|s| s.starts_with("wss://") || s.starts_with("ws://"));
                match marker.as_deref() {
                    Some("series") if val.starts_with("30005:") => {
                        if series_coordinate.is_none() {
                            series_coordinate = Some(val.to_string());
                        }
                    }
                    Some("mention") | Some("inspired-by") | Some("clip-source") => {
                        credits.push(VideoCredit {
                            target: VideoCreditTarget::Video {
                                coordinate: val.to_string(),
                            },
                            label: marker.unwrap_or_default(),
                            relay_hint: hint,
                        });
                    }
                    _ => {}
                }
            }
            "l" => {
                // NIP-32 content-warning labels (`["l", "nudity", "content-warning"]`)
                let ns = slice.get(2).map(|s| s.trim().to_ascii_lowercase());
                if ns.as_deref() == Some("content-warning") {
                    let label = val.trim().to_string();
                    if !label.is_empty()
                        && !content_warning_labels
                            .iter()
                            .any(|l| l.eq_ignore_ascii_case(&label))
                    {
                        content_warning_labels.push(label.clone());
                    }
                    if content_warning.is_none() {
                        content_warning = Some((!label.is_empty()).then_some(label));
                    }
                }
            }
            "loops" => {
                if original_loops.is_none() {
                    original_loops = val.trim().parse::<u64>().ok().filter(|&n| n > 0);
                }
            }
            "verification" => {
                let v = val.trim();
                if !v.is_empty() && provenance.verification.is_none() {
                    provenance.verification = Some(v.to_string());
                }
            }
            "proofmode" => {
                if !val.trim().is_empty() {
                    provenance.has_proofmode = true;
                }
            }
            "c2pa" | "c2pa_manifest" => {
                if !val.trim().is_empty() {
                    provenance.has_c2pa = true;
                }
            }
            "device_attestation" => {
                if !val.trim().is_empty() {
                    provenance.has_device_attestation = true;
                }
            }
            "segment" => {
                let end_raw = slice.get(2).map(|s| s.trim()).unwrap_or("");
                let title_raw = slice.get(3).map(|s| s.trim()).unwrap_or("");
                if !title_raw.is_empty()
                    && let Some(start_secs) = parse_segment_timestamp(val)
                    && let Some(end_secs) = parse_segment_timestamp(end_raw)
                    && end_secs >= start_secs
                {
                    let thumbnail = slice
                        .get(4)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .and_then(sanitize_playable_url);
                    segments.push(VideoSegment {
                        start_secs,
                        end_secs,
                        title: title_raw.to_string(),
                        thumbnail,
                    });
                }
            }
            _ => {}
        }
    }
    segments.sort_compact_by(|a, b| {
        a.start_secs
            .total_cmp(&b.start_secs)
            .then_with(|| a.end_secs.total_cmp(&b.end_secs))
    });

    // Content URL fallback when no tag provided a playable candidate
    if variants.iter().all(|v| !v.can_be_video())
        && let Some(content_url) = extract_url_from_content(&event.content)
    {
        variants.push(VideoVariant {
            url: content_url,
            mime_type: top_mime.clone(),
            dimensions: top_dim,
            duration_secs: top_duration,
            ..Default::default()
        });
    }

    let captions = parse_caption_tracks(event);
    for pending in &captions.pending {
        if let Some(ref hint) = pending.relay_hint
            && !relay_hints.contains(hint)
        {
            relay_hints.push(hint.clone());
        }
    }

    let (chosen_opt, playback_candidates) =
        select_video_tracks_for_bandwidth(variants, pref, bandwidth);

    let mut thumbnails = chosen_opt
        .as_ref()
        .map(|v| v.thumbnails.clone())
        .unwrap_or_default();
    for t in top_thumbs {
        if !thumbnails.contains(&t) {
            thumbnails.push(t);
        }
    }
    let thumbnail = thumbnails.first().cloned();

    let dimensions = chosen_opt
        .as_ref()
        .and_then(|v| v.dimensions)
        .or(top_dim);
    let duration_secs = chosen_opt
        .as_ref()
        .and_then(|v| v.duration_secs)
        .or(top_duration);
    let formatted_duration = duration_secs.and_then(format_video_duration);
    let blurhash = chosen_opt
        .as_ref()
        .and_then(|v| v.blurhash.clone())
        .or(top_blurhash);
    let thumbhash = chosen_opt
        .as_ref()
        .and_then(|v| v.thumbhash.clone())
        .or(top_thumbhash);
    let alt = chosen_opt
        .as_ref()
        .and_then(|v| v.alt.clone())
        .or(top_alt);
    let sha256 = chosen_opt
        .as_ref()
        .and_then(|v| v.sha256.clone())
        .or(top_sha256);
    let size_bytes = chosen_opt
        .as_ref()
        .and_then(|v| v.size_bytes)
        .or(top_size);

    let (primary_url, primary_mime, primary_is_hls) = match playback_candidates.first() {
        Some(first) => (
            Some(first.url.clone()),
            first.mime_type.clone(),
            first.is_hls,
        ),
        None => (None, None, false),
    };

    let (coordinate, naddr) = if is_addressable_video(kind) {
        if let Some(ref d) = d_tag {
            let coord_str = format!("{kind}:{pubkey}:{d}");
            let encoded = build_video_naddr(kind, event.pubkey, d, &relay_hints);
            (Some(coord_str), encoded)
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    let is_vertical = is_vertical_video(kind)
        || (!is_horizontal_video(kind) && dimensions.is_some_and(|(w, h)| h > w));

    let provenance_opt = (provenance.verification.is_some()
        || provenance.has_proofmode
        || provenance.has_c2pa
        || provenance.has_device_attestation)
        .then_some(provenance);

    ParsedVideo {
        kind,
        event_id,
        pubkey,
        d_tag,
        coordinate,
        naddr,
        title,
        summary,
        description: event.content.clone(),
        published_at,
        created_at,
        playback_candidates,
        primary_url,
        primary_mime,
        primary_is_hls,
        thumbnail,
        thumbnails,
        preview_gif,
        blurhash,
        thumbhash,
        alt,
        dimensions,
        duration_secs,
        formatted_duration,
        sha256,
        size_bytes,
        hashtags,
        content_warning,
        content_warning_labels,
        audio_ref,
        original_loops,
        provenance: provenance_opt,
        captions,
        credits,
        segments,
        series_coordinate,
        relay_hints,
        is_vertical,
    }
}

/// Heuristic detecting legacy 16:9-stretched transcodes (`1280x720` or `854x480`)
/// of clips whose NIP-71 `dim` metadata declares an exact square (`W == H`).
pub fn is_legacy_stretched_square_frame(
    parsed: &ParsedVideo,
    decoded_w: u32,
    decoded_h: u32,
) -> bool {
    let Some((decl_w, decl_h)) = parsed.dimensions else {
        return false;
    };
    if decl_w == 0 || decl_w != decl_h {
        return false;
    }
    matches!((decoded_w, decoded_h), (1280, 720) | (854, 480))
}

fn parse_vtt_timestamp(raw: &str) -> Option<f64> {
    let trimmed = raw.trim().trim_start_matches('\u{FEFF}');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains(',') && !trimmed.contains('.') {
        let mut parts = trimmed.split(',');
        let head = parts.next()?;
        let frac = parts.next()?;
        if parts.next().is_none()
            && !frac.is_empty()
            && frac.bytes().all(|b| b.is_ascii_digit())
        {
            let normalized = format!("{head}.{frac}");
            return parse_segment_timestamp(&normalized);
        }
        return None;
    }
    parse_segment_timestamp(trimmed)
}

fn parse_cue_timing_line(line: &str) -> Option<(f64, f64)> {
    let (start_raw, rest) = line.split_once("-->")?;
    let end_token = rest.split_whitespace().next()?;
    let start_secs = parse_vtt_timestamp(start_raw.trim())?;
    let end_secs = parse_vtt_timestamp(end_token.trim())?;
    (end_secs > start_secs).then_some((start_secs, end_secs))
}

fn is_non_cue_block_header(line: &str) -> bool {
    for prefix in ["WEBVTT", "NOTE", "STYLE", "REGION"] {
        if let Some(rest) = line.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with([' ', '\t']))
        {
            return true;
        }
    }
    false
}

/// Parse a WebVTT (or SRT) subtitle document into chronologically ordered plain-text cues,
/// skipping `WEBVTT`/`NOTE`/`STYLE`/`REGION` blocks and stripping well-formed cue tags
/// (`<i>`, `<c.color>`, timestamps) so custom subtitle overlays render safely without `innerHTML`.
pub fn parse_webvtt_cues(raw: &str) -> Vec<VttCue> {
    let mut cues = Vec::new();
    let stripped = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut idx = 0usize;

    while idx < lines.len() {
        while idx < lines.len() && lines[idx].trim().is_empty() {
            idx += 1;
        }
        if idx >= lines.len() {
            break;
        }

        let first_line = lines[idx].trim();
        if is_non_cue_block_header(first_line) {
            idx += 1;
            while idx < lines.len() && !lines[idx].trim().is_empty() {
                idx += 1;
            }
            continue;
        }

        let timing = if let Some(t) = parse_cue_timing_line(first_line) {
            idx += 1;
            Some(t)
        } else if idx + 1 < lines.len()
            && let Some(t) = parse_cue_timing_line(lines[idx + 1].trim())
        {
            idx += 2;
            Some(t)
        } else {
            None
        };

        let Some((start_secs, end_secs)) = timing else {
            idx += 1;
            continue;
        };

        let mut text_lines = Vec::new();
        while idx < lines.len() {
            let trimmed = lines[idx].trim();
            if trimmed.is_empty() {
                idx += 1;
                break;
            }
            // Break cue text early when the next cue omits the separating blank line.
            if parse_cue_timing_line(trimmed).is_some() {
                break;
            }
            if idx + 1 < lines.len()
                && trimmed.bytes().all(|b| b.is_ascii_digit())
                && parse_cue_timing_line(lines[idx + 1].trim()).is_some()
            {
                break;
            }
            let cleaned = strip_vtt_markup(trimmed);
            if !cleaned.is_empty() {
                text_lines.push(cleaned);
            }
            idx += 1;
        }
        if !text_lines.is_empty() {
            cues.push(VttCue {
                start_secs,
                end_secs,
                text: text_lines.join("\n"),
            });
        }
    }

    cues.sort_compact_by(|a, b| {
        a.start_secs
            .total_cmp(&b.start_secs)
            .then_with(|| a.end_secs.total_cmp(&b.end_secs))
    });
    cues
}

fn decode_vtt_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx..];
        if let Some(tail) = after_amp.strip_prefix("&lt;") {
            out.push('<');
            rest = tail;
        } else if let Some(tail) = after_amp.strip_prefix("&gt;") {
            out.push('>');
            rest = tail;
        } else if let Some(tail) = after_amp.strip_prefix("&amp;") {
            out.push('&');
            rest = tail;
        } else if let Some(tail) = after_amp.strip_prefix("&nbsp;") {
            out.push(' ');
            rest = tail;
        } else if let Some(tail) = after_amp.strip_prefix("&quot;") {
            out.push('"');
            rest = tail;
        } else if let Some(tail) = after_amp.strip_prefix("&#39;") {
            out.push('\'');
            rest = tail;
        } else if let Some(tail) = after_amp.strip_prefix("&apos;") {
            out.push('\'');
            rest = tail;
        } else if let Some(tail) = after_amp.strip_prefix("&lrm;") {
            out.push('\u{200E}');
            rest = tail;
        } else if let Some(tail) = after_amp.strip_prefix("&rlm;") {
            out.push('\u{200F}');
            rest = tail;
        } else {
            out.push('&');
            rest = &after_amp[1..];
        }
    }
    out.push_str(rest);
    out
}

fn strip_vtt_markup(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(lt_idx) = rest.find('<') {
        out.push_str(&rest[..lt_idx]);
        let after_lt = &rest[lt_idx + 1..];
        let starts_tag = after_lt
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'/' || b.is_ascii_digit());
        if starts_tag
            && let Some(gt_idx) = after_lt.find('>')
            && !after_lt[..gt_idx].contains('<')
        {
            rest = &after_lt[gt_idx + 1..];
        } else {
            // Preserve literal unmatched `<` (e.g. `"2 < 3"`).
            out.push('<');
            rest = after_lt;
        }
    }
    out.push_str(rest);
    decode_vtt_entities(&out).trim().to_string()
}

/// Extract the primary playable video URL from an event for deduplication.
pub fn get_video_url(event: &Event) -> Option<String> {
    let pref = if is_vertical_video(event.kind.as_u16()) {
        PlaybackPreference::ShortLoop
    } else {
        PlaybackPreference::Adaptive
    };
    parse_video_event(event, pref).primary_url
}

/// Extract a canonical media deduplication identity (Blossom `x` SHA-256 or primary URL).
pub fn video_media_dedup_key(event: &Event) -> Option<String> {
    let pref = if is_vertical_video(event.kind.as_u16()) {
        PlaybackPreference::ShortLoop
    } else {
        PlaybackPreference::Adaptive
    };
    let parsed = parse_video_event(event, pref);
    if let Some(hash) = parsed
        .sha256
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Some(format!("sha256:{}", hash.to_ascii_lowercase()));
    }
    parsed.primary_url.map(|u| format!("url:{u}"))
}

/// Two-stage deduplication for NIP-71 video event lists:
///
/// 1. **Addressable revision dedup**: For addressable kinds (`34235`/`34236`) with
///    the same `(kind, pubkey, d-tag)`, retain only the newest revision (`created_at`,
///    tie-breaking by event ID).
/// 2. **Cross-kind media dedup**: When the same video exists as both regular (`21`/`22`)
///    and addressable (`34235`/`34236`), or duplicates sharing the same Blossom SHA-256
///    or primary URL, keep one copy placed at the first occurrence position, preferring
///    addressable kinds (and newer `created_at` on a tie).
pub fn dedupe_video_events(events: Vec<Event>) -> Vec<Event> {
    if events.is_empty() {
        return events;
    }

    // Stage 1: Addressable coordinate revision dedup (keep newest revision per (kind, pubkey, d)).
    let mut best_by_coord: HashMap<(u16, PublicKey, String), usize> = HashMap::new();
    let mut keep_stage1 = vec![true; events.len()];
    for (idx, event) in events.iter().enumerate() {
        let kind_u16 = event.kind.as_u16();
        if !is_addressable_video(kind_u16) {
            continue;
        }
        let Some(d_tag) = tag_value(event, "d").filter(|s| !s.is_empty()) else {
            continue;
        };
        let key = (kind_u16, event.pubkey, d_tag);
        match best_by_coord.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                let prev_idx = *entry.get();
                let prev = &events[prev_idx];
                let incoming_newer = event.created_at > prev.created_at
                    || (event.created_at == prev.created_at && event.id > prev.id);
                if incoming_newer {
                    keep_stage1[prev_idx] = false;
                    entry.insert(idx);
                } else {
                    keep_stage1[idx] = false;
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(idx);
            }
        }
    }

    let stage1: Vec<Event> = events
        .into_iter()
        .enumerate()
        .filter_map(|(i, ev)| keep_stage1[i].then_some(ev))
        .collect();

    // Stage 2: Cross-kind media identity dedup (Blossom SHA-256 or canonical URL).
    struct DedupSlot {
        first_idx: usize,
        best_idx: usize,
    }

    let mut media_map: HashMap<String, DedupSlot> = HashMap::new();
    let mut seen_media_ids: HashSet<EventId> = HashSet::new();
    let keys: Vec<Option<String>> = stage1.iter().map(video_media_dedup_key).collect();

    for (idx, event) in stage1.iter().enumerate() {
        if seen_media_ids.contains(&event.id) {
            continue;
        }
        if let Some(ref key) = keys[idx] {
            seen_media_ids.insert(event.id);
            match media_map.entry(key.clone()) {
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    let slot = entry.get_mut();
                    let existing = &stage1[slot.best_idx];
                    let incoming_addr = is_addressable_video(event.kind.as_u16());
                    let existing_addr = is_addressable_video(existing.kind.as_u16());
                    let incoming_better = (incoming_addr && !existing_addr)
                        || (incoming_addr == existing_addr
                            && event.created_at > existing.created_at);
                    if incoming_better {
                        slot.best_idx = idx;
                    }
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(DedupSlot {
                        first_idx: idx,
                        best_idx: idx,
                    });
                }
            }
        }
    }

    let mut result: Vec<Option<Event>> = vec![None; stage1.len()];
    let mut used_indices: HashSet<usize> = HashSet::new();

    for DedupSlot {
        first_idx,
        best_idx,
    } in media_map.into_values()
    {
        result[first_idx] = Some(stage1[best_idx].clone());
        used_indices.insert(first_idx);
        used_indices.insert(best_idx);
    }

    let mut seen_non_media_ids: HashSet<EventId> = HashSet::new();
    for (idx, event) in stage1.into_iter().enumerate() {
        if used_indices.contains(&idx) || result[idx].is_some() {
            continue;
        }
        if keys[idx].is_some() {
            continue;
        }
        if !seen_non_media_ids.insert(event.id) {
            continue;
        }
        result[idx] = Some(event);
    }

    result.into_iter().flatten().collect()
}

/// Single-step wheel/trackpad gesture pager for full-screen vertical feeds.
///
/// Accumulates scroll deltas within a gesture, emits **at most one** step
/// (`+1` next / `-1` previous) once `threshold` is crossed, and ignores
/// trailing trackpad momentum until no wheel events arrive for `gesture_gap_ms`
/// (default 150ms). Reversing direction mid-gesture resets accumulation.
#[derive(Clone, Debug)]
pub struct PointerScrollPager {
    gesture_gap_ms: u64,
    accumulated: f64,
    last_event_ms: Option<u64>,
    stepped_this_gesture: bool,
}

impl Default for PointerScrollPager {
    fn default() -> Self {
        Self::new(150)
    }
}

impl PointerScrollPager {
    pub fn new(gesture_gap_ms: u64) -> Self {
        Self {
            gesture_gap_ms,
            accumulated: 0.0,
            last_event_ms: None,
            stepped_this_gesture: false,
        }
    }

    /// Observe a wheel event timestamp, starting a new gesture after `gesture_gap_ms`.
    pub fn observe(&mut self, now_ms: u64) {
        let gap_exceeded = self
            .last_event_ms
            .is_none_or(|prev| now_ms.saturating_sub(prev) >= self.gesture_gap_ms);
        self.last_event_ms = Some(now_ms);
        if gap_exceeded {
            self.accumulated = 0.0;
            self.stepped_this_gesture = false;
        }
    }

    /// Feed one wheel delta (`> 0` downward/next, `< 0` upward/prev).
    /// Returns `+1`, `-1`, or `0`.
    pub fn add(&mut self, delta: f64, now_ms: u64, threshold: f64, can_step: bool) -> i32 {
        self.observe(now_ms);
        if self.stepped_this_gesture || !can_step || delta == 0.0 {
            return 0;
        }
        if self.accumulated * delta < 0.0 {
            self.accumulated = 0.0;
        }
        self.accumulated += delta;
        if self.accumulated.abs() < threshold {
            return 0;
        }
        let step = if self.accumulated > 0.0 { 1 } else { -1 };
        self.accumulated = 0.0;
        self.stepped_this_gesture = true;
        step
    }

    pub fn reset(&mut self) {
        self.accumulated = 0.0;
        self.last_event_ms = None;
        self.stepped_this_gesture = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::prelude::{Keys, Timestamp};

    fn build_event(kind: u16, content: &str, tags: Vec<Tag>, created_at: u64) -> Event {
        EventBuilder::new(Kind::Custom(kind), content)
            .tags(tags)
            .custom_created_at(Timestamp::from(created_at))
            .finalize(&Keys::generate())
            .expect("signed event")
    }

    fn build_event_with_keys(
        keys: &Keys,
        kind: u16,
        content: &str,
        tags: Vec<Tag>,
        created_at: u64,
    ) -> Event {
        EventBuilder::new(Kind::Custom(kind), content)
            .tags(tags)
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .expect("signed event")
    }

    #[test]
    fn extensionless_blossom_url_parses_via_declared_mime() {
        let ev = build_event(
            VIDEO_VERTICAL_ADDR,
            "Short clip",
            vec![
                Tag::identifier("clip-01"),
                Tag::custom("title", ["Extensionless Short"]),
                Tag::custom(
                    "imeta",
                    [
                        "url https://media.example.com/c855df3d07ba963e9097d5a151b0c14a0a3d494e4ff9b04a389bc0b5f5c16862",
                        "m video/mp4",
                        "dim 1080x1920",
                        "image https://media.example.com/e1d22b85609cb105dff64b4a402f13982a942dc59aee67218e6e3652c8597d2d",
                        "x c855df3d07ba963e9097d5a151b0c14a0a3d494e4ff9b04a389bc0b5f5c16862",
                        "blurhash TQHxc{D%X7_Nw{nio#RiRjaJX8oz",
                    ],
                ),
                Tag::custom("duration", ["6"]),
                Tag::custom("published_at", ["1789661611"]),
                Tag::custom("t", ["Nostr"]),
            ],
            1789661586,
        );

        let parsed = parse_video_event(&ev, PlaybackPreference::ShortLoop);
        assert_eq!(
            parsed.primary_url.as_deref(),
            Some("https://media.example.com/c855df3d07ba963e9097d5a151b0c14a0a3d494e4ff9b04a389bc0b5f5c16862")
        );
        assert_eq!(parsed.primary_mime.as_deref(), Some("video/mp4"));
        assert!(!parsed.primary_is_hls);
        assert_eq!(parsed.dimensions, Some((1080, 1920)));
        assert_eq!(parsed.formatted_duration.as_deref(), Some("0:06"));
        assert_eq!(parsed.published_at, 1789661611);
        assert_eq!(parsed.hashtags, vec!["nostr"]);
        assert!(parsed.naddr.as_deref().is_some_and(|n| n.starts_with("naddr1")));
        assert!(parsed.should_cover_portrait_stage());
    }

    #[test]
    fn adaptive_selection_picks_hls_master_and_skips_posters_and_audio() {
        let ev = build_event(
            VIDEO_HORIZONTAL_ADDR,
            "Multi-track HLS",
            vec![
                Tag::identifier("hls-ladder"),
                Tag::custom("title", ["Ladder Test"]),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/poster.jpg",
                        "m image/jpeg",
                        "dim 1600x900",
                    ],
                ),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/audio.m3u8",
                        "m audio/mp4",
                    ],
                ),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/360p.m3u8",
                        "m application/vnd.apple.mpegurl",
                        "dim 640x360",
                        "blurhash LEHV6nWB2yk8",
                    ],
                ),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/master.m3u8",
                        "m application/vnd.apple.mpegurl",
                        "dim 1920x1080",
                    ],
                ),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/fallback.mp4",
                        "m video/mp4",
                        "dim 1280x720",
                    ],
                ),
            ],
            1700000000,
        );

        let parsed = parse_video_event(&ev, PlaybackPreference::Adaptive);
        assert_eq!(
            parsed.primary_url.as_deref(),
            Some("https://cdn.example.com/master.m3u8")
        );
        assert!(parsed.primary_is_hls);
        assert_eq!(parsed.dimensions, Some((1920, 1080)));
        assert_eq!(
            parsed.thumbnail.as_deref(),
            Some("https://cdn.example.com/poster.jpg")
        );
        assert_eq!(parsed.blurhash.as_deref(), Some("LEHV6nWB2yk8"));
        // Failover ladder contains master, 360p, and MP4 (never poster or audio).
        let urls: Vec<&str> = parsed
            .playback_candidates
            .iter()
            .map(|c| c.url.as_str())
            .collect();
        assert_eq!(
            urls,
            vec![
                "https://cdn.example.com/master.m3u8",
                "https://cdn.example.com/360p.m3u8",
                "https://cdn.example.com/fallback.mp4",
            ]
        );
    }

    #[test]
    fn legacy_audio_mpegurl_alias_and_octet_stream_are_recognized_as_hls() {
        let ev = build_event(
            VIDEO_VERTICAL_ADDR,
            "",
            vec![
                Tag::identifier("alias-test"),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/poster.jpg",
                        "m image/jpeg",
                        "dim 1600x900",
                    ],
                ),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/master.m3u8",
                        "m audio/x-mpegurl",
                        "dim 1080x1920",
                    ],
                ),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/low.m3u8",
                        "m application/octet-stream",
                        "dim 360x640",
                    ],
                ),
            ],
            1700000000,
        );

        let parsed = parse_video_event(&ev, PlaybackPreference::Adaptive);
        assert_eq!(
            parsed.primary_url.as_deref(),
            Some("https://cdn.example.com/master.m3u8")
        );
        assert!(parsed.primary_is_hls);
        // Never take 16:9 poster dimensions over the 1080x1920 video.
        assert_eq!(parsed.dimensions, Some((1080, 1920)));
        assert_eq!(
            parsed.thumbnail.as_deref(),
            Some("https://cdn.example.com/poster.jpg")
        );
    }

    #[test]
    fn query_string_m3u8_is_not_mistaken_for_hls_and_short_loop_prefers_mp4() {
        let ev = build_event(
            VIDEO_VERTICAL_ADDR,
            "",
            vec![
                Tag::identifier("mp4-vs-hls"),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/video.mp4?ref=a.m3u8",
                        "m video/mp4",
                        "hls https://cdn.example.com/hls/master.m3u8",
                        "dim 720x1280",
                    ],
                ),
            ],
            1700000000,
        );

        // ShortLoop prefers direct MP4, keeping HLS as fallback rung #2.
        let short_parsed = parse_video_event(&ev, PlaybackPreference::ShortLoop);
        assert_eq!(
            short_parsed.primary_url.as_deref(),
            Some("https://cdn.example.com/video.mp4?ref=a.m3u8")
        );
        assert!(!short_parsed.primary_is_hls);
        assert_eq!(short_parsed.playback_candidates.len(), 2);
        assert!(short_parsed.playback_candidates[1].is_hls);

        // Adaptive prefers the expanded HLS manifest first.
        let adaptive_parsed = parse_video_event(&ev, PlaybackPreference::Adaptive);
        assert_eq!(
            adaptive_parsed.primary_url.as_deref(),
            Some("https://cdn.example.com/hls/master.m3u8")
        );
        assert!(adaptive_parsed.primary_is_hls);
    }

    #[test]
    fn caption_tracks_parse_direct_and_kind_39307_and_deduplicate() {
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();
        let coord_str = format!("39307:{pk_hex}:subtitles:abc");
        let vtt_url = "https://media.example.com/sub-en";

        let video = build_event_with_keys(
            &keys,
            VIDEO_VERTICAL_ADDR,
            "",
            vec![
                Tag::identifier("abc"),
                Tag::custom("text-track", [vtt_url, "wss://relay.example.com", "captions", "en"]),
                Tag::custom(
                    "text-track",
                    [coord_str.as_str(), "wss://relay.example.com", "captions", "en"],
                ),
                Tag::custom(
                    "text-track",
                    ["https://media.example.com/chapters.vtt", "", "chapters", "en"],
                ),
                // Reused audio pointer must NOT be misread as a caption track.
                Tag::custom("e", [&"11".repeat(32), "wss://relay.example.com", "audio"]),
            ],
            1700000000,
        );

        let parsed = parse_video_event(&video, PlaybackPreference::ShortLoop);
        assert_eq!(parsed.captions.direct.len(), 1);
        assert_eq!(parsed.captions.direct[0].url, vtt_url);
        assert_eq!(parsed.captions.pending.len(), 1);
        assert_eq!(parsed.captions.pending[0].kind, KIND_TEXT_TRACK);
        assert_eq!(parsed.credits.len(), 1);
        assert_eq!(parsed.credits[0].label, "audio");

        let sub_event = build_event_with_keys(
            &keys,
            KIND_TEXT_TRACK,
            "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nHello world\n",
            vec![
                Tag::identifier("subtitles:abc"),
                Tag::custom("url", [vtt_url]),
                Tag::custom("m", ["text/vtt"]),
                Tag::custom("l", ["en"]),
            ],
            1700000001,
        );
        let resolved = parse_text_track_event(&sub_event, Some("en"), Some("captions")).unwrap();
        let merged = merge_caption_tracks(&parsed.captions.direct, &[resolved]);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].inline_content.is_some());
    }

    #[test]
    fn dead_urls_and_legacy_typo_are_sanitized() {
        let ev = build_event(
            VIDEO_VERTICAL_ADDR,
            "",
            vec![
                Tag::identifier("legacy"),
                Tag::custom("url", ["https://vine.co/v/dead123"]),
                Tag::custom("url", ["https://apt.openvine.co/media/123-abc.mp4"]),
            ],
            1700000000,
        );
        let parsed = parse_video_event(&ev, PlaybackPreference::ShortLoop);
        assert_eq!(
            parsed.primary_url.as_deref(),
            Some("https://api.openvine.co/media/123-abc.mp4")
        );
    }

    #[test]
    fn two_stage_dedupe_keeps_newest_revision_and_prefers_addressable() {
        let keys = Keys::generate();
        let hash = "a".repeat(64);
        let old_addr = build_event_with_keys(
            &keys,
            VIDEO_VERTICAL_ADDR,
            "old title",
            vec![
                Tag::identifier("vid-1"),
                Tag::custom("imeta", ["url https://cdn.example.com/v1.mp4", &format!("x {hash}")]),
            ],
            1000,
        );
        let new_addr = build_event_with_keys(
            &keys,
            VIDEO_VERTICAL_ADDR,
            "updated title",
            vec![
                Tag::identifier("vid-1"),
                Tag::custom("imeta", ["url https://cdn.example.com/v2.mp4", &format!("x {hash}")]),
            ],
            2000,
        );
        let regular_dup = build_event_with_keys(
            &keys,
            VIDEO_VERTICAL,
            "regular copy",
            vec![Tag::custom(
                "imeta",
                ["url https://cdn.example.com/v1-copy.mp4", &format!("x {hash}")],
            )],
            2500,
        );

        let deduped = dedupe_video_events(vec![regular_dup, old_addr, new_addr.clone()]);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].id, new_addr.id);
    }

    #[test]
    fn pointer_scroll_pager_emits_single_step_per_momentum_gesture() {
        let mut pager = PointerScrollPager::new(150);
        assert_eq!(pager.add(30.0, 1000, 60.0, true), 0);
        assert_eq!(pager.add(40.0, 1020, 60.0, true), 1);
        // Trailing momentum within 150ms must not step again.
        assert_eq!(pager.add(80.0, 1050, 60.0, true), 0);
        assert_eq!(pager.add(80.0, 1120, 60.0, true), 0);
        // After a 150ms quiet gap, a new gesture can step cleanly.
        assert_eq!(pager.add(-70.0, 1300, 60.0, true), -1);
    }

    #[test]
    fn canonical_nip71_text_track_preserves_language_and_skips_chapters() {
        let ev = build_event(
            VIDEO_HORIZONTAL,
            "",
            vec![
                Tag::custom("imeta", ["url https://cdn.example.com/movie.mp4", "m video/mp4"]),
                Tag::custom(
                    "text-track",
                    ["https://cdn.example.com/sub-en.vtt", "subtitles", "en"],
                ),
                Tag::custom(
                    "text-track",
                    ["https://cdn.example.com/cap-es.vtt", "captions", "es"],
                ),
                Tag::custom(
                    "text-track",
                    ["https://cdn.example.com/chapters.vtt", "chapters", "en"],
                ),
                Tag::custom(
                    "text-track",
                    ["https://cdn.example.com/chapters-nolang.vtt", "chapters"],
                ),
            ],
            1700000000,
        );

        let tracks = parse_caption_tracks(&ev);
        assert_eq!(tracks.direct.len(), 2);
        assert_eq!(tracks.direct[0].url, "https://cdn.example.com/sub-en.vtt");
        assert_eq!(tracks.direct[0].kind, "subtitles");
        assert_eq!(tracks.direct[0].language.as_deref(), Some("en"));
        assert_eq!(tracks.direct[1].url, "https://cdn.example.com/cap-es.vtt");
        assert_eq!(tracks.direct[1].kind, "captions");
        assert_eq!(tracks.direct[1].language.as_deref(), Some("es"));
    }

    #[test]
    fn unmarked_r_webpage_links_are_not_treated_as_playable_video_candidates() {
        let ev = build_event(
            VIDEO_HORIZONTAL,
            "Watch my blog post too!",
            vec![
                Tag::custom("imeta", ["url https://cdn.example.com/clip.mp4", "m video/mp4"]),
                Tag::custom("r", ["https://example.com/blog/post"]),
                Tag::custom("r", ["https://example.com/another-page", ""]),
                Tag::custom("r", ["https://cdn.example.com/backup.mp4", "video"]),
                Tag::custom("r", ["wss://relay.example.com"]),
            ],
            1700000000,
        );

        let parsed = parse_video_event(&ev, PlaybackPreference::Adaptive);
        let urls: Vec<&str> = parsed
            .playback_candidates
            .iter()
            .map(|c| c.url.as_str())
            .collect();
        assert_eq!(
            urls,
            vec![
                "https://cdn.example.com/clip.mp4",
                "https://cdn.example.com/backup.mp4",
            ]
        );
        assert_eq!(parsed.relay_hints, vec!["wss://relay.example.com"]);

        // An event with ONLY an unmarked `r` webpage link must not yield a bogus video URL.
        let link_only = build_event(
            VIDEO_HORIZONTAL,
            "",
            vec![Tag::custom("r", ["https://example.com/article"])],
            1700000001,
        );
        let parsed_link_only = parse_video_event(&link_only, PlaybackPreference::Adaptive);
        assert!(parsed_link_only.primary_url.is_none());
        assert!(parsed_link_only.playback_candidates.is_empty());
    }

    #[test]
    fn multi_url_imeta_keeps_first_url_and_preserves_fallbacks_and_hls() {
        let ev = build_event(
            VIDEO_HORIZONTAL,
            "",
            vec![Tag::custom(
                "imeta",
                [
                    "url https://primary.example.com/clip.mp4",
                    "url https://mirror.example.com/clip.mp4",
                    "url https://hls.example.com/master.m3u8",
                    "url https://primary.example.com/clip.mp4",
                    "m video/mp4",
                    "dim 1920x1080",
                ],
            )],
            1700000000,
        );

        // ShortLoop keeps the first progressive MP4 URL as primary, with HLS + mirror as fallbacks.
        let short_parsed = parse_video_event(&ev, PlaybackPreference::ShortLoop);
        assert_eq!(
            short_parsed.primary_url.as_deref(),
            Some("https://primary.example.com/clip.mp4")
        );
        let short_urls: Vec<&str> = short_parsed
            .playback_candidates
            .iter()
            .map(|c| c.url.as_str())
            .collect();
        assert_eq!(
            short_urls,
            vec![
                "https://primary.example.com/clip.mp4",
                "https://hls.example.com/master.m3u8",
                "https://mirror.example.com/clip.mp4",
            ]
        );

        // Adaptive promotes the extracted `.m3u8` HLS entry first, keeping primary MP4 and mirror behind it.
        let adaptive_parsed = parse_video_event(&ev, PlaybackPreference::Adaptive);
        assert_eq!(
            adaptive_parsed.primary_url.as_deref(),
            Some("https://hls.example.com/master.m3u8")
        );
        assert!(adaptive_parsed.primary_is_hls);
        let adaptive_urls: Vec<&str> = adaptive_parsed
            .playback_candidates
            .iter()
            .map(|c| c.url.as_str())
            .collect();
        assert_eq!(
            adaptive_urls,
            vec![
                "https://hls.example.com/master.m3u8",
                "https://primary.example.com/clip.mp4",
                "https://mirror.example.com/clip.mp4",
            ]
        );
    }

    #[test]
    fn segment_timestamp_formatter_parser_and_chapter_tags_round_trip() {
        assert_eq!(format_segment_timestamp(0.0), "00:00:00.000");
        assert_eq!(format_segment_timestamp(65.25), "00:01:05.250");
        assert_eq!(format_segment_timestamp(3723.5), "01:02:03.500");

        assert_eq!(parse_segment_timestamp("00:00:00.000"), Some(0.0));
        assert_eq!(parse_segment_timestamp("00:01:05.250"), Some(65.25));
        assert_eq!(parse_segment_timestamp("01:02:03.500"), Some(3723.5));
        assert_eq!(parse_segment_timestamp("02:30"), Some(150.0));
        assert_eq!(parse_segment_timestamp("42.5"), Some(42.5));
        assert_eq!(parse_segment_timestamp("-1"), None);
        assert_eq!(parse_segment_timestamp("00:65:00"), None);
        assert_eq!(parse_segment_timestamp("not-a-time"), None);

        let ch1 = VideoSegment {
            start_secs: 0.0,
            end_secs: 45.5,
            title: "Intro".to_string(),
            thumbnail: Some("https://cdn.example.com/ch1.jpg".to_string()),
        };
        let ch2 = VideoSegment {
            start_secs: 45.5,
            end_secs: 180.0,
            title: "Deep Dive".to_string(),
            thumbnail: None,
        };

        let ev = build_event(
            VIDEO_HORIZONTAL,
            "Chaptered video",
            vec![
                Tag::custom("imeta", ["url https://cdn.example.com/vid.mp4", "m video/mp4"]),
                // Out of order on the wire: parser must sort chronologically.
                ch2.to_tag(),
                ch1.to_tag(),
                // Private/non-public thumbnail is stripped while keeping the chapter.
                Tag::custom(
                    "segment",
                    [
                        "00:03:00.000",
                        "00:04:15.000",
                        "Outro",
                        "http://127.0.0.1/private.jpg",
                    ],
                ),
                // Malformed/inverted/empty-title segments are rejected cleanly.
                Tag::custom("segment", ["00:02:00.000", "00:01:00.000", "Backwards"]),
                Tag::custom("segment", ["00:00:10.000", "00:00:20.000", "   "]),
            ],
            1700000000,
        );

        let parsed = parse_video_event(&ev, PlaybackPreference::Adaptive);
        assert_eq!(parsed.segments.len(), 3);
        assert_eq!(parsed.segments[0], ch1);
        assert_eq!(parsed.segments[1], ch2);
        assert_eq!(
            parsed.segments[2],
            VideoSegment {
                start_secs: 180.0,
                end_secs: 255.0,
                title: "Outro".to_string(),
                thumbnail: None,
            }
        );
    }

    #[test]
    fn bandwidth_tier_ranks_short_loop_mp4_renditions() {
        let variants = vec![
            VideoVariant {
                url: "https://cdn.example.com/1080.mp4".to_string(),
                mime_type: Some("video/mp4".to_string()),
                dimensions: Some((1080, 1920)),
                ..Default::default()
            },
            VideoVariant {
                url: "https://cdn.example.com/720.mp4".to_string(),
                mime_type: Some("video/mp4".to_string()),
                dimensions: Some((720, 1280)),
                ..Default::default()
            },
            VideoVariant {
                url: "https://cdn.example.com/480.mp4".to_string(),
                mime_type: Some("video/mp4".to_string()),
                dimensions: Some((480, 854)),
                ..Default::default()
            },
        ];

        let (low_best, _) = select_video_tracks_for_bandwidth(
            variants.clone(),
            PlaybackPreference::ShortLoop,
            Some(BandwidthTier::Low),
        );
        assert_eq!(low_best.unwrap().url, "https://cdn.example.com/480.mp4");

        let (med_best, _) = select_video_tracks_for_bandwidth(
            variants.clone(),
            PlaybackPreference::ShortLoop,
            Some(BandwidthTier::Medium),
        );
        assert_eq!(med_best.unwrap().url, "https://cdn.example.com/720.mp4");

        let (high_best, _) = select_video_tracks_for_bandwidth(
            variants,
            PlaybackPreference::ShortLoop,
            Some(BandwidthTier::High),
        );
        assert_eq!(high_best.unwrap().url, "https://cdn.example.com/1080.mp4");
    }

    #[test]
    fn parses_multi_nip32_cw_audio_loops_provenance_and_legacy_square() {
        let audio_id = "a".repeat(64);
        let ev = build_event(
            VIDEO_VERTICAL,
            "Square clip",
            vec![
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example.com/clip.mp4",
                        "m video/mp4",
                        "dim 480x480",
                    ],
                ),
                Tag::custom("l", ["flashing-lights", "content-warning"]),
                Tag::custom("l", ["loud-audio", "content-warning"]),
                Tag::custom("e", [audio_id.as_str(), "wss://relay.example.com", "audio"]),
                Tag::custom("loops", ["2450"]),
                Tag::custom("verification", ["verified_mobile"]),
                Tag::custom("proofmode", ["pgp-bundle"]),
                Tag::custom("c2pa", ["manifest-v1"]),
            ],
            1700000100,
        );
        let parsed = parse_video_event(&ev, PlaybackPreference::ShortLoop);
        assert_eq!(
            parsed.content_warning_labels,
            vec!["flashing-lights".to_string(), "loud-audio".to_string()]
        );
        assert_eq!(
            parsed.audio_ref,
            Some(VideoAudioRef {
                event_id: audio_id,
                relay_hint: Some("wss://relay.example.com".to_string()),
            })
        );
        assert_eq!(parsed.original_loops, Some(2450));
        let prov = parsed.provenance.as_ref().expect("provenance");
        assert_eq!(prov.verification.as_deref(), Some("verified_mobile"));
        assert!(prov.has_proofmode);
        assert!(prov.has_c2pa);
        assert!(!prov.cryptographically_verified);

        assert!(is_legacy_stretched_square_frame(&parsed, 1280, 720));
        assert!(is_legacy_stretched_square_frame(&parsed, 854, 480));
        assert!(!is_legacy_stretched_square_frame(&parsed, 480, 480));
    }

    #[test]
    fn parse_webvtt_cues_strips_tags_and_sorts() {
        let vtt = "WEBVTT\n\n00:00:03.000 --> 00:00:05.500 align:middle\n<i>Hello &amp; welcome</i>\n\n00:00:00.500 --> 00:00:02.000\n<c.yellow>First</c> line\nSecond line\n";
        let cues = parse_webvtt_cues(vtt);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "First line\nSecond line");
        assert!((cues[0].start_secs - 0.5).abs() < 0.001);
        assert_eq!(cues[1].text, "Hello & welcome");
        assert!((cues[1].end_secs - 5.5).abs() < 0.001);
    }

    #[test]
    fn sanitize_playable_url_rejects_single_slash_and_control_chars_and_canonicalizes() {
        assert_eq!(
            sanitize_playable_url("  https://cdn.example.com/video.mp4  "),
            Some("https://cdn.example.com/video.mp4".to_string())
        );
        for bad in [
            "https:/cdn.example.com/video.mp4",
            "http:/cdn.example.com/video.mp4",
            "https:\\cdn.example.com/video.mp4",
            "ht\ttps://cdn.example.com/video.mp4",
            "https://cdn.example\r\n.com/video.mp4",
            "https://cdn.example.com/video.mp4\n",
            "https://127.0.0.1/video.mp4",
            "javascript:alert(1)",
        ] {
            assert_eq!(sanitize_playable_url(bad), None, "{bad:?} must be rejected");
        }
    }

    #[test]
    fn bandwidth_tier_ranks_known_oversized_ahead_of_unknown_and_ignores_zero_dims() {
        let variants = vec![
            VideoVariant {
                url: "https://cdn.example.com/unknown.mp4".to_string(),
                mime_type: Some("video/mp4".to_string()),
                dimensions: None,
                ..Default::default()
            },
            VideoVariant {
                url: "https://cdn.example.com/zero.mp4".to_string(),
                mime_type: Some("video/mp4".to_string()),
                dimensions: Some((0, 0)),
                ..Default::default()
            },
            VideoVariant {
                url: "https://cdn.example.com/1080.mp4".to_string(),
                mime_type: Some("video/mp4".to_string()),
                dimensions: Some((1080, 1920)),
                ..Default::default()
            },
            VideoVariant {
                url: "https://cdn.example.com/720.mp4".to_string(),
                mime_type: Some("video/mp4".to_string()),
                dimensions: Some((720, 1280)),
                ..Default::default()
            },
        ];

        // Under Low (cap 480p), none fit <= 480p: smallest known oversized (720p) must win,
        // followed by 1080p, while unknown (`None`) and zero (`0x0`) rank last.
        let (chosen, ladder) = select_video_tracks_for_bandwidth(
            variants,
            PlaybackPreference::ShortLoop,
            Some(BandwidthTier::Low),
        );
        assert_eq!(chosen.unwrap().url, "https://cdn.example.com/720.mp4");
        let urls: Vec<&str> = ladder.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://cdn.example.com/720.mp4",
                "https://cdn.example.com/1080.mp4",
                "https://cdn.example.com/unknown.mp4",
                "https://cdn.example.com/zero.mp4",
            ]
        );
    }

    #[test]
    fn parse_webvtt_cues_handles_bom_blocks_missing_blanks_srt_commas_lt_and_entities() {
        let vtt = concat!(
            "\u{FEFF}WEBVTT - Demo\n",
            "Kind: captions\n",
            "\n",
            "NOTE\n",
            "This note mentions 00:00:00.100 --> 00:00:00.500 and must be ignored\n",
            "\n",
            "STYLE\n",
            "::cue { color: yellow; }\n",
            "\n",
            "REGION\n",
            "id:r1\n",
            "width:40%\n",
            "\n",
            "1\n",
            "00:00:01,500 --> 00:00:03,250\n",
            "2 < 3 and &amp;lt;stay-escaped&amp;gt; &quot;hi&#39;s&quot;&nbsp;&lrm;ok&rlm;\n",
            "00:00:03.500 --> 00:00:05.000\n",
            "<v.loud Alice><i>Direct</i> next cue without blank line</v>\n",
        );

        let cues = parse_webvtt_cues(vtt);
        assert_eq!(cues.len(), 2);
        assert!((cues[0].start_secs - 1.5).abs() < 0.001);
        assert!((cues[0].end_secs - 3.25).abs() < 0.001);
        assert_eq!(
            cues[0].text,
            "2 < 3 and &lt;stay-escaped&gt; \"hi's\" \u{200E}ok\u{200F}"
        );
        assert!((cues[1].start_secs - 3.5).abs() < 0.001);
        assert!((cues[1].end_secs - 5.0).abs() < 0.001);
        assert_eq!(cues[1].text, "Direct next cue without blank line");

        // Headerless BOM-prefixed cue still parses cleanly.
        let headerless = "\u{FEFF}00:00:00.000 --> 00:00:01.000\n1 < 2 > 0\n";
        let cues2 = parse_webvtt_cues(headerless);
        assert_eq!(cues2.len(), 1);
        assert_eq!(cues2[0].text, "1 < 2 > 0");
    }

    #[test]
    fn parse_caption_tracks_accepts_3elem_empty_relay_mime_and_rejects_non_captions() {
        let ev = build_event(
            VIDEO_VERTICAL,
            "",
            vec![
                Tag::custom("text-track", ["https://cdn.example.com/a.vtt", "en"]),
                Tag::custom("text-track", ["https://cdn.example.com/b.vtt", "", "fr"]),
                Tag::custom(
                    "text-track",
                    ["https://cdn.example.com/c.vtt", "text/vtt", "de-DE"],
                ),
                Tag::custom(
                    "text-track",
                    ["https://cdn.example.com/d.srt", "text/srt", "subtitles", "es"],
                ),
                Tag::custom(
                    "text-track",
                    ["https://cdn.example.com/chap.vtt", "chapters", "en"],
                ),
                Tag::custom(
                    "text-track",
                    ["https://cdn.example.com/desc.vtt", "", "descriptions", "en"],
                ),
                Tag::custom(
                    "text-track",
                    ["https://cdn.example.com/meta.vtt", "metadata", "en"],
                ),
            ],
            1700000000,
        );

        let tracks = parse_caption_tracks(&ev);
        assert_eq!(tracks.direct.len(), 4);
        assert_eq!(tracks.direct[0].url, "https://cdn.example.com/a.vtt");
        assert_eq!(tracks.direct[0].kind, "captions");
        assert_eq!(tracks.direct[0].language.as_deref(), Some("en"));
        assert_eq!(tracks.direct[0].mime_type, "text/vtt");

        assert_eq!(tracks.direct[1].url, "https://cdn.example.com/b.vtt");
        assert_eq!(tracks.direct[1].kind, "captions");
        assert_eq!(tracks.direct[1].language.as_deref(), Some("fr"));

        assert_eq!(tracks.direct[2].url, "https://cdn.example.com/c.vtt");
        assert_eq!(tracks.direct[2].kind, "captions");
        assert_eq!(tracks.direct[2].mime_type, "text/vtt");
        assert_eq!(tracks.direct[2].language.as_deref(), Some("de-DE"));

        assert_eq!(tracks.direct[3].url, "https://cdn.example.com/d.srt");
        assert_eq!(tracks.direct[3].kind, "subtitles");
        assert_eq!(tracks.direct[3].mime_type, "text/srt");
        assert_eq!(tracks.direct[3].language.as_deref(), Some("es"));
    }
}
