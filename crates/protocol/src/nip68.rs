//! NIP-68 picture events (`kind 20`) — canonical parser, media validation,
//! feed aspect clamping, title derivation, and journal day-bucket formatting.
//!
//! Pure protocol module (zero Dioxus, platform, or store dependencies).

use std::collections::HashSet;

use chrono::{DateTime, Datelike, FixedOffset};
use nostr::event::{Event, Tag, UnsignedEvent};
use nostr::key::PublicKey;

use crate::close_friends::{
    self, has_close_friends_audience, normalize_hex_pubkey, parse_encrypted_imeta_tag,
    MediaEncryption,
};
use crate::event::{all_tag_values, first_tag_value, imeta_fields, parse_dimensions};
use crate::nips::nip36;
use crate::stories;
use crate::validation::is_public_media_url;

/// NIP-68 picture event kind.
pub const KIND_PICTURE: u16 = 20;
/// Tallest aspect ratio (width / height) allowed in the journal feed (4:5 portrait).
pub const MIN_FEED_ASPECT: f64 = 0.8;
/// Widest aspect ratio (width / height) allowed in the journal feed (~1.91:1 landscape).
pub const MAX_FEED_ASPECT: f64 = 1.91;
/// Max character length when deriving a fallback title from caption text.
const MAX_DERIVED_TITLE_CHARS: usize = 80;
/// Hard cap on `annotate-user` pins parsed per image to bound hostile events.
const MAX_ANNOTATIONS_PER_IMAGE: usize = 32;

/// Known non-image webpage hosts whose URLs sometimes appear in malformed `imeta` tags.
const WEBPAGE_HOST_DENYLIST: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "twitter.com",
    "x.com",
    "tiktok.com",
    "instagram.com",
    "vimeo.com",
    "twitch.tv",
    "reddit.com",
    "github.com",
];

/// Video file extensions excluded from NIP-68 still-picture slots.
const VIDEO_EXTENSIONS: &[&str] = &[".mp4", ".mov", ".webm", ".mkv", ".m3u8", ".avi", ".m4v"];

/// Explicit raster image extensions used for legacy non-`imeta` fallback URLs.
const IMAGE_EXTENSIONS: &[&str] = &[".jpg", ".jpeg", ".png", ".webp", ".gif", ".avif"];

/// Normalized person-tag pin parsed from a NIP-68 `imeta` `annotate-user` field
/// (`"<64-hex-pubkey>:<x>:<y>"` with `x` and `y` in `0.0..=1.0`).
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoUserAnnotation {
    /// Lowercase 64-char hex pubkey.
    pub pubkey: String,
    /// Horizontal normalized coordinate in `0.0..=1.0`.
    pub x: f64,
    /// Vertical normalized coordinate in `0.0..=1.0`.
    pub y: f64,
}

