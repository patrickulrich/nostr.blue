use crate::platform::http::http_client;
use crate::stores::media::blossom_payment;
use crate::stores::{auth_store, nostr_client};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as BASE64URL, Engine as _};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostr_blossom::prelude::*;
use nostr_sdk::prelude::{EventBuilder, Filter, FromBech32, Kind, PublicKey, Tag, Timestamp, Url};
use nostr::event::FinalizeEventAsync;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::time::Duration;
/// Default Blossom server
pub const DEFAULT_SERVER: &str = "https://blossom.primal.net";
/// Kind 10063 - User Blossom Server List (NIP-B7)
pub const KIND_USER_BLOSSOM_SERVERS: u16 = 10063;
/// Local storage key for blossom servers (persists across page reloads)
const BLOSSOM_SERVERS_STORAGE_KEY: &str = "nostr_blue_blossom_servers";
/// Save servers to local storage.
fn save_servers_to_storage(servers: &[String]) {
    if let Err(e) = crate::platform::storage::set(BLOSSOM_SERVERS_STORAGE_KEY, servers) {
        log::warn!("Failed to save blossom servers to local storage: {}", e);
    } else {
        log::debug!("Saved {} blossom servers to local storage", servers.len());
    }
}
/// Load servers from local storage.
pub fn load_servers_from_storage() -> Option<Vec<String>> {
    match crate::platform::storage::get::<Vec<String>>(BLOSSOM_SERVERS_STORAGE_KEY) {
        Ok(servers) if !servers.is_empty() => {
            log::info!(
                "Loaded {} blossom servers from local storage",
                servers.len()
            );
            Some(servers)
        }
        Ok(_) => None,
        Err(e) => {
            log::debug!("No blossom servers in local storage: {}", e);
            None
        }
    }
}
/// Global signal for the list of configured Blossom servers
/// Store for blossom servers with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct BlossomServersStore {
    pub data: Vec<String>,
}
pub static BLOSSOM_SERVERS: dioxus_stores::GlobalStore<BlossomServersStore> = Global::new(|| {
    BlossomServersStore {
        data: vec![DEFAULT_SERVER.to_string()],
    }
});
/// Track if servers have been loaded from Nostr
pub static SERVERS_LOADED: GlobalSignal<bool> = Signal::global(|| false);
/// Global signal for upload progress (0-100)
pub static UPLOAD_PROGRESS: GlobalSignal<Option<f32>> = Signal::global(|| None);
/// Generation counter for upload progress to prevent stale clears
pub static UPLOAD_PROGRESS_GEN: GlobalSignal<u32> = Signal::global(|| 0);

fn next_upload_gen() -> u32 {
    UPLOAD_PROGRESS_GEN.with_mut(|g| {
        *g = g.wrapping_add(1);
        *g
    })
}

fn clear_progress_if_gen_matches(generation: u32) {
    if *UPLOAD_PROGRESS_GEN.read() == generation {
        *UPLOAD_PROGRESS.write() = None;
    }
}

fn set_progress_if_gen_matches(generation: u32, value: Option<f32>) {
    if *UPLOAD_PROGRESS_GEN.read() == generation {
        *UPLOAD_PROGRESS.write() = value;
    }
}

struct UploadProgressGuard {
    generation: u32,
    clear_on_drop: bool,
}

impl UploadProgressGuard {
    fn new(generation: u32) -> Self {
        Self {
            generation,
            clear_on_drop: true,
        }
    }

    fn disarm(&mut self) {
        self.clear_on_drop = false;
    }
}

impl Drop for UploadProgressGuard {
    fn drop(&mut self) {
        if self.clear_on_drop {
            clear_progress_if_gen_matches(self.generation);
        }
    }
}
/// Represents a media item stored on Blossom servers (BUD-01/BUD-02 compatible)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    /// SHA-256 hash of the file (unique identifier)
    pub sha256: String,
    /// MIME type (e.g., "image/png", "video/mp4")
    pub mime_type: String,
    /// Primary URL where file is hosted
    pub url: String,
    /// File size in bytes
    pub size: u64,
    /// Upload timestamp (Unix epoch seconds)
    pub uploaded: u64,
    /// List of mirror URLs where file is also available
    #[serde(default)]
    pub mirrors: Vec<String>,
}
/// Media type filter for tab display
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum MediaFilter {
    #[default]
    All,
    Images,
    Videos,
    Audio,
    Files,
}
impl MediaFilter {
    pub fn matches(&self, mime_type: &str) -> bool {
        match self {
            MediaFilter::All => true,
            MediaFilter::Images => mime_type.starts_with("image/"),
            MediaFilter::Videos => mime_type.starts_with("video/"),
            MediaFilter::Audio => mime_type.starts_with("audio/"),
            MediaFilter::Files => {
                !mime_type.starts_with("image/")
                    && !mime_type.starts_with("video/")
                    && !mime_type.starts_with("audio/")
            }
        }
    }
}
/// Blossom page tab selection
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BlossomTab {
    #[default]
    Images,
    Videos,
    Audio,
    Files,
    Servers,
}
impl BlossomTab {
    pub fn label(&self) -> &'static str {
        match self {
            BlossomTab::Images => "Images",
            BlossomTab::Videos => "Videos",
            BlossomTab::Audio => "Audio",
            BlossomTab::Files => "Files",
            BlossomTab::Servers => "Servers",
        }
    }
}
/// Global signal for media items fetched from servers
pub static MEDIA_ITEMS: GlobalSignal<Vec<MediaItem>> = Signal::global(Vec::new);
/// Global signal for media loading state
pub static MEDIA_LOADING: GlobalSignal<bool> = Signal::global(|| false);
/// Global signal for media error state
pub static MEDIA_ERROR: GlobalSignal<Option<String>> = Signal::global(|| None);
/// Last time files were fetched (Unix timestamp)
pub static LAST_FETCH_TIME: GlobalSignal<u64> = Signal::global(|| 0);
/// Zero-config BUD-05 server-side media optimization (`PUT /media`) for
/// media types the client cannot compress itself (webp/avif/gif, video).
/// Falls back to `/upload` on any failure, so this is safe to leave on.
pub static MEDIA_OPTIMIZATION_ENABLED: GlobalSignal<bool> = Signal::global(|| true);
/// Kind 24242 - Blossom Authorization Event
pub const KIND_BLOSSOM_AUTH: u16 = 24242;
/// Extract origin tuple (scheme, host, port) from URL string for comparison
/// Returns None if URL is invalid, cannot be parsed, or has no host
fn get_url_origin(url_str: &str) -> Option<(String, String, Option<u16>)> {
    url::Url::parse(url_str).ok().and_then(|u| {
        u.host_str().map(|host| {
            (
                u.scheme().to_string(),
                host.to_string(),
                u.port_or_known_default(),
            )
        })
    })
}
/// Validate SHA256 hash format (64 hex characters per BUD-01 spec)
/// Pattern matches nostr-sdk's validation approach: check length then hex chars
fn is_valid_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())
}
/// Add a custom Blossom server
pub fn add_server(url: String) -> Result<String, String> {
    let normalized = crate::utils::validation::validate_blossom_server_url(&url)?;
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut servers = data.write();
    if !servers.contains(&normalized) {
        servers.push(normalized.clone());
        save_servers_to_storage(&servers);
    }
    Ok(normalized)
}
/// Remove a Blossom server
pub fn remove_server(url: &str) {
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut servers = data.write();
    servers.retain(|s| s != url);
    if servers.is_empty() {
        servers.push(DEFAULT_SERVER.to_string());
    }
    save_servers_to_storage(&servers);
}
/// Get the first server from the list (primary upload target)
pub fn get_primary_server() -> String {
    let server = BLOSSOM_SERVERS
        .resolve()
        .data()
        .read()
        .first()
        .cloned()
        .unwrap_or(DEFAULT_SERVER.to_string());
    log::debug!("get_primary_server returning: {}", server);
    server
}
/// Get all configured Blossom servers
pub fn get_servers() -> Vec<String> {
    BLOSSOM_SERVERS.resolve().data().read().clone()
}
/// Set a server as preferred (moves to first position in list)
/// Changes are persisted to local storage immediately, and to Nostr via `publish_user_servers()`
pub fn set_as_preferred(url: &str) {
    log::info!("set_as_preferred called with: {}", url);
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut servers = data.write();
    log::info!("Current servers before reorder: {:?}", *servers);
    if let Some(pos) = servers.iter().position(|s| s == url) {
        log::info!("Found server at position {}, moving to first", pos);
        let server = servers.remove(pos);
        servers.insert(0, server);
        log::info!("Servers after reorder: {:?}", *servers);
        save_servers_to_storage(&servers);
    } else {
        log::warn!("Server not found in list: {}", url);
        log::warn!("Available servers: {:?}", *servers);
    }
}
/// True only for formats the `image` crate can decode AND re-encode given the
/// current Cargo features (png + jpeg). webp/avif/gif/heic/video/other -> false.
/// Used both internally (to gate compression) and by the UI (to show/hide the
/// quality slider).
pub fn is_image_compressible(content_type: &str) -> bool {
    let ct = content_type.to_lowercase();
    ct.contains("png") || ct.contains("jpeg") || ct.contains("jpg")
}

/// Which leg of the BUD upload pipeline produced the final descriptor.
/// Only `Dedupe`/`Upload` are guaranteed bit-exact with the local bytes;
/// `Media` (BUD-05) means the server MAY have transformed them, so locally
/// sniffed metadata (dimensions) must not be published for that path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadPath {
    /// BUD-01 `HEAD /<sha256>` dedupe hit — no upload happened; the
    /// descriptor is synthesized from the local bytes.
    Dedupe,
    /// BUD-02 `PUT /upload` — the server stored the bytes unmodified
    /// (descriptor hash is validated against the local hash).
    Upload,
    /// BUD-05 `PUT /media` — the server was allowed to optimize/transform;
    /// the descriptor describes the *stored* bytes, which may differ.
    Media,
}