fn format_normalized_coord(v: f64) -> String {
    let clamped = (v.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    let s = format!("{clamped:.4}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

impl PhotoUserAnnotation {
    /// Parse `"<64-hex-pubkey>:<x>:<y>"`, rejecting non-hex pubkeys, NaN/Inf,
    /// or coordinates outside `0.0..=1.0`.
    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.trim().split(':');
        let pk_raw = parts.next()?;
        let x_raw = parts.next()?;
        let y_raw = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let pubkey = normalize_hex_pubkey(pk_raw)?;
        let x = x_raw.trim().parse::<f64>().ok()?;
        let y = y_raw.trim().parse::<f64>().ok()?;
        if !x.is_finite()
            || !y.is_finite()
            || !(0.0..=1.0).contains(&x)
            || !(0.0..=1.0).contains(&y)
        {
            return None;
        }
        Some(Self { pubkey, x, y })
    }

    /// Format as `"<64-hex-pubkey>:<x>:<y>"` suitable for an `imeta` `annotate-user` field.
    pub fn to_imeta_value(&self) -> Option<String> {
        let pubkey = normalize_hex_pubkey(&self.pubkey)?;
        if !self.x.is_finite() || !self.y.is_finite() {
            return None;
        }
        let x_str = format_normalized_coord(self.x);
        let y_str = format_normalized_coord(self.y);
        Some(format!("{pubkey}:{x_str}:{y_str}"))
    }
}

/// One picture frame inside a NIP-68 [`PhotoPost`].
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoMedia {
    pub url: String,
    pub mime: Option<String>,
    pub alt: Option<String>,
    pub dim: Option<(u32, u32)>,
    pub blurhash: Option<String>,
    pub thumbhash: Option<String>,
    pub sha256: Option<String>,
    pub plain_sha256: Option<String>,
    /// File byte size from `imeta` `size`.
    pub size: Option<u64>,
    /// Media host service identifier from `imeta` `service` (e.g. `"nip96"`, `"blossom"`).
    pub service: Option<String>,
    /// Person-tag coordinate annotations from `imeta` `annotate-user`.
    pub annotations: Vec<PhotoUserAnnotation>,
    pub fallbacks: Vec<String>,
    /// Present on Close Friends E2E-encrypted photos.
    pub encryption: Option<MediaEncryption>,
    /// Optional preview/cover URL.
    pub preview_url: Option<String>,
    pub preview_encryption: Option<MediaEncryption>,
}

impl PhotoMedia {
    /// Serialize public NIP-68/NIP-92 `imeta` key-value fields (including `size`,
    /// `service`, and `annotate-user` entries when present).
    pub fn to_imeta_fields(&self) -> Vec<String> {
        let mut fields = vec![format!("url {}", self.url.trim())];
        if let Some(m) = self.mime.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            fields.push(format!("m {m}"));
        }
        if let Some(x) = self.sha256.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            fields.push(format!("x {}", x.to_ascii_lowercase()));
        }
        if let Some(ox) = self
            .plain_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            fields.push(format!("ox {}", ox.to_ascii_lowercase()));
        }
        if let Some(size) = self.size {
            fields.push(format!("size {size}"));
        }
        if let Some((w, h)) = self.dim
            && w > 0
            && h > 0
        {
            fields.push(format!("dim {w}x{h}"));
        }
        if let Some(bh) = self
            .blurhash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            fields.push(format!("blurhash {bh}"));
        }
        if let Some(th) = self
            .thumbhash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            fields.push(format!("thumbhash {th}"));
        }
        if let Some(alt) = self.alt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            fields.push(format!("alt {alt}"));
        }
        if let Some(svc) = self
            .service
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            fields.push(format!("service {svc}"));
        }
        for fb in &self.fallbacks {
            let trimmed = fb.trim();
            if !trimmed.is_empty() {
                fields.push(format!("fallback {trimmed}"));
            }
        }
        for ann in self.annotations.iter().take(MAX_ANNOTATIONS_PER_IMAGE) {
            if let Some(val) = ann.to_imeta_value() {
                fields.push(format!("annotate-user {val}"));
            }
        }
        fields
    }

    /// Build a `["imeta", ...]` tag representing this public photo frame.
    pub fn to_imeta_tag(&self) -> Tag {
        Tag::custom("imeta", self.to_imeta_fields())
    }
}

/// Canonical representation of a public or Close Friends photo moment.
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoPost {
    /// Lowercase hex event ID (signed event ID for public, computed rumor ID for private).
    pub id: String,
    /// Lowercase hex author pubkey.
    pub author: String,
    /// Unix timestamp in seconds.
    pub created_at: u64,
    /// Signed Nostr event for public NIP-68 posts; `None` for private gift-wrapped rumors.
    pub event: Option<Event>,
    /// Raw tags (useful for inspecting private rumors without fabricating an `Event`).
    pub tags: Vec<Tag>,
    pub images: Vec<PhotoMedia>,
    pub title: Option<String>,
    pub caption: String,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub hashtags: Vec<String>,
    /// Tagged people (`p` tags excluding author) on public photos.
    pub tagged_pubkeys: Vec<String>,
    /// Optional NIP-36 content warning (`Some(None)` = bare warning, `Some(Some(reason))`).
    pub content_warning: Option<Option<String>>,
    /// True when unwrapped from a NIP-59 Close Friends gift wrap.
    pub is_private: bool,
    /// Recipient pubkeys (`p` tags) for private Close Friends posts.
    pub recipients: Vec<String>,
}

impl PhotoPost {
    /// Parse a public signed NIP-68 (`kind 20`) event.
    ///
    /// Rejects stories, Close Friends-tagged events (fail-closed), non-image/video
    /// URLs, webpage links, non-HTTPS/private-network hosts, and posts with zero
    /// valid images.
    pub fn parse_public(event: &Event) -> Option<Self> {
        if event.kind.as_u16() != KIND_PICTURE {
            return None;
        }
        if stories::is_story_event(event) {
            return None;
        }
        if has_close_friends_audience(&event.tags) {
            return None;
        }

        let mut images = parse_public_imeta_images(&event.tags);
        if images.is_empty()
            && let Some(fallback) = parse_legacy_url_tag(&event.tags)
        {
            images.push(fallback);
        }
        if images.is_empty() {
            return None;
        }

        let author = event.pubkey.to_hex();
        let title = first_tag_value(&event.tags, "title")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let caption = event.content.trim().to_string();
        let location = first_tag_value(&event.tags, "location")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let geohash = extract_best_geohash(&event.tags);
        let hashtags = extract_hashtags_from_tags(&event.tags);
        let tagged_pubkeys = extract_pubkeys_from_tags(&event.tags, Some(author.as_str()));
        let content_warning = nip36::get_content_warning(&event.tags);

        Some(Self {
            id: event.id.to_hex(),
            author,
            created_at: event.created_at.as_secs(),
            event: Some(event.clone()),
            tags: event.tags.as_slice().to_vec(),
            images,
            title,
            caption,
            location,
            geohash,
            hashtags,
            tagged_pubkeys,
            content_warning,
            is_private: false,
            recipients: Vec::new(),
        })
    }

    /// Parse an unwrapped Close Friends NIP-68 (`kind 20`) rumor.
    ///
    /// Fail-closed: verifies `verified_sender == rumor.pubkey`, requires
    /// `["audience", "close-friends"]`, excludes stories (which belong in the
    /// Stories rail), and requires at least one valid AES-256-GCM encrypted image.
    pub fn parse_private(rumor: &UnsignedEvent, verified_sender: PublicKey) -> Option<Self> {
        if verified_sender != rumor.pubkey {
            return None;
        }
        if rumor.kind.as_u16() != KIND_PICTURE {
            return None;
        }
        if stories::is_story_tags(rumor.kind.as_u16(), &rumor.tags) {
            return None;
        }
        if !has_close_friends_audience(&rumor.tags) {
            return None;
        }

        let mut images = Vec::new();
        let mut seen_urls = HashSet::new();
        for tag in rumor.tags.iter().filter(|t| t.kind() == "imeta") {
            let Some(enc) = parse_encrypted_imeta_tag(tag) else {
                continue;
            };
            if !enc.mime.starts_with("image/") {
                continue;
            }
            if !seen_urls.insert(enc.url.clone()) {
                continue;
            }
            images.push(PhotoMedia {
                url: enc.url,
                mime: Some(enc.mime),
                alt: enc.alt,
                dim: enc.dim,
                blurhash: enc.blurhash,
                thumbhash: enc.thumbhash,
                sha256: enc.ciphertext_sha256,
                plain_sha256: enc.plaintext_sha256,
                size: enc.size,
                service: None,
                annotations: Vec::new(),
                fallbacks: enc.fallbacks,
                encryption: Some(enc.encryption),
                preview_url: enc.preview_url,
                preview_encryption: enc.preview_encryption,
            });
        }
        if images.is_empty() {
            return None;
        }

        let id = rumor
            .id
            .unwrap_or_else(|| rumor.compute_id())
            .to_hex();
        let author = rumor.pubkey.to_hex();
        let title = first_tag_value(&rumor.tags, "title")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let caption = rumor.content.trim().to_string();
        let location = first_tag_value(&rumor.tags, "location")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let geohash = extract_best_geohash(&rumor.tags);
        let hashtags = extract_hashtags_from_tags(&rumor.tags);
        let recipients = extract_pubkeys_from_tags(&rumor.tags, None);
        let content_warning = nip36::get_content_warning(&rumor.tags);

        Some(Self {
            id,
            author,
            created_at: rumor.created_at.as_secs(),
            event: None,
            tags: rumor.tags.as_slice().to_vec(),
            images,
            title,
            caption,
            location,
            geohash,
            hashtags,
            tagged_pubkeys: Vec::new(),
            content_warning,
            is_private: true,
            recipients,
        })
    }

    /// Primary image (always `Some` for any constructed `PhotoPost`).
    pub fn primary_image(&self) -> Option<&PhotoMedia> {
        self.images.first()
    }
}