/// Upload result carrying the metadata needed for NIP-92 `imeta` attachment
/// tags: server-verified hash/size/mime from the BUD-02 blob descriptor,
/// optional pixel dimensions sniffed from the final bytes, any
/// server-provided BUD-08 `nip94` fields, and the pipeline leg that
/// produced it (see [`UploadPath`]).
#[derive(Clone, Debug, PartialEq)]
pub struct UploadedMediaMeta {
    /// Primary URL where the blob is hosted.
    pub url: String,
    /// SHA-256 of the uploaded bytes (post-compression / post-optimization).
    pub sha256: String,
    /// Blob size in bytes as stored by the server.
    pub size: u64,
    pub mime_type: String,
    /// Pixel (width, height) when the bytes are a decodable image format.
    pub dim: Option<(u32, u32)>,
    /// BlurHash placeholder computed locally from the uploaded image.
    pub blurhash: Option<String>,
    /// Compact base64 ThumbHash placeholder computed locally from the uploaded image.
    pub thumbhash: Option<String>,
    /// SHA-256 of the original pre-transform file (`ox` tag per NIP-94/96).
    pub original_sha256: Option<String>,
    /// Server-provided BUD-08 `nip94` descriptor fields, if any.
    pub nip94: Vec<Vec<String>>,
    /// Pipeline leg that produced the descriptor (bit-exactness signal).
    pub path: UploadPath,
}

impl From<UploadedMediaMeta> for crate::stores::media::imeta::ImetaAttachment {
    fn from(meta: UploadedMediaMeta) -> Self {
        Self {
            url: meta.url,
            mime_type: Some(meta.mime_type),
            sha256: Some(meta.sha256),
            original_sha256: meta.original_sha256,
            size: Some(meta.size),
            dim: meta.dim,
            blurhash: meta.blurhash,
            thumbhash: meta.thumbhash,
            alt: None,
            nip94: meta
                .nip94
                .into_iter()
                .filter_map(|kv| match kv.as_slice() {
                    [k, v, ..] => Some((k.clone(), v.clone())),
                    _ => None,
                })
                .collect(),
        }
    }
}

/// Header-only pixel-dimension sniff for the formats enabled on the `image`
/// crate (PNG/JPEG). Non-images and undecodable formats return `None`.
fn sniff_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    use std::io::Cursor;
    image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// Compute `(dim, blurhash, thumbhash)` from a single already-decoded image
/// (`A8`). ThumbHash runs on a ≤64×64 thumbnail and BlurHash downsamples that
/// thumbnail to ≤32×32 so full-resolution pixels are never decoded twice.
fn compute_placeholders_from_image(
    img: &image::DynamicImage,
) -> ((u32, u32), Option<String>, Option<String>) {
    let dim = (img.width(), img.height());
    let thumb64_dyn = img.thumbnail(64, 64);
    let thumb64 = thumb64_dyn.to_rgba8();
    let (w64, h64) = thumb64.dimensions();
    let thumbhash = nostrblue_protocol::media_placeholder::encode_thumbhash_base64(
        w64 as usize,
        h64 as usize,
        thumb64.as_raw(),
    );
    let thumb32 = thumb64_dyn.thumbnail(32, 32).to_rgba8();
    let (w32, h32) = thumb32.dimensions();
    let blurhash =
        nostrblue_protocol::media_placeholder::encode_blurhash(thumb32.as_raw(), w32, h32, 4, 3);
    (dim, blurhash, thumbhash)
}

/// Extract `(dim, blurhash, thumbhash)` metadata from plaintext bytes in a
/// single decode pass before client-side encryption or file upload. Returns
/// `(None, None, None)` for non-images or undecodable formats.
pub fn extract_image_placeholder_meta(
    data: &[u8],
    mime_type: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    if !mime_type.to_ascii_lowercase().starts_with("image/") {
        return (None, None, None);
    }
    if let Ok(img) = image::load_from_memory(data) {
        let ((w, h), blurhash, thumbhash) = compute_placeholders_from_image(&img);
        return (Some(format!("{w}x{h}")), blurhash, thumbhash);
    }
    let dim = sniff_dimensions(data).map(|(w, h)| format!("{w}x{h}"));
    (dim, None, None)
}

/// Read EXIF orientation metadata from JPEG/PNG headers without decoding pixels.
fn read_exif_orientation(data: &[u8]) -> image::metadata::Orientation {
    use image::ImageDecoder;
    image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_decoder().ok())
        .and_then(|mut dec| dec.orientation().ok())
        .unwrap_or(image::metadata::Orientation::NoTransforms)
}

/// Canonical file extension for the MIME types nostr.blue uploads, used when
/// synthesizing BUD-02 dedupe URLs (`{sha256}.{ext}`). BUD-02 says the URL
/// SHOULD carry the file extension; nostr.blue's own image detection
/// (`is_image_url`-style checks) is extension-based, so an extension-less
/// URL would render as a plain link instead of joining a gallery. Unknown
/// types get no extension (`{sha256}`), matching common server conventions.
fn extension_for_mime(mime: &str) -> Option<&'static str> {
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
        "audio/mpeg" => Some("mp3"),
        "audio/mp4" => Some("m4a"),
        "audio/wav" | "audio/x-wav" => Some("wav"),
        "audio/ogg" | "application/ogg" => Some("ogg"),
        "audio/flac" => Some("flac"),
        "audio/opus" => Some("opus"),
        "audio/aac" => Some("aac"),
        "application/pdf" => Some("pdf"),
        _ => None,
    }
}

/// Parse a `dim` (`"WxH"`) field out of server-provided BUD-08 `nip94`
/// tags — the only trustworthy dimension source on the `UploadPath::Media`
/// leg, where the server transformed the bytes and local sniffing would
/// describe bytes that no longer exist.
pub fn dim_from_nip94(nip94: &[Vec<String>]) -> Option<(u32, u32)> {
    let field = nip94
        .iter()
        .find(|tag| tag.first().map(String::as_str) == Some("dim"))?;
    let value = field.get(1)?;
    let (width, height) = value.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

/// Upload an image to Blossom with optional compression.
///
/// Compression is only applied for formats the `image` crate can decode and
/// re-encode (PNG/JPEG) when `quality < 100`. Any other image format (webp,
/// avif, gif, heic) is uploaded untouched so the bytes match the declared MIME
/// type. For non-image files (video, audio, documents) prefer `upload_file()`.
///
/// # Arguments
/// * `data` - Raw image bytes
/// * `content_type` - MIME type (e.g., "image/png", "image/jpeg")
/// * `quality` - Compression quality (0-100). 100 = original, no compression.
///   Ignored for formats that are not PNG/JPEG.
/// * `server_url` - Optional server URL to upload to (uses primary server if None)
///
/// # Returns
/// URL of the uploaded image
pub async fn upload_image(
    data: Vec<u8>,
    content_type: String,
    quality: u8,
    server_url: Option<String>,
) -> Result<String, String> {
    upload_image_with_meta(data, content_type, quality, server_url)
        .await
        .map(|meta| meta.url)
}

/// [`upload_image`] variant that returns the full [`UploadedMediaMeta`] for
/// NIP-92 `imeta` attachment tags (see `stores::media::imeta`).
pub async fn upload_image_with_meta(
    data: Vec<u8>,
    content_type: String,
    quality: u8,
    server_url: Option<String>,
) -> Result<UploadedMediaMeta, String> {
    let generation = next_upload_gen();
    let mut progress_guard = UploadProgressGuard::new(generation);
    log::info!("Uploading image: {} bytes, type: {}", data.len(), content_type);
    set_progress_if_gen_matches(generation, Some(0.0));
    if nostr_client::get_signer().is_none() {
        return Err("Not authenticated. Please sign in to upload media.".to_string());
    }
    // Compute `ox` (original file SHA-256) and run EXIF orientation /
    // compression / lossless metadata stripping + dimension & BlurHash
    // extraction. On native targets this CPU-heavy work runs on Tokio's
    // blocking pool so the UI and async relay tasks never stall.
    set_progress_if_gen_matches(generation, Some(25.0));
    let prepared = prepare_image_for_upload(data, content_type.clone(), quality).await?;
    let PreparedImageUpload {
        final_data,
        content_type: final_content_type,
        original_sha256,
        dim,
        blurhash,
        thumbhash,
    } = prepared;
    log::info!(
        "Final image size: {} bytes ({})",
        final_data.len(),
        final_content_type
    );
    set_progress_if_gen_matches(generation, Some(50.0));
    let mut result = upload_blob_with_auth(
        final_data,
        final_content_type,
        "Upload image via nostr.blue".to_string(),
        50.0,
        server_url,
        generation,
        true,
    )
    .await;
    if let Ok(meta) = result.as_mut() {
        // Locally sniffed dimensions only describe the local bytes, which
        // the BUD-05 `/media` leg is allowed to transform. Keep the
        // server-provided `nip94` dim for that path (the imeta builder
        // falls back to it when `dim` is None).
        if meta.path != UploadPath::Media {
            meta.dim = dim;
        }
        meta.blurhash = blurhash;
        meta.thumbhash = thumbhash;
        meta.original_sha256 = original_sha256;
        progress_guard.disarm();
    }
    result
}

/// Maximum long-edge dimension when `quality < 100` (`quality == 100` keeps full
/// original resolution).
const MAX_COMPRESSED_EDGE_PX: u32 = 2_048;

struct PreparedImageUpload {
    final_data: Vec<u8>,
    content_type: String,
    original_sha256: Option<String>,
    dim: Option<(u32, u32)>,
    blurhash: Option<String>,
    thumbhash: Option<String>,
}

fn prepare_image_for_upload_sync(
    data: Vec<u8>,
    content_type: String,
    quality: u8,
) -> Result<PreparedImageUpload, String> {
    let original_sha256 = Some(hex::encode(Sha256::digest(&data)));
    if is_image_compressible(&content_type) {
        let orientation = read_exif_orientation(&data);
        let needs_reencode =
            quality < 100 || orientation != image::metadata::Orientation::NoTransforms;
        if needs_reencode {
            let effective_quality = if quality >= 100 { 95 } else { quality };
            log::info!(
                "Single-decode orient & encode image at {}% quality (stripping EXIF)",
                effective_quality
            );
            let mut img = image::load_from_memory(&data)
                .map_err(|e| format!("Failed to load image: {}", e))?;
            if orientation != image::metadata::Orientation::NoTransforms {
                img.apply_orientation(orientation);
            }
            if quality < 100
                && (img.width() > MAX_COMPRESSED_EDGE_PX || img.height() > MAX_COMPRESSED_EDGE_PX)
            {
                img = img.resize(
                    MAX_COMPRESSED_EDGE_PX,
                    MAX_COMPRESSED_EDGE_PX,
                    image::imageops::FilterType::Triangle,
                );
            }
            let (dim, blurhash, thumbhash) = compute_placeholders_from_image(&img);
            let is_png = content_type.to_ascii_lowercase().contains("png");
            let keep_png = is_png && (img.color().has_alpha() || quality >= 100);
            let mut encoded = Vec::new();
            let mut cursor = Cursor::new(&mut encoded);
            let final_content_type = if keep_png {
                let encoder = image::codecs::png::PngEncoder::new_with_quality(
                    &mut cursor,
                    image::codecs::png::CompressionType::Best,
                    image::codecs::png::FilterType::Adaptive,
                );
                img.write_with_encoder(encoder)
                    .map_err(|e| format!("PNG encoding failed: {}", e))?;
                "image/png".to_string()
            } else {
                let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                    &mut cursor,
                    effective_quality,
                );
                img.to_rgb8()
                    .write_with_encoder(encoder)
                    .map_err(|e| format!("JPEG encoding failed: {}", e))?;
                "image/jpeg".to_string()
            };
            return Ok(PreparedImageUpload {
                final_data: encoded,
                content_type: final_content_type,
                original_sha256,
                dim: Some(dim),
                blurhash,
                thumbhash,
            });
        }
        // Quality == 100 with identity EXIF: strip metadata losslessly and
        // decode ONCE for dim + blurhash + thumbhash.
        log::info!(
            "Losslessly stripping metadata for {} at quality {}",
            content_type,
            quality
        );
        let final_data = nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
        let (dim, blurhash, thumbhash) = match image::load_from_memory(&final_data) {
            Ok(img) => {
                let (d, bh, th) = compute_placeholders_from_image(&img);
                (Some(d), bh, th)
            }
            Err(_) => (sniff_dimensions(&final_data), None, None),
        };
        return Ok(PreparedImageUpload {
            final_data,
            content_type,
            original_sha256,
            dim,
            blurhash,
            thumbhash,
        });
    }

    log::info!(
        "Losslessly stripping metadata for {} at quality {}",
        content_type,
        quality
    );
    let final_data = nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
    let dim = sniff_dimensions(&final_data);
    Ok(PreparedImageUpload {
        final_data,
        content_type,
        original_sha256,
        dim,
        blurhash: None,
        thumbhash: None,
    })
}

async fn prepare_image_for_upload(
    data: Vec<u8>,
    content_type: String,
    quality: u8,
) -> Result<PreparedImageUpload, String> {
    #[cfg(feature = "native")]
    {
        tokio::task::spawn_blocking(move || {
            prepare_image_for_upload_sync(data, content_type, quality)
        })
        .await
        .map_err(|e| format!("Image preparation task failed: {e}"))?
    }
    #[cfg(not(feature = "native"))]
    {
        prepare_image_for_upload_sync(data, content_type, quality)
    }
}

/// Errors that indicate an explicit user/signer abort where falling back to
/// secondary Blossom servers would violate user intent.
fn is_user_or_auth_abort(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("upload cancelled")
        || lower.contains("user rejected")
        || lower.contains("user denied")
        || lower.contains("signer rejected")
}

/// Best-effort BUD-04 background auto-mirroring to up to 2 backup servers from
/// the user's BUD-03 server list (`BLOSSOM_SERVERS`). Only runs for local
/// signers so remote NIP-07/NIP-46/NIP-55 users never receive extra signing
/// prompts after an upload completes.
fn spawn_auto_mirror_to_backups(
    sha256: String,
    source_url: String,
    backup_servers: Vec<String>,
) {
    if backup_servers.is_empty()
        || !crate::stores::settings_store::SETTINGS.peek().blossom_auto_mirror
        || !crate::stores::signer::is_active_signer_local()
    {
        return;
    }
    let session_gen = auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("blossom_auto_mirror", async move {
        for backup in backup_servers.into_iter().take(2) {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let Ok(validated) = crate::utils::validation::validate_blossom_server_url(&backup)
            else {
                continue;
            };
            let trimmed = validated.trim_end_matches('/');
            let auth_header = match get_auth_header(
                "upload",
                Some(&sha256),
                "Mirror file via nostr.blue",
                Some(trimmed),
            )
            .await
            {
                Ok(h) => h,
                Err(e) => {
                    log::debug!("Auto-mirror auth skipped for {trimmed}: {e}");
                    continue;
                }
            };
            if !auth_store::session_current(session_gen) {
                return;
            }
            let mirror_url = format!("{trimmed}/mirror");
            match mirror_to_server(&mirror_url, &source_url, &auth_header, &sha256).await {
                Ok(mirrored_url) => {
                    log::info!("Auto-mirrored {} to {}", sha256, mirrored_url);
                }
                Err(e) => {
                    log::debug!("Auto-mirror to {} failed (best-effort): {}", trimmed, e);
                }
            }
        }
    });
}
/// Internal helper to upload a blob with authentication.
///
/// Runs the full BUD pipeline (see `upload_pipeline`): BUD-01 `HEAD` dedupe
/// skip, zero-config BUD-05 `/media` optimization for media types the image
/// crate cannot compress, BUD-06 preflight fail-fast with `X-Reason`, and
/// BUD-07 payment handling (402 → global payment modal → retry with proof).
///
/// # Arguments
/// * `data` - Raw blob bytes
/// * `content_type` - MIME type
/// * `auth_content` - Authorization message content
/// * `start_progress` - Progress value to set at upload start (after any pre-processing)
/// * `server_url` - Optional server URL to upload to (uses primary server if None)
///
/// # Returns
/// The uploaded blob's [`UploadedMediaMeta`] (URL + descriptor metadata).
async fn upload_blob_with_auth(
    data: Vec<u8>,
    content_type: String,
    auth_content: String,
    start_progress: f32,
    server_url: Option<String>,
    generation: u32,
    allow_auto_mirror: bool,
) -> Result<UploadedMediaMeta, String> {
    let mut progress_guard = UploadProgressGuard::new(generation);
    let signer =
        nostr_client::get_signer().ok_or("Not authenticated. Please sign in to upload.")?;
    set_progress_if_gen_matches(generation, Some(start_progress));
    let explicit_server = server_url.is_some();
    let candidate_servers: Vec<String> = match server_url {
        Some(explicit) => vec![explicit],
        None => {
            let mut list = vec![get_primary_server()];
            for s in get_servers() {
                if !list.iter().any(|existing| existing.eq_ignore_ascii_case(&s)) {
                    list.push(s);
                }
            }
            list
        }
    };
    let shared_data: bytes::Bytes = data.into();
    let adapter = BlossomSignerAdapter(signer.as_nostr_signer());
    let auth_options = BlossomAuthorizationOptions {
        content: Some(auth_content),
        expiration: None,
        ..Default::default()
    };

    let mut last_err = "No valid Blossom server configured".to_string();
    let mut succeeded: Option<(nostr_blossom::bud02::BlobDescriptor, UploadPath)> = None;
    for (idx, candidate) in candidate_servers.iter().enumerate() {
        let validated = match crate::utils::validation::validate_blossom_server_url(candidate) {
            Ok(v) => v,
            Err(e) => {
                last_err = format!("Unsafe Blossom server URL: {}", e);
                if explicit_server {
                    return Err(last_err);
                }
                continue;
            }
        };
        let url = match Url::parse(&validated) {
            Ok(u) => u,
            Err(e) => {
                last_err = format!("Invalid server URL: {}", e);
                if explicit_server {
                    return Err(last_err);
                }
                continue;
            }
        };
        log::info!(
            "Uploading {} bytes to {} (BUD pipeline, server {}/{})",
            shared_data.len(),
            validated,
            idx + 1,
            candidate_servers.len()
        );
        set_progress_if_gen_matches(generation, Some(start_progress + 25.0));
        match upload_pipeline(
            &adapter,
            shared_data.clone(),
            Some(content_type.clone()),
            auth_options.clone(),
            &url,
        )
        .await
        {
            Ok(res) => {
                succeeded = Some(res);
                break;
            }
            Err(e) => {
                last_err = format!("Upload failed: {e}");
                if explicit_server || is_user_or_auth_abort(&e) {
                    return Err(last_err);
                }
                log::warn!(
                    "Blossom upload to {} failed ({}); trying next configured server",
                    validated,
                    e
                );
            }
        }
    }
    let (descriptor, path) = succeeded.ok_or(last_err)?;
    set_progress_if_gen_matches(generation, Some(100.0));
    log::info!("Upload successful: {} (path: {path:?})", descriptor.url);
    progress_guard.disarm();
    spawn(async move {
        crate::platform::timer::sleep_ms(1000).await;
        // Only clear if generation hasn't changed (no new upload started)
        clear_progress_if_gen_matches(generation);
    });

    if allow_auto_mirror && !explicit_server && candidate_servers.len() > 1 {
        let primary_origin = get_url_origin(descriptor.url.as_str());
        let backups: Vec<String> = get_servers()
            .into_iter()
            .filter(|s| get_url_origin(s) != primary_origin)
            .collect();
        spawn_auto_mirror_to_backups(
            descriptor.sha256.to_string(),
            descriptor.url.to_string(),
            backups,
        );
    }

    Ok(UploadedMediaMeta {
        url: descriptor.url.to_string(),
        sha256: descriptor.sha256.to_string(),
        size: descriptor.size,
        mime_type: descriptor.mime_type,
        dim: None,
        blurhash: None,
        thumbhash: None,
        original_sha256: None,
        nip94: descriptor
            .nip94
            .unwrap_or_default()
            .into_iter()
            .map(|tag| {
                tag.as_slice()
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<String>>()
            })
            .collect(),
        path,
    })
}