fn is_webpage_host(url_str: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url_str) else {
        return true;
    };
    let Some(host) = parsed.host_str() else {
        return true;
    };
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    WEBPAGE_HOST_DENYLIST
        .iter()
        .any(|denied| host == *denied || host.ends_with(&format!(".{denied}")))
}

fn path_has_extension(url_str: &str, extensions: &[&str]) -> bool {
    let Ok(parsed) = url::Url::parse(url_str) else {
        return false;
    };
    let lower_path = parsed.path().to_ascii_lowercase();
    extensions.iter().any(|ext| lower_path.ends_with(ext))
}

fn is_valid_public_image_url(url_str: &str, mime: Option<&str>) -> bool {
    if !is_public_media_url(url_str) || is_webpage_host(url_str) {
        return false;
    }
    if let Some(m) = mime {
        let lower = m.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if lower.starts_with("video/") || lower.starts_with("audio/") || lower == "image/svg+xml" {
            return false;
        }
    }
    !path_has_extension(url_str, VIDEO_EXTENSIONS)
}

fn parse_public_imeta_images(tags: &[Tag]) -> Vec<PhotoMedia> {
    let mut out = Vec::new();
    let mut seen_urls = HashSet::new();

    for tag in tags.iter().filter(|t| t.kind() == "imeta") {
        let mut url: Option<String> = None;
        let mut mime: Option<String> = None;
        let mut alt: Option<String> = None;
        let mut dim: Option<(u32, u32)> = None;
        let mut blurhash: Option<String> = None;
        let mut thumbhash: Option<String> = None;
        let mut sha256: Option<String> = None;
        let mut plain_sha256: Option<String> = None;
        let mut size: Option<u64> = None;
        let mut service: Option<String> = None;
        let mut annotations: Vec<PhotoUserAnnotation> = Vec::new();
        let mut fallbacks: Vec<String> = Vec::new();
        let mut has_encryption = false;

        for (k, raw_v) in imeta_fields(tag) {
            let v = raw_v.trim();
            if v.is_empty() {
                continue;
            }
            match k {
                "url" => url = Some(v.to_string()),
                "m" => mime = Some(v.to_string()),
                "alt" => alt = Some(v.to_string()),
                "dim" => {
                    dim = parse_dimensions(v).and_then(|(w, h)| {
                        let w32 = u32::try_from(w).ok().filter(|&n| n > 0)?;
                        let h32 = u32::try_from(h).ok().filter(|&n| n > 0)?;
                        Some((w32, h32))
                    });
                }
                "blurhash" => blurhash = Some(v.to_string()),
                "thumbhash" => thumbhash = Some(v.to_string()),
                "x" => sha256 = Some(v.to_ascii_lowercase()),
                "ox" => plain_sha256 = Some(v.to_ascii_lowercase()),
                "size" => size = v.parse::<u64>().ok(),
                "service" => service = Some(v.to_string()),
                "annotate-user" => {
                    if annotations.len() < MAX_ANNOTATIONS_PER_IMAGE
                        && let Some(ann) = PhotoUserAnnotation::parse(v)
                        && !annotations.iter().any(|existing| {
                            existing.pubkey == ann.pubkey
                                && (existing.x - ann.x).abs() < 1e-6
                                && (existing.y - ann.y).abs() < 1e-6
                        })
                    {
                        annotations.push(ann);
                    }
                }
                "fallback" => {
                    if is_valid_public_image_url(v, mime.as_deref())
                        && !fallbacks.iter().any(|existing| existing == v)
                    {
                        fallbacks.push(v.to_string());
                    }
                }
                "encryption-algorithm" | "decryption-key" => {
                    has_encryption = true;
                }
                _ => {}
            }
        }

        // Public parser refuses encrypted imetas so half-leaked encrypted events never render raw ciphertext.
        if has_encryption {
            continue;
        }
        let Some(url) = url else {
            continue;
        };
        if !is_valid_public_image_url(&url, mime.as_deref()) {
            continue;
        }
        if !seen_urls.insert(url.clone()) {
            continue;
        }
        out.push(PhotoMedia {
            url,
            mime,
            alt,
            dim,
            blurhash,
            thumbhash,
            sha256,
            plain_sha256,
            size,
            service,
            annotations,
            fallbacks,
            encryption: None,
            preview_url: None,
            preview_encryption: None,
        });
    }
    out
}