/// Adapter that lets the vendored nostr-blossom client (generic over nostr's
/// async signer traits) drive the unified `BlueSigner` — one code path for
/// every SignerType backend instead of per-backend match arms.
struct BlossomSignerAdapter(std::sync::Arc<dyn crate::stores::signer::BlueSigner>);

impl std::fmt::Debug for BlossomSignerAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BlossomSignerAdapter")
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct BlossomAdapterError(String);

impl nostr::key::AsyncGetPublicKey for BlossomSignerAdapter {
    type Error = BlossomAdapterError;
    fn get_public_key_async(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<PublicKey, Self::Error>> + Send + '_>,
    > {
        Box::pin(async move { self.0.get_public_key().await.map_err(BlossomAdapterError) })
    }
}

impl nostr::event::AsyncSignEvent for BlossomSignerAdapter {
    type Error = BlossomAdapterError;
    fn sign_event_async(
        &self,
        unsigned: nostr::event::UnsignedEvent,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<nostr::event::Event, Self::Error>> + Send + '_>,
    > {
        Box::pin(async move { self.0.sign_event(unsigned).await.map_err(BlossomAdapterError) })
    }
}

/// Whether the blob should go to the BUD-05 `/media` optimization endpoint
/// first (zero-config): media types the `image` crate cannot re-encode
/// (webp/avif/gif/heic) plus all video. PNG/JPEG keep the deterministic
/// client-side compression path; documents are bit-exact `/upload` uploads.
fn media_eligible(content_type: &str) -> bool {
    let ct = content_type.to_lowercase();
    (ct.starts_with("image/") && !is_image_compressible(&ct)) || ct.starts_with("video/")
}

/// Definitive preflight rejections worth failing fast on (the opaque crate
/// error only exposes the status through its formatted message).
fn is_definitive_rejection(message: &str) -> bool {
    [" 400 ", " 411 ", " 413 ", " 415 "]
        .iter()
        .any(|code| message.contains(code))
}

/// Surface a BUD-07 challenge through the global payment modal and wait for
/// the user's proof. `Ok(None)` = cancelled/timeout; `Err` = pay-loop.
async fn payment_flow(
    server: &Url,
    sha256: &bitcoin_hashes_1::sha256::Hash,
    requests: Vec<BlossomPaymentRequest>,
) -> Result<Option<BlossomPaymentProof>, String> {
    let origin = format!(
        "{}://{}",
        server.scheme(),
        server.host_str().unwrap_or_default()
    );
    let prompt = crate::stores::media::blossom_payment::PaymentPrompt {
        server: origin.clone(),
        sha256: sha256.to_string(),
        requests,
        reason: None,
    };
    if !crate::stores::media::blossom_payment::prompt_for_payment(prompt) {
        return Err("server re-requested payment after a proof (pay-loop refused)".to_string());
    }
    Ok(crate::stores::media::blossom_payment::wait_for_proof(&origin, &sha256.to_string()).await)
}

/// The BUD upload pipeline:
///
/// 1. **BUD-01 dedupe** — `HEAD /<sha256>`: skip the upload entirely when
///    the server already has the blob *and* its reported Content-Length
///    matches the bytes we are holding (a bare 200 is not proof — SPA
///    fallback origins answer 200 to every HEAD and used to cancel uploads
///    silently).
/// 2. **BUD-05 media** (opt-in by content type, on by default) — `PUT
///    /media` server-side optimization, falling back to `/upload` on any
///    failure (endpoint not implemented, transform rejected, …).
/// 3. **BUD-06 preflight** — `HEAD /upload` fail-fast on definitive 4xx
///    rejections (the error carries the server's `X-Reason`).
/// 4. **BUD-07** — 402 anywhere surfaces the payment modal; the operation
///    waits for the proof and retries with it attached.
///
/// Ownership flow (R3 review): the vendored API takes `bytes::Bytes`
/// (refcount-shared), so the whole /media -> /upload -> 402-retry chain
/// holds ONE byte buffer:
/// - `data` is converted from the caller's `Vec<u8>` exactly once at the
///   top (zero-copy); every attempt below passes `data.clone()`, a
///   refcount bump — no byte copy per attempt.
/// - Peak resident copies on wasm: the shared `Bytes` + the single JS
///   `Uint8Array` reqwest materializes at dispatch (2 total, was 3 with
///   the per-attempt `Vec` clones). Native: the shared `Bytes` only
///   (`Body::from(Bytes)` is zero-copy; was 2).
/// - The dedupe leg uploads nothing — zero extra copies.
///
/// Returns the descriptor plus the [`UploadPath`] leg that produced it, so
/// callers can tell bit-exact results (Dedupe/Upload) from a server-side
/// transform (Media).
async fn upload_pipeline<T>(
    signer: &T,
    data: bytes::Bytes,
    content_type: Option<String>,
    auth_options: BlossomAuthorizationOptions,
    server: &Url,
) -> Result<(nostr_blossom::bud02::BlobDescriptor, UploadPath), String>
where
    T: nostr::key::AsyncGetPublicKey + nostr::event::AsyncSignEvent,
{
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(server.clone(), http);
    let sha256 = bitcoin_hashes_1::sha256::Hash::hash(&data);
    let size = data.len() as u64;
    let ct = content_type.clone();

    // 1. Owned BUD-01 dedupe: only skip PUT /upload when this user already owns
    //    `sha256` on this exact server (recorded in their own `/list` cache) AND
    //    `HEAD /<sha256>` confirms matching Content-Length. Skipping on an
    //    anonymous HEAD hit alone would leave the blob unowned by the uploader
    //    (vulnerable to deletion when the original uploader removes it).
    let sha_hex = sha256.to_string();
    let server_prefix = server.as_str().trim_end_matches('/');
    let already_owned_on_server = MEDIA_ITEMS.peek().iter().any(|item| {
        item.sha256.eq_ignore_ascii_case(&sha_hex)
            && item.url.trim_end_matches('/').starts_with(server_prefix)
    });
    if already_owned_on_server {
        match client
            .has_blob_with_size(sha256, None, None::<&nostr::key::Keys>)
            .await
        {
            Ok(Some(remote_len)) if remote_len == data.len() as u64 => {
                log::info!(
                    "Blob {sha256} already owned on {server} (Content-Length matches); skipping upload"
                );
                let mut existing = server.clone();
                let path = match ct.as_deref().and_then(extension_for_mime) {
                    Some(ext) => format!("{sha256}.{ext}"),
                    None => sha256.to_string(),
                };
                existing.set_path(&path);
                return Ok((
                    nostr_blossom::bud02::BlobDescriptor {
                        url: existing,
                        sha256,
                        size,
                        mime_type: ct.unwrap_or_else(|| "application/octet-stream".to_string()),
                        uploaded: Timestamp::now(),
                        nip94: None,
                    },
                    UploadPath::Dedupe,
                ));
            }
            Ok(Some(remote_len)) => {
                log::info!(
                    "HEAD 200 for {sha256} but Content-Length {remote_len} != local {}; uploading anyway",
                    data.len()
                );
            }
            Ok(None) => {
                log::debug!("No verifiable blob on {server} yet; uploading");
            }
            Err(e) => log::debug!("has_blob inconclusive: {e}"),
        }
    }

    // 2. Zero-config BUD-05: optimize server-side where the client cannot.
    //    A proof paid here is kept for the /upload fallback below.
    let mut media_proof = None;
    if *MEDIA_OPTIMIZATION_ENABLED.read() && ct.as_deref().is_some_and(media_eligible) {
        // Preflight first when available so payment happens before bytes
        // (and before any clone is made).
        let preflight = client
            .media_requirements(
                sha256,
                size,
                content_type.as_deref(),
                Some(auth_options.clone()),
                Some(signer),
            )
            .await;
        media_proof = match preflight {
            Ok(BlossomPreflight::PaymentRequired(requests)) => {
                match payment_flow(server, &sha256, requests).await? {
                    Some(proof) => Some(proof),
                    None => return upload_cancelled(),
                }
            }
            _ => None,
        };
        match client
            .upload_media(
                data.clone(), // refcount bump — the /upload fallback keeps `data`
                content_type.clone(),
                Some(auth_options.clone()),
                Some(signer),
                media_proof.as_ref(),
            )
            .await
        {
            Ok(descriptor) => {
                log::info!(
                    "BUD-05 media optimization: {} -> {} bytes",
                    size,
                    descriptor.size
                );
                return Ok((descriptor, UploadPath::Media));
            }
            Err(e) => {
                // Optional endpoint: any failure (including a rejected
                // cross-origin descriptor URL) falls back to /upload.
                log::info!("BUD-05 /media unavailable ({e}); falling back to /upload");
            }
        }
    }

    // 3. BUD-06 preflight for /upload: fail fast on definitive rejections
    //    (413 too large / 415 unsupported / … carry the X-Reason text).
    let mut upload_proof = None;
    match client
        .upload_requirements(
            sha256,
            size,
            content_type.as_deref(),
            Some(auth_options.clone()),
            Some(signer),
        )
        .await
    {
        Ok(BlossomPreflight::PaymentRequired(requests)) => match payment_flow(server, &sha256, requests).await {
            Ok(Some(proof)) => {
                if let Some(prev_media) = media_proof.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&prev_media).await;
                }
                upload_proof = Some(proof);
            }
            Ok(None) => {
                if let Some(prev_media) = media_proof.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&prev_media).await;
                }
                return upload_cancelled();
            }
            Err(e) => {
                if let Some(prev_media) = media_proof.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&prev_media).await;
                }
                return Err(e);
            }
        },
        Ok(_) => {}
        Err(e) => {
            let message = e.to_string();
            if is_definitive_rejection(&message) {
                if let Some(prev_media) = media_proof.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&prev_media).await;
                }
                return Err(message);
            }
            log::debug!("upload preflight inconclusive, uploading anyway: {message}");
        }
    }

    // The BUD-05 media proof was paid for this exact blob; offer it to
    // /upload as well when the upload preflight issued no proof of its own,
    // so a server that fell back from /media does not charge twice.
    let upload_proof = match upload_proof {
        Some(proof) => Some(proof),
        None => media_proof.inspect(|_| {
            log::info!("BUD-05: reusing the paid media proof for the /upload fallback");
        }),
    };

    // 4. PUT /upload. Parse inline 402 payment headers directly from the PUT
    //    response (works even on servers without BUD-06 HEAD /upload preflight),
    //    falling back to preflight only if the PUT 402 omitted headers, and
    //    always retain `auth_options` on the paid retry.
    match client
        .upload_blob_with_payment_or_402(
            data.clone(), // refcount bump — the 402 retry keeps `data`
            content_type.clone(),
            Some(auth_options.clone()),
            Some(signer),
            upload_proof.as_ref(),
        )
        .await
    {
        Ok(nostr_blossom::client::BlossomUploadOutcome::Uploaded(descriptor)) => {
            Ok((descriptor, UploadPath::Upload))
        }
        Ok(nostr_blossom::client::BlossomUploadOutcome::PaymentRequired(requests)) => {
            if let Some(prev) = upload_proof.as_ref() {
                blossom_payment::reclaim_unspent_cashu_proof(prev).await;
            }
            log::info!("PUT /upload returned inline 402 challenge; prompting for payment");
            match payment_flow(server, &sha256, requests).await? {
                Some(proof) => match client
                    .upload_blob_with_payment(
                        data,
                        content_type,
                        Some(auth_options),
                        Some(signer),
                        Some(&proof),
                    )
                    .await
                {
                    Ok(descriptor) => Ok((descriptor, UploadPath::Upload)),
                    Err(e) => {
                        blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                        Err(e.to_string())
                    }
                },
                None => upload_cancelled(),
            }
        }
        Err(e) => {
            let message = e.to_string();
            if !message.contains(" 402 ") {
                if let Some(prev) = upload_proof.as_ref() {
                    blossom_payment::reclaim_unspent_cashu_proof(prev).await;
                }
                return Err(message);
            }
            if let Some(prev) = upload_proof.as_ref() {
                blossom_payment::reclaim_unspent_cashu_proof(prev).await;
            }
            log::info!("upload returned 402 without inline headers; falling back to preflight");
            if let Ok(BlossomPreflight::PaymentRequired(requests)) = client
                .upload_requirements(
                    sha256,
                    size,
                    content_type.as_deref(),
                    Some(auth_options.clone()),
                    Some(signer),
                )
                .await
            {
                match payment_flow(server, &sha256, requests).await? {
                    Some(proof) => {
                        return match client
                            .upload_blob_with_payment(
                                data, // last use — move the shared handle
                                content_type,
                                Some(auth_options),
                                Some(signer),
                                Some(&proof),
                            )
                            .await
                        {
                            Ok(descriptor) => Ok((descriptor, UploadPath::Upload)),
                            Err(e) => {
                                blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                                Err(e.to_string())
                            }
                        };
                    }
                    None => return upload_cancelled(),
                }
            }
            Err(message)
        }
    }
}

/// Payment was cancelled or timed out: the caller surfaced a modal, the user
/// dismissed it. Not an error worth a red toast — the upload simply stops.
fn upload_cancelled<T>() -> Result<T, String> {
    Err("payment required — upload cancelled".to_string())
}
/// Upload audio to Blossom (no compression)
///
/// # Arguments
/// * `data` - Raw audio bytes
/// * `content_type` - MIME type (e.g., "audio/mp4", "audio/webm", "audio/ogg")
/// * `server_url` - Optional server URL to upload to (uses primary server if None)
///
/// # Returns
/// URL of the uploaded audio
pub async fn upload_audio(
    data: Vec<u8>,
    content_type: String,
    server_url: Option<String>,
) -> Result<String, String> {
    let generation = next_upload_gen();
    let mut progress_guard = UploadProgressGuard::new(generation);
    let data = nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
    log::info!(
        "Uploading audio: {} bytes, type: {}",
        data.len(),
        content_type
    );
    set_progress_if_gen_matches(generation, Some(0.0));
    let result = upload_blob_with_auth(
        data,
        content_type,
        "Upload voice message via nostr.blue".to_string(),
        25.0,
        server_url,
        generation,
        true,
    )
    .await;
    if result.is_ok() {
        progress_guard.disarm();
    }
    result.map(|meta| meta.url)
}

/// Upload any file to Blossom (no compression, no type-specific processing).
///
/// Use this for PDFs, documents, archives, videos, and any non-image file type.
/// For images that may benefit from compression, use `upload_image()` instead.
/// For audio, `upload_audio()` is equivalent but semantically clearer.
///
/// # Arguments
/// * `data` - Raw file bytes
/// * `content_type` - MIME type (e.g., "application/pdf", "video/mp4", "application/zip")
/// * `server_url` - Optional server URL (uses primary server if None)
///
/// # Returns
/// URL of the uploaded file
pub async fn upload_file(
    data: Vec<u8>,
    content_type: String,
    server_url: Option<String>,
) -> Result<String, String> {
    upload_file_with_meta(data, content_type, server_url)
        .await
        .map(|meta| meta.url)
}

/// [`upload_file`] variant that returns the full [`UploadedMediaMeta`] for
/// NIP-92 `imeta` attachment tags.
pub async fn upload_file_with_meta(
    data: Vec<u8>,
    content_type: String,
    server_url: Option<String>,
) -> Result<UploadedMediaMeta, String> {
    let generation = next_upload_gen();
    let mut progress_guard = UploadProgressGuard::new(generation);
    log::info!(
        "Uploading file: {} bytes, type: {}",
        data.len(),
        content_type
    );
    set_progress_if_gen_matches(generation, Some(0.0));
    let original_sha256 = Some(hex::encode(Sha256::digest(&data)));
    let cleaned = nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
    let (dim, blurhash, thumbhash) = if content_type.to_ascii_lowercase().starts_with("image/") {
        match image::load_from_memory(&cleaned) {
            Ok(img) => {
                let (d, bh, th) = compute_placeholders_from_image(&img);
                (Some(d), bh, th)
            }
            Err(_) => (sniff_dimensions(&cleaned), None, None),
        }
    } else {
        (sniff_dimensions(&cleaned), None, None)
    };
    let mut result = upload_blob_with_auth(
        cleaned,
        content_type,
        "Upload file via nostr.blue".to_string(),
        25.0,
        server_url,
        generation,
        true,
    )
    .await;
    if let Ok(meta) = result.as_mut() {
        // See `upload_image_with_meta`: local dims are only trustworthy on
        // the bit-exact Dedupe/Upload legs.
        if meta.path != UploadPath::Media {
            meta.dim = dim;
        }
        meta.blurhash = blurhash;
        meta.thumbhash = thumbhash;
        meta.original_sha256 = original_sha256;
        progress_guard.disarm();
    }
    result
}


/// Upload already-encrypted ciphertext bytes verbatim to the user's Blossom
/// server as `application/octet-stream` — never stripping metadata, never
/// invoking BUD-05 `/media` optimization, and never leaking the plaintext MIME
/// type.
pub async fn upload_encrypted_blob(
    ciphertext: Vec<u8>,
    server_url: Option<String>,
) -> Result<String, String> {
    let generation = next_upload_gen();
    let mut progress_guard = UploadProgressGuard::new(generation);
    set_progress_if_gen_matches(generation, Some(10.0));
    let meta = upload_blob_with_auth(
        ciphertext,
        "application/octet-stream".to_string(),
        "Upload encrypted attachment via nostr.blue".to_string(),
        25.0,
        server_url,
        generation,
        false,
    )
    .await?;
    progress_guard.disarm();
    Ok(meta.url)
}

/// Phase 5.5 (M17): upload a raw blob signed with the trade key instead
/// of the user's primary identity. This preserves the per-trade key
/// separation that the Mostro protocol enforces — signing the Blossom
/// auth with the primary identity leaks that the user is party to a
/// Mostro trade to the Blossom server.
///
/// Uses the same `BlossomClient::upload_blob` call as the `SignerType::Keys`
/// arm of `upload_blob_with_auth`, but bypasses the `nostr_client::get_signer()`
/// lookup entirely.
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub async fn upload_raw_blob_with_signer(
    data: Vec<u8>,
    content_type: String,
    server_url: Option<String>,
    signer: &nostr::key::Keys,
) -> Result<String, String> {
    let server_url = server_url.unwrap_or_else(get_primary_server);
    let server_url = crate::utils::validation::validate_blossom_server_url(&server_url)
        .map_err(|e| format!("Unsafe Blossom server URL: {}", e))?;
    let url = Url::parse(&server_url).map_err(|e| format!("Invalid server URL: {}", e))?;
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(url, http);
    log::info!("Uploading to {} with trade-key auth", server_url);
    let auth_options = Some(BlossomAuthorizationOptions {
        content: Some("Upload encrypted attachment via nostr.blue".to_string()),
        expiration: None,
        ..Default::default()
    });
    let descriptor = client
        .upload_blob(
            data.into(),
            Some(content_type),
            auth_options,
            Some(signer),
        )
        .await
        .map_err(|e| format!("Upload failed: {}", e))?;
    Ok(descriptor.url.to_string())
}