fn parse_legacy_url_tag(tags: &[Tag]) -> Option<PhotoMedia> {
    let url = first_tag_value(tags, "url")?;
    let mime = first_tag_value(tags, "m");
    let explicit_image = mime
        .as_deref()
        .is_some_and(|m| m.to_ascii_lowercase().starts_with("image/"))
        || path_has_extension(&url, IMAGE_EXTENSIONS);
    if !explicit_image || !is_valid_public_image_url(&url, mime.as_deref()) {
        return None;
    }
    Some(PhotoMedia {
        url,
        mime,
        alt: first_tag_value(tags, "alt"),
        dim: first_tag_value(tags, "dim").and_then(|d| {
            parse_dimensions(&d).and_then(|(w, h)| {
                let w32 = u32::try_from(w).ok().filter(|&n| n > 0)?;
                let h32 = u32::try_from(h).ok().filter(|&n| n > 0)?;
                Some((w32, h32))
            })
        }),
        blurhash: first_tag_value(tags, "blurhash"),
        thumbhash: first_tag_value(tags, "thumbhash"),
        sha256: first_tag_value(tags, "x"),
        plain_sha256: first_tag_value(tags, "ox"),
        size: first_tag_value(tags, "size").and_then(|s| s.trim().parse::<u64>().ok()),
        service: first_tag_value(tags, "service")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        annotations: Vec::new(),
        fallbacks: Vec::new(),
        encryption: None,
        preview_url: None,
        preview_encryption: None,
    })
}

fn is_valid_geohash(s: &str) -> bool {
    const GEOHASH_ALPHABET: &[u8] = b"0123456789bcdefghjkmnpqrstuvwxyz";
    !s.is_empty() && s.len() <= 12 && s.bytes().all(|b| GEOHASH_ALPHABET.contains(&b))
}

/// Prefer the longest valid `g` tag (NIP-52 / NIP-68 geohash pyramid publishes
/// prefixes like `u`, `u0`, `u0m`, `u0m70`).
fn extract_best_geohash(tags: &[Tag]) -> Option<String> {
    all_tag_values(tags, "g")
        .into_iter()
        .chain(all_tag_values(tags, "geohash"))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_valid_geohash(s))
        .max_by_key(|s| s.len())
}

fn extract_hashtags_from_tags(tags: &[Tag]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in all_tag_values(tags, "t") {
        let clean = raw.trim().trim_start_matches('#').to_ascii_lowercase();
        if !clean.is_empty() && seen.insert(clean.clone()) {
            out.push(clean);
        }
    }
    out
}