/// Calculate SHA-256 hash of data
#[cfg_attr(not(feature = "full"), allow(dead_code))]
pub fn calculate_sha256(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    format!("{:x}", result)
}

/// Phase 5.4 (M16): download a blob from a Blossom server by URL.
///
/// Simple HTTP GET — the blob URL is a public HTTPS URL returned by the
/// upload step. No NIP-24242 auth is needed for downloads (uploads require
/// auth, downloads don't, per BUD-01).
///
/// Works on both WASM (via `reqwest`'s fetch adapter) and native.
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub async fn download_blob(url: &str) -> Result<Vec<u8>, String> {
    download_blob_checked(url, None).await
}

/// Download a blob, refusing non-public URLs and — when the caller knows
/// which blob it asked for — refusing bytes that are not that blob. Callers
/// that decrypt the bytes (AES-GCM file messages) pass `None`: their
/// integrity check is the tag on the ciphertext.
pub async fn download_blob_checked(
    url: &str,
    expected_sha256: Option<&str>,
) -> Result<Vec<u8>, String> {
    if !crate::utils::validation::is_public_media_url(url) {
        return Err("Refusing to download from a non-public URL".to_string());
    }
    let client = crate::platform::http::http_client()
        .map_err(|e| format!("http client: {e}"))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("download HTTP {}", resp.status()));
    }
    let max_bytes = nostrblue_marmot::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES;
    let bytes = crate::platform::http::read_response_bytes_bounded(resp, max_bytes).await?;
    if let Some(expected) = expected_sha256 {
        let actual = sha256_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "Downloaded blob is not the requested one (expected {expected}, got {actual})"
            ));
        }
    }
    Ok(bytes)
}

/// Lowercase hex SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}
/// Fetch user's Blossom servers from kind 10063 (NIP-B7)
/// Should be called on authentication to load user's preferred servers
/// Local storage is checked first to preserve user's preferred order
pub async fn fetch_user_servers() -> Result<Vec<String>, String> {
    if let Some(local_servers) = load_servers_from_storage() {
        log::info!(
            "Using {} blossom servers from local storage (preferred order preserved)",
            local_servers.len()
        );
        set_servers(local_servers.clone());
        *SERVERS_LOADED.write() = true;
        return Ok(local_servers);
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::from_bech32(&pubkey_str)
        .or_else(|_| PublicKey::from_hex(&pubkey_str))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Fetching user's Blossom servers from Nostr (kind 10063)...");
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(KIND_USER_BLOSSOM_SERVERS))
        .limit(1);
    if let Ok(db_events) = client.database().query(filter.clone()).await
        && let Some(event) = db_events.into_iter().max_by_key(|event| event.created_at) {
            let servers = parse_server_tags(&event.tags);
            if !servers.is_empty() {
                log::info!("Found {} Blossom servers in DB", servers.len());
                set_servers(servers.clone());
                *SERVERS_LOADED.write() = true;
                return Ok(servers);
            }
        }
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "blossom_store::fetch_user_servers",
    )
    .await;
    nostr_client::ensure_relays_ready(&client).await;
    match crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        Duration::from_secs(6),
    )
    .await
    {
        Ok(Some(event)) => {
            let servers = parse_server_tags(&event.tags);
            if !servers.is_empty() {
                log::info!("Found {} Blossom servers from relay", servers.len());
                set_servers(servers.clone());
                *SERVERS_LOADED.write() = true;
                return Ok(servers);
            }
            log::info!("No Blossom servers found, using defaults");
            *SERVERS_LOADED.write() = true;
            Ok(vec![DEFAULT_SERVER.to_string()])
        }
        Ok(None) => {
            log::info!("No Blossom servers found, using defaults");
            *SERVERS_LOADED.write() = true;
            Ok(vec![DEFAULT_SERVER.to_string()])
        }
        Err(e) => {
            log::warn!("Failed to fetch Blossom servers: {}", e);
            Err(format!("Failed to fetch servers: {}", e))
        }
    }
}
/// Parse server tags from a kind 10063 event with strict Blossom URL validation
/// (HTTPS-only, rejecting loopback/private hosts and embedded credentials so
/// signed kind-24242 auth headers never leak over cleartext or SSRF targets).
fn parse_server_tags(tags: &nostr::event::Tags) -> Vec<String> {
    tags.iter()
        .filter_map(|tag| {
            if tag.kind() == "server" {
                tag.content().and_then(|s| {
                    match crate::utils::validation::validate_blossom_server_url(s) {
                        Ok(normalized) => Some(normalized),
                        Err(e) => {
                            log::warn!("Rejected unsafe Blossom server URL '{}': {}", s, e);
                            None
                        }
                    }
                })
            } else {
                None
            }
        })
        .collect()
}
/// Set all servers (replaces existing list)
pub fn set_servers(servers: Vec<String>) {
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut current = data.write();
    current.clear();
    if servers.is_empty() {
        current.push(DEFAULT_SERVER.to_string());
    } else {
        current.extend(servers);
    }
}
/// Drop every in-memory, account-scoped piece of Blossom state for the
/// logout registry (`stores::account_reset`): the user's kind-10063 server
/// list (back to the default server), the "loaded" flag and the media
/// listing. Nothing persistent is touched — the device-local server cache is
/// deleted by `logout` and the published list stays on the relays; the next
/// login re-fetches both.
pub fn clear_in_memory_state() {
    *BLOSSOM_SERVERS.resolve().data().write() = vec![DEFAULT_SERVER.to_string()];
    *SERVERS_LOADED.write() = false;
    MEDIA_ITEMS.with_mut(|items| items.clear());
    *MEDIA_LOADING.write() = false;
    *MEDIA_ERROR.write() = None;
    *LAST_FETCH_TIME.write() = 0;
}
/// Publish user's Blossom servers as kind 10063 (NIP-B7)
pub async fn publish_user_servers() -> Result<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    let signer = nostr_client::get_signer().ok_or("No signer available")?;
    let servers = BLOSSOM_SERVERS.resolve().data().read().clone();
    log::info!("Publishing {} Blossom servers to kind 10063", servers.len());
    let tags: Vec<Tag> = servers
        .iter()
        .map(|url| Tag::custom("server", vec![url.clone()]))
        .collect();
    let builder =
        nostr::event::EventBuilder::new(Kind::from(KIND_USER_BLOSSOM_SERVERS), "").tags(tags);
    let event = match signer {
        crate::stores::signer::SignerType::Keys(keys) => builder
            .finalize_async(&keys)
            .await
            .map_err(|e| format!("Failed to sign event: {}", e))?,
        #[cfg(target_family = "wasm")]
        crate::stores::signer::SignerType::BrowserExtension(browser_signer) => builder
            .finalize_async(browser_signer.as_ref())
            .await
            .map_err(|e| format!("Failed to sign event: {}", e))?,
        crate::stores::signer::SignerType::NostrConnect(nostr_connect) => builder
            .finalize_async(nostr_connect.as_ref())
            .await
            .map_err(|e| format!("Failed to sign event: {}", e))?,
        #[cfg(feature = "mobile_platform")]
        crate::stores::signer::SignerType::AndroidSigner(android_signer) => builder
            .finalize_async(android_signer.as_ref())
            .await
            .map_err(|e| format!("Failed to sign event: {}", e))?,
    };
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Media,
        None,
        std::collections::HashMap::new(),
    ).await;
    Ok(event_id)
}
/// Extract the BUD-11 bare lowercase server domain (`["server", "<domain>"]`)
/// from a Blossom server URL or bare hostname.
fn bud11_server_domain(server: &str) -> Option<String> {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(trimmed)
        .or_else(|_| url::Url::parse(&format!("https://{trimmed}")))
        .ok()?;
    parsed.host_str().map(|h| h.to_ascii_lowercase())
}

/// Create a signed authorization header for Blossom API calls (kind 24242)
///
/// # Arguments
/// * `action` - The action type: "list", "upload", "delete", "get"
/// * `sha256` - Optional file hash for file-specific operations
/// * `content` - Human-readable reason for the authorization
///
/// # Returns
/// Authorization header value: "Nostr {base64_event}"
pub async fn get_auth_header(
    action: &str,
    sha256: Option<&str>,
    content: &str,
    server: Option<&str>,
) -> Result<String, String> {
    let signer = nostr_client::get_signer().ok_or("Not authenticated. Please sign in.")?;
    let mut tags: Vec<Tag> = vec![
        Tag::custom("t", vec![action.to_string()]),
        Tag::expiration(Timestamp::now() + Duration::from_secs(600)),
    ];
    // BUD-11: scope the token to the one server domain it is meant for
    // (`["server", "<lowercase-host>"]`), so a token minted for one server is
    // rejected by every other.
    if let Some(domain) = server.and_then(bud11_server_domain) {
        tags.push(Tag::custom("server", vec![domain]));
    }
    if let Some(hash) = sha256 {
        for h in hash.split(',') {
            let h = h.trim();
            if !h.is_empty() {
                if h.len() != 64 {
                    return Err(format!(
                        "Invalid SHA256 hash length: {} (expected 64)",
                        h.len()
                    ));
                }
                if !h.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err("Invalid SHA256 hash: contains non-hex characters".to_string());
                }
                tags.push(Tag::custom("x",
                    vec![h.to_string()],
                ));
            }
        }
    }
    let builder = EventBuilder::new(Kind::from(KIND_BLOSSOM_AUTH), content).tags(tags);
    let event = match signer {
        crate::stores::signer::SignerType::Keys(keys) => builder
            .finalize_async(&keys)
            .await
            .map_err(|e| format!("Failed to sign auth event: {}", e))?,
        #[cfg(target_family = "wasm")]
        crate::stores::signer::SignerType::BrowserExtension(browser_signer) => builder
            .finalize_async(browser_signer.as_ref())
            .await
            .map_err(|e| format!("Failed to sign auth event: {}", e))?,
        crate::stores::signer::SignerType::NostrConnect(nostr_connect) => builder
            .finalize_async(nostr_connect.as_ref())
            .await
            .map_err(|e| format!("Failed to sign auth event: {}", e))?,
        #[cfg(feature = "mobile_platform")]
        crate::stores::signer::SignerType::AndroidSigner(android_signer) => builder
            .finalize_async(android_signer.as_ref())
            .await
            .map_err(|e| format!("Failed to sign auth event: {}", e))?,
    };
    let event_json = serde_json::to_string(&event)
        .map_err(|e| format!("Failed to serialize auth event: {}", e))?;
    // BUD-11: the authorization token MUST be Base64 URL-safe without
    // padding (the vendored client's `build_auth_header` already encodes
    // this way; the previous STANDARD encoding 401'd list/delete/mirror
    // on strict servers).
    let base64_event = BASE64URL.encode(event_json.as_bytes());
    Ok(format!("Nostr {}", base64_event))
}
/// Fetch list of files from all configured Blossom servers
///
/// Merges results from all servers, tracking mirrors for files that exist on multiple servers.
/// Uses BUD-05 /list/{pubkey} endpoint.
pub async fn list_files() -> Result<Vec<MediaItem>, String> {
    *MEDIA_LOADING.write() = true;
    *MEDIA_ERROR.write() = None;
    let result = list_files_inner().await;
    *MEDIA_LOADING.write() = false;
    if let Err(ref e) = result {
        *MEDIA_ERROR.write() = Some(e.clone());
    }
    result
}
/// Inner implementation of list_files that can fail without leaving loading state stuck
async fn list_files_inner() -> Result<Vec<MediaItem>, String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::from_bech32(&pubkey_str)
        .or_else(|_| PublicKey::from_hex(&pubkey_str))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let servers = get_servers();
    if servers.is_empty() {
        return Ok(vec![]);
    }
    // The vendored client builds its own BUD-11 auth event (correctly
    // base64url-no-pad) through the same BlueSigner adapter the upload
    // pipeline uses — one signing implementation for every BUD endpoint.
    let signer = nostr_client::get_signer().ok_or("Not authenticated. Please sign in.")?;
    let adapter = BlossomSignerAdapter(signer.as_nostr_signer());
    let auth_options = BlossomAuthorizationOptions {
        content: Some("List files via nostr.blue".to_string()),
        expiration: None,
        ..Default::default()
    };
    let mut all_items: HashMap<String, MediaItem> = HashMap::new();
    let mut success_count = 0;
    let mut last_error = String::new();
    for server in &servers {
        let server_url = server.trim_end_matches('/');
        let url = match Url::parse(server_url) {
            Ok(url) => url,
            Err(_) => {
                log::warn!("Invalid server URL {}", server_url);
                continue;
            }
        };
        log::info!("Fetching files from: {}", server_url);
        let server_origin = get_url_origin(server_url);
        match list_server_blobs_paginated(&url, &pubkey, &adapter, &auth_options).await {
            Ok(blobs) => {
                success_count += 1;
                log::info!("Found {} files on {}", blobs.len(), server);
                for blob in blobs {
                    let sha256_hex = blob.sha256.to_string();
                    if !is_valid_sha256(&sha256_hex) {
                        log::warn!("Rejecting blob with invalid SHA256 hash: {}", sha256_hex);
                        continue;
                    }
                    // R3 review: BUD-02's own example descriptor is
                    // CDN-served on a different origin, so a mismatched
                    // origin is not grounds for dropping the user's own
                    // listed blob — warn and keep it (the sha256 equality
                    // with the server's list is the integrity anchor).
                    if get_url_origin(blob.url.as_str()) != server_origin {
                        log::warn!(
                            "Blob {} is served from a different origin than its listing server ({} vs {})",
                            sha256_hex,
                            blob.url,
                            url
                        );
                    }
                    let blob_url = blob.url.to_string();
                    if let Some(existing) = all_items.get_mut(&sha256_hex) {
                        if !existing.mirrors.contains(&blob_url) && existing.url != blob_url {
                            existing.mirrors.push(blob_url);
                        }
                    } else {
                        all_items.insert(
                            sha256_hex.clone(),
                            MediaItem {
                                sha256: sha256_hex,
                                mime_type: if blob.mime_type.is_empty() {
                                    "application/octet-stream".to_string()
                                } else {
                                    blob.mime_type.clone()
                                },
                                url: blob_url,
                                size: blob.size,
                                uploaded: blob.uploaded.as_secs(),
                                mirrors: vec![],
                            },
                        );
                    }
                }
            }
            Err(e) => {
                log::warn!("Failed to fetch from {}: {}", server, e);
                last_error = e;
            }
        }
    }
    if success_count == 0 && !servers.is_empty() {
        return Err(format!(
            "Failed to fetch from all {} server(s). Last error: {}",
            servers.len(),
            last_error,
        ));
    }
    let mut items: Vec<MediaItem> = all_items.into_values().collect();
    items.sort_by_key(|b| std::cmp::Reverse(b.uploaded));
    *MEDIA_ITEMS.write() = items.clone();
    *LAST_FETCH_TIME.write() = Timestamp::now().as_secs();
    Ok(items)
}
/// BUD-12 cursor-paginated list fetch (R3 review): the previous plain
/// `GET /list/<pubkey>` pulled the server's entire blob list into one
/// unbounded `Vec`. Pages of [`LIST_PAGE_SIZE`] until the server returns
/// a short page (or repeats a cursor), with [`LIST_TOTAL_CAP`] as a
/// safety net against a hostile server that always returns full pages.
/// The cursor is the sha256 of the last blob of the previous page, per
/// BUD-12 ("MUST NOT include the blob at the cursor").
const LIST_PAGE_SIZE: u32 = 500;
const LIST_TOTAL_CAP: usize = 5_000;