fn extract_pubkeys_from_tags(tags: &[Tag], exclude: Option<&str>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in all_tag_values(tags, "p") {
        let Some(norm) = normalize_hex_pubkey(&raw) else {
            continue;
        };
        if exclude.is_some_and(|ex| ex == norm) {
            continue;
        }
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

/// Derive a NIP-68 `title` tag when the author leaves the optional title blank:
/// uses the first non-empty line of the caption truncated cleanly at
/// [`MAX_DERIVED_TITLE_CHARS`] characters, or `None` when both are empty.
pub fn derive_photo_title(explicit_title: &str, caption: &str) -> Option<String> {
    let explicit = explicit_title.trim();
    if !explicit.is_empty() {
        return Some(explicit.to_string());
    }
    let first_line = caption
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    if first_line.chars().count() <= MAX_DERIVED_TITLE_CHARS {
        return Some(first_line.to_string());
    }
    let truncated: String = first_line.chars().take(MAX_DERIVED_TITLE_CHARS).collect();
    let clean = match truncated.rfind(char::is_whitespace) {
        Some(idx) if idx > MAX_DERIVED_TITLE_CHARS / 2 => truncated[..idx].trim_end(),
        _ => truncated.trim_end(),
    };
    Some(format!("{clean}…"))
}

/// Clamp a photo's natural aspect ratio (`width / height`) to `[0.8, 1.91]`
/// (4:5 portrait through 1.91:1 landscape) for calm, consistent feed framing.
/// Falls back to `1.0` when dimensions are absent or zero.
pub fn clamped_aspect(dim: Option<(u32, u32)>) -> f64 {
    match dim {
        Some((w, h)) if w > 0 && h > 0 => {
            (f64::from(w) / f64::from(h)).clamp(MIN_FEED_ASPECT, MAX_FEED_ASPECT)
        }
        _ => 1.0,
    }
}

/// Compute a local civil day index (days since Unix epoch) using `tz_offset_secs`.
pub fn day_bucket_key(ts_secs: u64, tz_offset_secs: i32) -> i64 {
    let shifted = (ts_secs as i64).saturating_add(i64::from(tz_offset_secs));
    shifted.div_euclid(86_400)
}

/// Format a journal day chapter label relative to `now_secs` in the given local offset:
/// `"Today"`, `"Yesterday"`, `"Monday, Apr 14"` (same year), or `"Apr 14, 2025"` (older).
pub fn day_bucket_label(ts_secs: u64, now_secs: u64, tz_offset_secs: i32) -> String {
    let post_day = day_bucket_key(ts_secs, tz_offset_secs);
    let today = day_bucket_key(now_secs, tz_offset_secs);
    let delta = today - post_day;
    if delta == 0 {
        return "Today".to_string();
    }
    if delta == 1 {
        return "Yesterday".to_string();
    }
    let offset = FixedOffset::east_opt(tz_offset_secs)
        .unwrap_or_else(|| FixedOffset::east_opt(0).expect("UTC offset"));
    let Some(post_dt) = DateTime::from_timestamp(ts_secs as i64, 0).map(|d| d.with_timezone(&offset))
    else {
        return "Earlier".to_string();
    };
    let now_year = DateTime::from_timestamp(now_secs as i64, 0)
        .map(|d| d.with_timezone(&offset).year())
        .unwrap_or(post_dt.year());
    if post_dt.year() == now_year {
        post_dt.format("%A, %b %-d").to_string()
    } else {
        post_dt.format("%b %-d, %Y").to_string()
    }
}

/// Build prefix geohash tags (`len..=1` or at least `1..=len`) for NIP-52/68 `#g`
/// discovery, capping input precision to 6 chars (~1.2km) for privacy.
pub fn geohash_prefix_tags(raw_geohash: &str) -> Vec<Tag> {
    let clean: String = raw_geohash
        .trim()
        .to_ascii_lowercase()
        .chars()
        .take(6)
        .collect();
    if !is_valid_geohash(&clean) {
        return Vec::new();
    }
    (1..=clean.len())
        .map(|len| Tag::custom("g", [clean[..len].to_string()]))
        .collect()
}

/// Re-export close-friends helper so callers using `nip68` have one import surface.
pub use close_friends::KIND_STORY_VIEW_RECEIPT;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::close_friends::{
        build_close_friends_photo_rumor, build_close_friends_story_rumor, build_encrypted_imeta_tag,
        CloseFriendsPhotoRumorParams, CloseFriendsStoryRumorParams, EncryptedImetaBuild,
    };
    use crate::nips::nip17_media::encrypt_nip17_file;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::prelude::Keys;
    use nostr::types::Timestamp;

    fn sign_kind20(tags: Vec<Tag>, content: &str) -> Event {
        let keys = Keys::generate();
        EventBuilder::new(Kind::Custom(KIND_PICTURE), content)
            .tags(tags)
            .finalize(&keys)
            .expect("sign kind 20")
    }

    #[test]
    fn parses_valid_public_nip68_event_with_full_metadata() {
        let tagged_friend = Keys::generate().public_key().to_hex();
        let event = sign_kind20(
            vec![
                Tag::custom("title", ["Golden Hour"]),
                Tag::custom(
                    "imeta",
                    [
                        "url https://cdn.example/pic1.jpg",
                        "m image/jpeg",
                        "dim 1600x2000",
                        "blurhash LEHV6nWB2yk8pyo0adR*.7kCMdnj",
                        "thumbhash 1QcSHQRnh493V4dIh4eXh1h4kJUI",
                        "alt Mountain sunset",
                        "fallback https://mirror.example/pic1.jpg",
                    ],
                ),
                Tag::custom("location", ["Dolomites, Italy"]),
                Tag::custom("g", ["u2"]),
                Tag::custom("g", ["u21s3"]),
                Tag::hashtag("photography"),
                Tag::hashtag("Photography"), // deduped
                Tag::custom("p", [tagged_friend.clone()]),
                Tag::custom("content-warning", ["bright light"]),
            ],
            "Caught the last light over the ridge.",
        );

        let post = PhotoPost::parse_public(&event).expect("parses");
        assert!(!post.is_private);
        assert_eq!(post.title.as_deref(), Some("Golden Hour"));
        assert_eq!(post.caption, "Caught the last light over the ridge.");
        assert_eq!(post.images.len(), 1);
        assert_eq!(post.images[0].dim, Some((1600, 2000)));
        assert_eq!(
            post.images[0].fallbacks,
            vec!["https://mirror.example/pic1.jpg"]
        );
        assert_eq!(post.location.as_deref(), Some("Dolomites, Italy"));
        assert_eq!(post.geohash.as_deref(), Some("u21s3"));
        assert_eq!(post.hashtags, vec!["photography"]);
        assert_eq!(post.tagged_pubkeys, vec![tagged_friend]);
        assert_eq!(post.content_warning, Some(Some("bright light".to_string())));
    }

    #[test]
    fn public_parser_drops_stories_close_friends_videos_and_webpage_urls() {
        // Story is dropped
        let mut story_tags = stories::label_tags();
        story_tags.push(Tag::custom("imeta", ["url https://cdn.example/s.jpg"]));
        assert!(PhotoPost::parse_public(&sign_kind20(story_tags, "")).is_none());

        // Close Friends audience tag on public event is dropped fail-closed
        let cf_tags = vec![
            Tag::custom("audience", ["close-friends"]),
            Tag::custom("imeta", ["url https://cdn.example/c.jpg"]),
        ];
        assert!(PhotoPost::parse_public(&sign_kind20(cf_tags, "")).is_none());

        // Webpage host, video MIME, video extension, private IP, HTTP are all rejected
        let bad_imeta = sign_kind20(
            vec![
                Tag::custom("imeta", ["url https://youtube.com/watch?v=123"]),
                Tag::custom("imeta", ["url https://cdn.example/clip.mp4", "m video/mp4"]),
                Tag::custom("imeta", ["url https://127.0.0.1/a.jpg"]),
                Tag::custom("imeta", ["url http://cdn.example/a.jpg"]),
                Tag::custom("imeta", ["url https://cdn.example/a.svg", "m image/svg+xml"]),
            ],
            "invalid",
        );
        assert!(PhotoPost::parse_public(&bad_imeta).is_none());
    }

    #[test]
    fn private_parser_verifies_sender_and_excludes_stories() {
        let alice = Keys::generate().public_key();
        let bob = Keys::generate().public_key();
        let ts = Timestamp::from_secs(1_700_000_000);
        let enc = encrypt_nip17_file(b"secret photo").unwrap();
        let imeta = build_encrypted_imeta_tag(&EncryptedImetaBuild {
            url: "https://blossom.example/enc1",
            mime: "image/jpeg",
            encrypted: &enc,
            dim: Some((1080, 1350)),
            blurhash: Some("L00000"),
            thumbhash: None,
            alt: Some("Secret"),
            preview: None,
        });

        let photo_rumor = build_close_friends_photo_rumor(CloseFriendsPhotoRumorParams {
            author: alice,
            created_at: ts,
            caption: "Private dinner".to_string(),
            title: None,
            imeta_tags: vec![imeta.clone()],
            recipients: vec![bob],
            hashtags: vec![],
            location: Some("Home".to_string()),
            geohash: None,
            content_warning: None,
        });
        // Spoofed sender fails closed
        assert!(PhotoPost::parse_private(&photo_rumor, bob).is_none());
        // Verified sender parses cleanly
        let parsed = PhotoPost::parse_private(&photo_rumor, alice).expect("parses private photo");
        assert!(parsed.is_private);
        assert!(parsed.event.is_none());
        assert_eq!(parsed.images.len(), 1);
        assert!(parsed.images[0].encryption.is_some());
        // Peer `p` tags are intentionally omitted from Close Friends wire rumors.
        assert!(parsed.recipients.is_empty());

        // Private story rumor is rejected by PhotoPost::parse_private (goes to StoriesRail)
        let story_rumor = build_close_friends_story_rumor(CloseFriendsStoryRumorParams {
            author: alice,
            created_at: ts,
            expires_at: Timestamp::from_secs(1_700_086_400),
            is_video: false,
            caption: String::new(),
            imeta_tag: imeta,
            overlays: vec![],
            recipients: vec![bob],
            hashtags: vec![],
            content_warning: None,
        });
        assert!(PhotoPost::parse_private(&story_rumor, alice).is_none());
    }

    #[test]
    fn title_derivation_and_aspect_clamping_and_day_buckets() {
        assert_eq!(derive_photo_title("  Sunset  ", "ignored").as_deref(), Some("Sunset"));
        assert_eq!(derive_photo_title("", "\n  Morning espresso\nSecond line").as_deref(), Some("Morning espresso"));
        assert_eq!(derive_photo_title("", "   "), None);
        let long = "word ".repeat(30);
        let derived = derive_photo_title("", &long).unwrap();
        assert!(derived.ends_with('…'));
        assert!(derived.chars().count() <= MAX_DERIVED_TITLE_CHARS + 1);

        assert!((clamped_aspect(None) - 1.0).abs() < f64::EPSILON);
        assert!((clamped_aspect(Some((100, 1000))) - MIN_FEED_ASPECT).abs() < f64::EPSILON);
        assert!((clamped_aspect(Some((3000, 500))) - MAX_FEED_ASPECT).abs() < f64::EPSILON);
        assert!((clamped_aspect(Some((1080, 1350))) - 0.8).abs() < 1e-6);

        // 2026-04-14 12:00:00 UTC
        let now = 1_776_168_000u64;
        assert_eq!(day_bucket_label(now - 60, now, 0), "Today");
        assert_eq!(day_bucket_label(now - 86_400, now, 0), "Yesterday");
        assert_eq!(day_bucket_label(now - 3 * 86_400, now, 0), "Saturday, Apr 11");
        assert_eq!(day_bucket_label(now - 400 * 86_400, now, 0), "Mar 10, 2025");

        let g_tags = geohash_prefix_tags("u0m70bcd");
        assert_eq!(g_tags.len(), 6);
        assert_eq!(g_tags.last().and_then(|t| t.content()), Some("u0m70b"));
        assert!(geohash_prefix_tags("invalid_a").is_empty());
    }

    #[test]
    fn parses_and_emits_imeta_size_service_and_annotate_user() {
        let alice = Keys::generate().public_key().to_hex();
        let bob = Keys::generate().public_key().to_hex();
        let event = sign_kind20(
            vec![Tag::custom(
                "imeta",
                [
                    "url https://cdn.example/tagged.jpg".to_string(),
                    "m image/jpeg".to_string(),
                    "size 482910".to_string(),
                    "service blossom".to_string(),
                    format!("annotate-user {}:0.25:0.75", alice.to_ascii_uppercase()),
                    format!("annotate-user {bob}:0:1"),
                    // Invalid annotations must be ignored cleanly
                    format!("annotate-user {alice}:-0.1:0.5"),
                    format!("annotate-user {alice}:0.5:1.01"),
                    format!("annotate-user {alice}:NaN:0.5"),
                    "annotate-user not-a-pubkey:0.5:0.5".to_string(),
                    format!("annotate-user {alice}:0.5"),
                    format!("annotate-user {alice}:0.5:0.5:0.1"),
                ],
            )],
            "Tagged portrait",
        );

        let post = PhotoPost::parse_public(&event).expect("parses");
        let img = &post.images[0];
        assert_eq!(img.size, Some(482_910));
        assert_eq!(img.service.as_deref(), Some("blossom"));
        assert_eq!(img.annotations.len(), 2);
        assert_eq!(
            img.annotations[0],
            PhotoUserAnnotation {
                pubkey: alice.clone(),
                x: 0.25,
                y: 0.75,
            }
        );
        assert_eq!(
            img.annotations[1],
            PhotoUserAnnotation {
                pubkey: bob.clone(),
                x: 0.0,
                y: 1.0,
            }
        );

        // Round-trip via `to_imeta_tag` preserves size, service, and annotations.
        let round_trip_event = sign_kind20(vec![img.to_imeta_tag()], "round trip");
        let round_trip_post = PhotoPost::parse_public(&round_trip_event).expect("round-trips");
        let rt_img = &round_trip_post.images[0];
        assert_eq!(rt_img.size, Some(482_910));
        assert_eq!(rt_img.service.as_deref(), Some("blossom"));
        assert_eq!(rt_img.annotations, img.annotations);
    }
}