async fn list_server_blobs_paginated<T>(
    server: &Url,
    pubkey: &PublicKey,
    signer: &T,
    auth_options: &BlossomAuthorizationOptions,
) -> Result<Vec<nostr_blossom::bud02::BlobDescriptor>, String>
where
    T: nostr::key::AsyncGetPublicKey + nostr::event::AsyncSignEvent,
{
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(server.clone(), http);
    let mut blobs: Vec<nostr_blossom::bud02::BlobDescriptor> = Vec::new();
    let mut cursor: Option<bitcoin_hashes_1::sha256::Hash> = None;
    loop {
        let page = client
            .list_blobs_page(
                pubkey,
                BlossomListOptions {
                    cursor,
                    limit: Some(LIST_PAGE_SIZE),
                    ..Default::default()
                },
                Some(auth_options.clone()),
                Some(signer),
                None,
            )
            .await
            .map_err(|e| format!("Failed to list blobs: {e}"))?;
        let page_len = page.len();
        for blob in page {
            if blobs.len() >= LIST_TOTAL_CAP {
                break;
            }
            // Defensive: BUD-12 says a page MUST NOT include the blob at
            // the cursor — skip it if a server disobeys.
            if cursor.is_some_and(|c| c == blob.sha256) {
                continue;
            }
            blobs.push(blob);
        }
        if blobs.len() >= LIST_TOTAL_CAP {
            log::warn!(
                "BUD-12 list for {} hit the {}-blob safety cap; truncating",
                server,
                LIST_TOTAL_CAP
            );
            break;
        }
        if page_len < LIST_PAGE_SIZE as usize {
            break; // Short page: the server is exhausted (BUD-12).
        }
        let Some(next) = blobs.last().map(|last| last.sha256) else {
            break;
        };
        if cursor == Some(next) {
            break; // Server repeated the same cursor: stop.
        }
        cursor = Some(next);
    }
    Ok(blobs)
}
/// Delete a single file from all configured servers
///
/// Uses BUD-02 DELETE /{sha256} endpoint with kind 24242 auth.
pub async fn delete_file(sha256: &str) -> Result<(), String> {
    let servers = get_servers();
    if servers.is_empty() {
        return Err("No servers configured".to_string());
    }
    let mut success_count = 0;
    let mut last_error = String::new();
    for server in &servers {
        let server_url = server.trim_end_matches('/');
        let delete_url = format!("{}/{}", server_url, sha256);
        // One token per server, scoped to it (BUD-11).
        let auth_header =
            get_auth_header("delete", Some(sha256), "Delete file via nostr.blue", Some(server_url))
                .await?;
        log::info!("Deleting {} from {}", sha256, server);
        match delete_from_server(&delete_url, &auth_header).await {
            Ok(_) => {
                log::info!("Successfully deleted from {}", server);
                success_count += 1;
            }
            Err(e) => {
                log::warn!("Failed to delete from {}: {}", server, e);
                last_error = e;
            }
        }
    }
    if success_count == servers.len() {
        MEDIA_ITEMS.write().retain(|item| item.sha256 != sha256);
        Ok(())
    } else if success_count > 0 {
        log::warn!(
            "Deleted from {}/{} servers, refreshing file list to reconcile",
            success_count,
            servers.len()
        );
        if let Err(e) = list_files().await {
            log::error!("Failed to refresh file list after partial delete: {}", e);
        }
        Ok(())
    } else {
        Err(format!("Failed to delete from all servers: {}", last_error))
    }
}
/// Delete multiple files from all configured servers
pub async fn delete_files(sha256_list: &[String]) -> Result<usize, String> {
    let mut deleted_count = 0;
    for sha256 in sha256_list {
        match delete_file(sha256).await {
            Ok(_) => deleted_count += 1,
            Err(e) => log::warn!("Failed to delete {}: {}", sha256, e),
        }
    }
    Ok(deleted_count)
}
/// Internal helper to delete file from a single server
async fn delete_from_server(url: &str, auth_header: &str) -> Result<(), String> {
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .delete(url)
        .header("Authorization", auth_header)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("Server returned status: {}", response.status()))
    }
}
/// Mirror a file to other servers that don't have it yet
///
/// Uses BUD-04 PUT /mirror endpoint.
///
/// # Arguments
/// * `sha256` - Hash of the file to mirror
/// * `source_url` - URL of the file on its current server
/// * `target_servers` - Optional list of servers to mirror to (uses all configured servers if None)
pub async fn mirror_file(
    sha256: &str,
    source_url: &str,
    target_servers: Option<Vec<String>>,
) -> Result<Vec<String>, String> {
    let source_parsed = url::Url::parse(source_url).map_err(|_| "Invalid source URL")?;
    if source_parsed.scheme() != "http" && source_parsed.scheme() != "https" {
        return Err("Source URL must use http or https scheme".to_string());
    }
    let source_origin = get_url_origin(source_url).ok_or("Could not parse source URL origin")?;
    let servers = target_servers.clone().unwrap_or_else(get_servers);
    let mut allowed_origins: HashSet<(String, String, Option<u16>)> =
        servers.iter().filter_map(|s| get_url_origin(s)).collect();
    {
        let items = MEDIA_ITEMS.read();
        if let Some(item) = items.iter().find(|i| i.sha256 == sha256) {
            if let Some(origin) = get_url_origin(&item.url) {
                allowed_origins.insert(origin);
            }
            for mirror in &item.mirrors {
                if let Some(origin) = get_url_origin(mirror) {
                    allowed_origins.insert(origin);
                }
            }
        }
    }
    if !allowed_origins.contains(&source_origin) {
        return Err("Source URL origin not in allowed servers list".to_string());
    }
    let servers = target_servers.unwrap_or_else(get_servers);
    if servers.is_empty() {
        return Err("No target servers".to_string());
    }
    let mut new_mirrors: Vec<String> = vec![];
    for server in &servers {
        let server_url = server.trim_end_matches('/');
        let server_origin = get_url_origin(server_url);
        if server_origin.as_ref() == Some(&source_origin) {
            log::debug!("Skipping {} - same origin as source", server_url);
            continue;
        }
        let mirror_url = format!("{}/mirror", server_url);
        // One token per target server, scoped to it (BUD-11).
        let auth_header = get_auth_header(
            "upload",
            Some(sha256),
            "Mirror file via nostr.blue",
            Some(server_url),
        )
        .await?;
        log::info!("Mirroring {} to {}", sha256, server);
        match mirror_to_server(&mirror_url, source_url, &auth_header, sha256).await {
            Ok(new_url) => {
                let new_url_origin = get_url_origin(&new_url);
                if new_url_origin.as_ref() != server_origin.as_ref() {
                    log::warn!(
                        "Rejecting mirror response with mismatched origin: expected {:?}, got {:?}",
                        server_origin,
                        new_url_origin
                    );
                    continue;
                }
                log::info!("Successfully mirrored to {}: {}", server, new_url);
                new_mirrors.push(new_url.clone());
                let mut items = MEDIA_ITEMS.write();
                if let Some(item) = items.iter_mut().find(|i| i.sha256 == sha256)
                    && !item.mirrors.contains(&new_url) {
                        item.mirrors.push(new_url);
                    }
            }
            Err(e) => {
                log::warn!("Failed to mirror to {}: {}", server, e);
            }
        }
    }
    Ok(new_mirrors)
}
/// Response from mirror endpoint
#[derive(Debug, Deserialize)]
struct MirrorResponse {
    url: String,
    sha256: Option<String>,
}

/// Whether a mirror response names the blob that was asked for.
///
/// The server is remote: a mirror that reports a different hash stored
/// something else under the requested name, and a response without a hash
/// cannot be checked. Either way the mirror is not recorded.
fn mirror_response_matches(response: &MirrorResponse, requested_sha256: &str) -> bool {
    response
        .sha256
        .as_deref()
        .is_some_and(|sha| sha.eq_ignore_ascii_case(requested_sha256))
}

/// Internal helper to mirror file to a single server. Fails when the server
/// does not confirm it stored the requested blob.
async fn mirror_to_server(
    mirror_url: &str,
    source_url: &str,
    auth_header: &str,
    requested_sha256: &str,
) -> Result<String, String> {
    let body = serde_json::json!({ "url": source_url });
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .put(mirror_url)
        .header("Authorization", auth_header)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("Server returned status: {}", response.status()));
    }
    let mirror_response: MirrorResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))?;
    if !mirror_response_matches(&mirror_response, requested_sha256) {
        return Err(format!(
            "Server reported a mirrored blob that is not {}: {:?}",
            requested_sha256,
            mirror_response.sha256
        ));
    }
    Ok(mirror_response.url)
}
/// Mirror multiple files to all servers
pub async fn mirror_files(items: &[MediaItem]) -> Result<usize, String> {
    let mut mirrored_count = 0;
    for item in items {
        match mirror_file(&item.sha256, &item.url, None).await {
            Ok(mirrors) => {
                if !mirrors.is_empty() {
                    mirrored_count += 1;
                }
            }
            Err(e) => log::warn!("Failed to mirror {}: {}", item.sha256, e),
        }
    }
    Ok(mirrored_count)
}
/// Check if a media item is fully mirrored (exists on all configured servers)
/// Compares full origins (scheme, host, port) for accuracy
pub fn is_fully_mirrored(item: &MediaItem) -> bool {
    let servers = get_servers();
    if servers.len() <= 1 {
        return true;
    }
    let mut file_origins: HashSet<(String, String, Option<u16>)> = HashSet::new();
    if let Some(origin) = get_url_origin(&item.url) {
        file_origins.insert(origin);
    }
    for mirror in &item.mirrors {
        if let Some(origin) = get_url_origin(mirror) {
            file_origins.insert(origin);
        }
    }
    let configured_origins: HashSet<(String, String, Option<u16>)> =
        servers.iter().filter_map(|s| get_url_origin(s)).collect();
    if configured_origins.is_empty() {
        log::warn!("No valid server URLs configured - cannot determine mirror status");
        return false;
    }
    configured_origins.is_subset(&file_origins)
}
/// Get total storage used across all media items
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_header_encoding_is_base64url_without_padding() {
        // BUD-11 mandates Base64 URL-safe without padding for the Nostr
        // authorization header. A JSON body exercises both standard-only
        // chars (`{`, `"`) and values that force `+`/`/`/`=` in STANDARD.
        let json = r#"{"id":"??>>==","content":"+/_PAD"}"#;
        let encoded = BASE64URL.encode(json.as_bytes());
        assert!(
            !encoded.contains('+') && !encoded.contains('/') && !encoded.contains('='),
            "base64url alphabet expected, got {encoded}"
        );
        // Round-trips through the URL-safe decoder.
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(encoded.as_bytes())
                .unwrap(),
            json.as_bytes()
        );
    }

    #[test]
    fn mime_extension_map_covers_upload_types() {
        // Image formats the app uploads (incl. the BUD-05 media-eligible set).
        assert_eq!(extension_for_mime("image/png"), Some("png"));
        assert_eq!(extension_for_mime("image/jpeg"), Some("jpg"));
        assert_eq!(extension_for_mime("image/gif"), Some("gif"));
        assert_eq!(extension_for_mime("image/webp"), Some("webp"));
        assert_eq!(extension_for_mime("image/avif"), Some("avif"));
        assert_eq!(extension_for_mime("image/svg+xml"), Some("svg"));
        // Video / audio / documents.
        assert_eq!(extension_for_mime("video/mp4"), Some("mp4"));
        assert_eq!(extension_for_mime("video/webm"), Some("webm"));
        assert_eq!(extension_for_mime("audio/mpeg"), Some("mp3"));
        assert_eq!(extension_for_mime("audio/wav"), Some("wav"));
        assert_eq!(extension_for_mime("audio/ogg"), Some("ogg"));
        assert_eq!(extension_for_mime("audio/mp4"), Some("m4a"));
        assert_eq!(extension_for_mime("application/pdf"), Some("pdf"));
        // Case-insensitive; unknown types fall back to no extension.
        assert_eq!(extension_for_mime("IMAGE/GIF"), Some("gif"));
        assert_eq!(extension_for_mime("application/x-unknown"), None);
        assert_eq!(extension_for_mime(""), None);
    }

    #[test]
    fn dedupe_url_carries_extension_for_known_mimes() {
        // The synthesized `{sha256}.{ext}` path only exists inside
        // `upload_pipeline` (network-bound); the map + formatting logic is
        // what this locks down.
        let sha256 = "ab".repeat(32);
        let with_ext = extension_for_mime("image/gif")
            .map_or(sha256.clone(), |ext| format!("{sha256}.{ext}"));
        assert_eq!(with_ext, format!("{sha256}.gif"));
        let without_ext = extension_for_mime("application/x-custom")
            .map_or(sha256.clone(), |ext| format!("{sha256}.{ext}"));
        assert_eq!(without_ext, sha256);
    }

    #[test]
    fn parses_dim_from_nip94_fields() {
        let nip94 = vec![
            vec!["m".to_string(), "image/gif".to_string()],
            vec!["dim".to_string(), "480x270".to_string()],
        ];
        assert_eq!(dim_from_nip94(&nip94), Some((480, 270)));
        assert_eq!(dim_from_nip94(&[]), None);
        // Malformed values must not panic or wrap.
        assert_eq!(
            dim_from_nip94(&[vec!["dim".to_string(), "bogus".to_string()]]),
            None
        );
        assert_eq!(
            dim_from_nip94(&[vec!["dim".to_string(), "12x".to_string()]]),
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
}
