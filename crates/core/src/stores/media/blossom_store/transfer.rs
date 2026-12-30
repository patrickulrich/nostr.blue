//! Blossom upload, BUD-06 preflight dry-checks, BUD-13 / BUD-04 / client-upload
//! mirroring, per-server delete, BUD-07 paid download, BUD-09 dual reporting,
//! BUD-10 URI creation/import, and external server migration.

use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Cursor;

use bitcoin_hashes::sha256::Hash as Sha256Hash;
use dioxus::prelude::*;
use nostr::nips::nip56::{Nip56Tag, Report};
use nostr_blossom::prelude::*;
use nostr_sdk::prelude::{EventBuilder, EventId, FromBech32, Kind, PublicKey, Tag, Timestamp, Url};
use sha2::{Digest, Sha256};

use super::auth::{
    active_blossom_signer, expiration_after_secs, sign_event_with_active_signer,
    sign_multi_server_upload_header,
};
use super::inventory::{set_presence_in_place, BlobPresenceState, MEDIA_ITEMS};
use super::local_cache::{build_local_cache_url, is_local_cache_available};
use super::servers::{
    get_primary_server, get_server_health, get_servers, is_server_known_offline, DEFAULT_SERVER,
};
use super::{
    calculate_sha256, extension_for_mime, get_url_origin, is_valid_sha256,
    BlossomOptimizationMode, MediaItem, BLOSSOM_PREFS, MEDIA_OPTIMIZATION_ENABLED,
};
use crate::stores::media::blossom_payment::{self, PaymentOperation};
use crate::stores::{auth_store, nostr_client};

/// Global signal for upload progress (`0.0..=100.0`).
pub static UPLOAD_PROGRESS: GlobalSignal<Option<f32>> = Signal::global(|| None);
/// Generation counter for upload progress to prevent stale clears.
pub static UPLOAD_PROGRESS_GEN: GlobalSignal<u32> = Signal::global(|| 0);

const MAX_COMPRESSED_EDGE_PX: u32 = 2_048;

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

/// True only for formats the `image` crate can decode AND re-encode (PNG/JPEG).
pub fn is_image_compressible(content_type: &str) -> bool {
    let ct = content_type.to_lowercase();
    ct.contains("png") || ct.contains("jpeg") || ct.contains("jpg")
}

/// Which leg of the BUD upload pipeline produced the final descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadPath {
    Dedupe,
    Upload,
    Media,
}

/// Upload result carrying full metadata for NIP-92 `imeta` attachment tags.
#[derive(Clone, Debug, PartialEq)]
pub struct UploadedMediaMeta {
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub mime_type: String,
    pub dim: Option<(u32, u32)>,
    pub blurhash: Option<String>,
    pub thumbhash: Option<String>,
    pub original_sha256: Option<String>,
    pub nip94: Vec<Vec<String>>,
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
            duration: None,
            image: None,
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

/// Status of a BUD-06 `HEAD /upload` (or BUD-05 `HEAD /media`) dry check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreflightStatus {
    Ready,
    Unsupported,
    PaymentRequired { requests: Vec<BlossomPaymentRequest> },
    Rejected { reason: String },
}

/// Result of pre-upload validation for one file on one target server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreflightCheckResult {
    pub server: String,
    pub status: PreflightStatus,
}

/// Summary of importing blobs from an external Blossom server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalImportSummary {
    pub found: usize,
    pub imported: usize,
    pub already_present: usize,
    pub failed: usize,
}

#[cfg(not(target_arch = "wasm32"))]
fn sniff_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(target_arch = "wasm32")]
fn encode_placeholders_from_rgba(
    thumb64: &(u32, u32, Vec<u8>),
    thumb32: &(u32, u32, Vec<u8>),
) -> (Option<String>, Option<String>) {
    let thumbhash = nostrblue_protocol::media_placeholder::encode_thumbhash_base64(
        thumb64.0 as usize,
        thumb64.1 as usize,
        &thumb64.2,
    );
    let blurhash = nostrblue_protocol::media_placeholder::encode_blurhash(
        &thumb32.2,
        thumb32.0,
        thumb32.1,
        4,
        3,
    );
    (blurhash, thumbhash)
}

#[cfg(target_arch = "wasm32")]
fn jpeg_has_non_identity_exif_orientation(data: &[u8]) -> bool {
    if data.len() < 12 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }
    let mut pos = 2usize;
    while pos + 4 <= data.len() && data[pos] == 0xFF {
        let marker = data[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > data.len() {
            break;
        }
        if marker == 0xE1 && seg_len >= 16 {
            let payload = &data[pos + 4..pos + 2 + seg_len];
            if payload.starts_with(b"Exif\0\0") && payload.len() >= 14 {
                let tiff = &payload[6..];
                let little = match &tiff[0..2] {
                    b"II" => true,
                    b"MM" => false,
                    _ => return false,
                };
                let read_u16 = |b: &[u8]| {
                    if little {
                        u16::from_le_bytes([b[0], b[1]])
                    } else {
                        u16::from_be_bytes([b[0], b[1]])
                    }
                };
                let read_u32 = |b: &[u8]| {
                    if little {
                        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
                    } else {
                        u32::from_be_bytes([b[0], b[1], b[2], b[3]])
                    }
                };
                if tiff.len() >= 8 {
                    let ifd_off = read_u32(&tiff[4..8]) as usize;
                    if ifd_off + 2 <= tiff.len() {
                        let entries = read_u16(&tiff[ifd_off..ifd_off + 2]) as usize;
                        for i in 0..entries {
                            let e = ifd_off + 2 + i * 12;
                            if e + 12 > tiff.len() {
                                break;
                            }
                            if read_u16(&tiff[e..e + 2]) == 0x0112 {
                                let orient = read_u16(&tiff[e + 8..e + 10]);
                                return (2..=8).contains(&orient);
                            }
                        }
                    }
                }
            }
        }
        pos += 2 + seg_len;
    }
    false
}

async fn extract_image_dim_and_hashes(
    data: &[u8],
    mime_type: &str,
) -> (Option<(u32, u32)>, Option<String>, Option<String>) {
    if !mime_type.to_ascii_lowercase().starts_with("image/") {
        return (None, None, None);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(16_384);
        limits.max_image_height = Some(16_384);
        limits.max_alloc = Some(64 * 1024 * 1024);
        let decoded = image::ImageReader::new(Cursor::new(data))
            .with_guessed_format()
            .ok()
            .and_then(|mut reader| {
                reader.limits(limits);
                reader.decode().ok()
            });
        if let Some(img) = decoded {
            let (dim, blurhash, thumbhash) = compute_placeholders_from_image(&img);
            return (Some(dim), blurhash, thumbhash);
        }
        (sniff_dimensions(data), None, None)
    }
    #[cfg(target_arch = "wasm32")]
    {
        match crate::platform::web_image::extract_placeholder_rgba(data, mime_type).await {
            Ok(rgba) => {
                let (blurhash, thumbhash) =
                    encode_placeholders_from_rgba(&rgba.thumb64, &rgba.thumb32);
                (Some(rgba.natural_dim), blurhash, thumbhash)
            }
            Err(_) => (None, None, None),
        }
    }
}

/// Extract `(dim, blurhash, thumbhash)` metadata from plaintext bytes.
pub async fn extract_image_placeholder_meta(
    data: &[u8],
    mime_type: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let (dim, blurhash, thumbhash) = extract_image_dim_and_hashes(data, mime_type).await;
    (dim.map(|(w, h)| format!("{w}x{h}")), blurhash, thumbhash)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_exif_orientation(data: &[u8]) -> image::metadata::Orientation {
    use image::ImageDecoder;
    image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_decoder().ok())
        .and_then(|mut dec| dec.orientation().ok())
        .unwrap_or(image::metadata::Orientation::NoTransforms)
}

/// Parse a `dim` (`"WxH"`) field out of server-provided BUD-08 `nip94` tags.
pub fn dim_from_nip94(nip94: &[Vec<String>]) -> Option<(u32, u32)> {
    let field = nip94
        .iter()
        .find(|tag| tag.first().map(String::as_str) == Some("dim"))?;
    let value = field.get(1)?;
    let (width, height) = value.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

/// Build a full BUD-10 `blossom:<sha256>.<ext>?xs=...&as=...&sz=...` URI for
/// any `MediaItem`.
pub fn build_blossom_uri(item: &MediaItem, owner_pubkey_hex: Option<&str>) -> Option<String> {
    let sha: Sha256Hash = item.sha256.parse().ok()?;
    let ext = extension_for_mime(&item.mime_type)
        .map(str::to_string)
        .or_else(|| {
            url::Url::parse(&item.url)
                .ok()
                .and_then(|u| {
                    u.path()
                        .rsplit('.')
                        .next()
                        .filter(|e| !e.contains('/') && e.len() <= 8)
                        .map(|e| e.to_ascii_lowercase())
                })
        })
        .unwrap_or_else(|| "bin".to_string());
    let mut uri = BlossomUri::new(sha, ext);
    let mut hosts = Vec::new();
    for raw in std::iter::once(&item.url).chain(item.mirrors.iter()) {
        if let Ok(u) = url::Url::parse(raw)
            && let Some(host) = u.host_str()
        {
            let h = host.to_ascii_lowercase();
            if !hosts.contains(&h) {
                hosts.push(h);
            }
        }
    }
    uri.servers = hosts;
    if let Some(pk_str) = owner_pubkey_hex
        && let Ok(pk) = PublicKey::from_hex(pk_str).or_else(|_| PublicKey::from_bech32(pk_str))
    {
        uri.authors.push(pk);
    }
    if item.size > 0 {
        uri.size = Some(item.size);
    }
    Some(uri.to_string())
}

/// Run a non-destructive BUD-06 `HEAD /upload` preflight check for one file
/// before sending any bytes (surfaces `413`, `415`, `402` quote, or `X-Reason`).
pub async fn preflight_upload_check(
    data: &[u8],
    content_type: &str,
    server_url: Option<&str>,
) -> PreflightCheckResult {
    let target = server_url
        .map(str::to_string)
        .unwrap_or_else(get_primary_server);
    let validated = match crate::utils::validation::validate_blossom_server_url(&target) {
        Ok(v) => v,
        Err(e) => {
            return PreflightCheckResult {
                server: target,
                status: PreflightStatus::Rejected { reason: e },
            };
        }
    };
    let Ok(url) = Url::parse(&validated) else {
        return PreflightCheckResult {
            server: validated,
            status: PreflightStatus::Rejected {
                reason: "Invalid server URL".to_string(),
            },
        };
    };
    let Ok(http) = crate::platform::http::http_client_cloned() else {
        return PreflightCheckResult {
            server: validated,
            status: PreflightStatus::Unsupported,
        };
    };
    let client = BlossomClient::with_client(url, http);
    let sha = Sha256Hash::hash(data);
    let signer = active_blossom_signer().ok();
    let opts = BlossomAuthorizationOptions {
        content: Some("Check upload requirements via nostr.blue".to_string()),
        expiration: Some(expiration_after_secs(300)),
        server_domains: super::auth::bud11_server_domain(&validated).map(|d| vec![d]),
        ..Default::default()
    };
    let status = match client
        .upload_requirements(
            sha,
            data.len() as u64,
            Some(content_type),
            Some(opts),
            signer.as_ref(),
        )
        .await
    {
        Ok(BlossomPreflight::Accepted) => PreflightStatus::Ready,
        Ok(BlossomPreflight::Unsupported) => PreflightStatus::Unsupported,
        Ok(BlossomPreflight::PaymentRequired(requests)) => {
            PreflightStatus::PaymentRequired { requests }
        }
        Err(e) => {
            let reason = e.to_string();
            if reason.contains(" 405 ") || reason.contains(" 501 ") {
                PreflightStatus::Unsupported
            } else {
                PreflightStatus::Rejected { reason }
            }
        }
    };
    PreflightCheckResult {
        server: validated,
        status,
    }
}

/// Upload an image to Blossom with optional compression, returning full [`UploadedMediaMeta`].
pub async fn upload_image_with_meta(
    data: Vec<u8>,
    content_type: String,
    quality: u8,
    server_url: Option<String>,
) -> Result<UploadedMediaMeta, String> {
    let mode = effective_optimization_mode();
    upload_file_with_options(
        data,
        content_type,
        if mode == BlossomOptimizationMode::RawOriginal {
            100
        } else {
            quality
        },
        server_url,
        mode,
    )
    .await
}

/// Upload any file with explicit `BlossomOptimizationMode` (powers `/blossom`'s
/// Server Optimize / Client Optimize / Raw Exact Bytes selector).
pub async fn upload_file_with_options(
    data: Vec<u8>,
    content_type: String,
    quality: u8,
    server_url: Option<String>,
    mode: BlossomOptimizationMode,
) -> Result<UploadedMediaMeta, String> {
    let generation = next_upload_gen();
    let mut progress_guard = UploadProgressGuard::new(generation);
    set_progress_if_gen_matches(generation, Some(0.0));
    if nostr_client::get_signer().is_none() {
        return Err("Not authenticated. Please sign in to upload media.".to_string());
    }
    set_progress_if_gen_matches(generation, Some(20.0));
    let original_sha256 = Some(hex::encode(Sha256::digest(&data)));
    let (final_data, final_ct, dim, blurhash, thumbhash) = match mode {
        BlossomOptimizationMode::RawOriginal => {
            let (d, bh, th) = extract_image_dim_and_hashes(&data, &content_type).await;
            (data, content_type, d, bh, th)
        }
        BlossomOptimizationMode::ServerBud05 | BlossomOptimizationMode::ClientLocal => {
            if content_type.to_ascii_lowercase().starts_with("image/") {
                let prepared = prepare_image_for_upload(data, content_type, quality).await?;
                (
                    prepared.final_data,
                    prepared.content_type,
                    prepared.dim,
                    prepared.blurhash,
                    prepared.thumbhash,
                )
            } else {
                let cleaned =
                    nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
                (cleaned, content_type, None, None, None)
            }
        }
    };

    set_progress_if_gen_matches(generation, Some(45.0));
    let mut result = upload_blob_with_auth(
        final_data,
        final_ct,
        "Upload media via nostr.blue".to_string(),
        45.0,
        server_url,
        generation,
        true,
        mode,
    )
    .await;
    if let Ok(meta) = result.as_mut() {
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

struct PreparedImageUpload {
    final_data: Vec<u8>,
    content_type: String,
    dim: Option<(u32, u32)>,
    blurhash: Option<String>,
    thumbhash: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
fn prepare_image_for_upload_sync(
    data: Vec<u8>,
    content_type: String,
    quality: u8,
) -> Result<PreparedImageUpload, String> {
    if is_image_compressible(&content_type) {
        let orientation = read_exif_orientation(&data);
        let needs_reencode =
            quality < 100 || orientation != image::metadata::Orientation::NoTransforms;
        if needs_reencode {
            let effective_quality = if quality >= 100 { 95 } else { quality };
            let mut img = image::load_from_memory(&data)
                .map_err(|e| format!("Failed to load image: {e}"))?;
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
                    .map_err(|e| format!("PNG encoding failed: {e}"))?;
                "image/png".to_string()
            } else {
                let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                    &mut cursor,
                    effective_quality,
                );
                img.to_rgb8()
                    .write_with_encoder(encoder)
                    .map_err(|e| format!("JPEG encoding failed: {e}"))?;
                "image/jpeg".to_string()
            };
            return Ok(PreparedImageUpload {
                final_data: encoded,
                content_type: final_content_type,
                dim: Some(dim),
                blurhash,
                thumbhash,
            });
        }
        let final_data =
            nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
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
            dim,
            blurhash,
            thumbhash,
        });
    }

    let final_data = nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
    let dim = sniff_dimensions(&final_data);
    Ok(PreparedImageUpload {
        final_data,
        content_type,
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
    #[cfg(all(not(feature = "native"), not(target_arch = "wasm32")))]
    {
        prepare_image_for_upload_sync(data, content_type, quality)
    }
    #[cfg(target_arch = "wasm32")]
    {
        if is_image_compressible(&content_type) {
            let needs_reencode =
                quality < 100 || jpeg_has_non_identity_exif_orientation(&data);
            if needs_reencode {
                let reencoded = crate::platform::web_image::reencode_image_for_upload(
                    &data,
                    &content_type,
                    MAX_COMPRESSED_EDGE_PX,
                    quality,
                )
                .await?;
                let (blurhash, thumbhash) =
                    encode_placeholders_from_rgba(&reencoded.thumb64, &reencoded.thumb32);
                return Ok(PreparedImageUpload {
                    final_data: reencoded.bytes,
                    content_type: reencoded.content_type,
                    dim: Some(reencoded.dim),
                    blurhash,
                    thumbhash,
                });
            }
            let final_data =
                nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
            let (dim, blurhash, thumbhash) =
                extract_image_dim_and_hashes(&final_data, &content_type).await;
            return Ok(PreparedImageUpload {
                final_data,
                content_type,
                dim,
                blurhash,
                thumbhash,
            });
        }
        let final_data =
            nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
        let (dim, _, _) = extract_image_dim_and_hashes(&final_data, &content_type).await;
        Ok(PreparedImageUpload {
            final_data,
            content_type,
            dim,
            blurhash: None,
            thumbhash: None,
        })
    }
}

fn effective_optimization_mode() -> BlossomOptimizationMode {
    if !*MEDIA_OPTIMIZATION_ENABLED.peek() {
        return BlossomOptimizationMode::RawOriginal;
    }
    BLOSSOM_PREFS.peek().optimization_mode
}

fn is_user_or_auth_abort(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("upload cancelled")
        || lower.contains("user rejected")
        || lower.contains("user denied")
        || lower.contains("signer rejected")
}

fn media_eligible(content_type: &str) -> bool {
    let ct = content_type.to_lowercase();
    (ct.starts_with("image/") && !is_image_compressible(&ct)) || ct.starts_with("video/")
}

fn is_definitive_rejection(message: &str) -> bool {
    [" 400 ", " 411 ", " 413 ", " 415 "]
        .iter()
        .any(|code| message.contains(code))
}

async fn payment_flow(
    server: &Url,
    sha256: &Sha256Hash,
    requests: Vec<BlossomPaymentRequest>,
    operation: PaymentOperation,
) -> Result<Option<BlossomPaymentProof>, String> {
    let origin = blossom_payment::canonical_origin(server);
    let sha_hex = sha256.to_string();
    let prompt = blossom_payment::PaymentPrompt {
        server: origin.clone(),
        sha256: sha_hex.clone(),
        requests,
        reason: None,
        operation,
        cursor: None,
    };
    if !blossom_payment::prompt_for_payment(prompt) {
        return Err("server re-requested payment after a proof (pay-loop refused)".to_string());
    }
    Ok(blossom_payment::wait_for_proof(&origin, &sha_hex, operation, None).await)
}

fn clear_paid_operation(server: &Url, sha256: &Sha256Hash, operation: PaymentOperation) {
    let origin = blossom_payment::canonical_origin(server);
    blossom_payment::clear_answered_prompt(&origin, &sha256.to_string(), operation, None);
}

/// Best-effort BUD-13 (`POST /<sha256>`) → BUD-04 (`PUT /mirror`) background
/// auto-mirroring reusing the pre-signed multi-server BUD-11 `upload` header
/// (so even remote NIP-07/NIP-46/NIP-55 signers require ZERO extra prompts!).
fn spawn_auto_mirror_to_backups(
    sha256: String,
    source_url: String,
    mime_type: String,
    size: u64,
    backup_servers: Vec<String>,
    pre_signed_auth: Option<reqwest::header::HeaderValue>,
) {
    if backup_servers.is_empty()
        || !crate::stores::settings_store::SETTINGS.peek().blossom_auto_mirror
    {
        return;
    }
    if pre_signed_auth.is_none() && !crate::stores::signer::is_active_signer_local() {
        return;
    }
    let session_gen = auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("blossom_auto_mirror", async move {
        let Ok(hash) = sha256.parse::<Sha256Hash>() else {
            return;
        };
        let mut sources = vec![source_url.clone()];
        let owner_pk = auth_store::get_pubkey();
        let synthetic = MediaItem {
            sha256: sha256.clone(),
            mime_type: mime_type.clone(),
            url: source_url.clone(),
            size,
            uploaded: crate::platform::timestamp::now_secs(),
            mirrors: Vec::new(),
            presence: Vec::new(),
            nip94: Vec::new(),
            magnet: None,
            infohash: None,
            ipfs: None,
            is_encrypted: false,
            hls_segments: super::references::get_cached_hls_segments(&sha256).unwrap_or_default(),
        };
        if let Some(uri) = build_blossom_uri(&synthetic, owner_pk.as_deref()) {
            sources.push(uri);
        }

        for backup in backup_servers.into_iter().take(3) {
            if !auth_store::session_current(session_gen) {
                return;
            }
            match mirror_to_single_server_inner(
                hash,
                &sources,
                &source_url,
                &mime_type,
                size,
                &backup,
                pre_signed_auth.clone(),
                false,
            )
            .await
            {
                Ok(mirrored_url) => {
                    log::info!("Auto-mirrored {} to {}", sha256, mirrored_url);
                    set_presence_in_place(
                        &sha256,
                        &backup,
                        BlobPresenceState::Present { sunset: None },
                        Some(mirrored_url),
                    );
                }
                Err(e) => {
                    log::debug!("Auto-mirror to {} skipped/failed: {}", backup, e);
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn upload_blob_with_auth(
    data: Vec<u8>,
    content_type: String,
    auth_content: String,
    start_progress: f32,
    server_url: Option<String>,
    generation: u32,
    allow_auto_mirror: bool,
    mode: BlossomOptimizationMode,
) -> Result<UploadedMediaMeta, String> {
    let mut progress_guard = UploadProgressGuard::new(generation);
    let adapter = active_blossom_signer()?;
    set_progress_if_gen_matches(generation, Some(start_progress));
    let explicit_server = server_url.is_some();

    let mut candidate_servers: Vec<String> = match server_url {
        Some(explicit) => vec![explicit],
        None => {
            let mut list = Vec::new();
            // BUD-05: if a trusted processing server is configured and this is
            // media-eligible under ServerBud05, prioritize it first.
            if mode == BlossomOptimizationMode::ServerBud05
                && media_eligible(&content_type)
                && let Some(trusted) = BLOSSOM_PREFS.peek().trusted_media_server.clone()
            {
                list.push(trusted);
            }
            let primary = get_primary_server();
            if !list.iter().any(|s| s.eq_ignore_ascii_case(&primary)) {
                list.push(primary);
            }
            for s in get_servers() {
                if !list.iter().any(|existing| existing.eq_ignore_ascii_case(&s)) {
                    list.push(s);
                }
            }
            // De-prioritize servers known to be offline from recent probes.
            list.sort_compact_by_key(|s| is_server_known_offline(s));
            list
        }
    };
    if candidate_servers.is_empty() {
        candidate_servers.push(DEFAULT_SERVER.to_string());
    }

    let shared_data: bytes::Bytes = data.into();
    let sha256 = Sha256Hash::hash(&shared_data);

    // BUD-11 single-sign optimization: sign ONE multi-server `upload` token
    // covering all configured servers when uploading raw/exact bytes so
    // failover + BUD-13 mirroring needs only 1 signature prompt per file!
    let pre_signed_upload_auth = if allow_auto_mirror
        && candidate_servers.len() > 1
        && !(mode == BlossomOptimizationMode::ServerBud05 && media_eligible(&content_type))
    {
        sign_multi_server_upload_header(sha256, &candidate_servers, &auth_content)
            .await
            .ok()
    } else {
        None
    };

    let auth_options = BlossomAuthorizationOptions {
        content: Some(auth_content),
        expiration: Some(expiration_after_secs(600)),
        pre_signed_auth: pre_signed_upload_auth.clone(),
        ..Default::default()
    };

    let mut last_err = "No valid Blossom server configured".to_string();
    let mut succeeded: Option<(BlobDescriptor, UploadPath)> = None;
    for (idx, candidate) in candidate_servers.iter().enumerate() {
        let validated = match crate::utils::validation::validate_blossom_server_url(candidate) {
            Ok(v) => v,
            Err(e) => {
                last_err = format!("Unsafe Blossom server URL: {e}");
                if explicit_server {
                    return Err(last_err);
                }
                continue;
            }
        };
        let url = match Url::parse(&validated) {
            Ok(u) => u,
            Err(e) => {
                last_err = format!("Invalid server URL: {e}");
                if explicit_server {
                    return Err(last_err);
                }
                continue;
            }
        };
        log::info!(
            "Uploading {} bytes to {} (server {}/{})",
            shared_data.len(),
            validated,
            idx + 1,
            candidate_servers.len()
        );
        set_progress_if_gen_matches(generation, Some(start_progress + 25.0));
        let mut server_auth_opts = auth_options.clone();
        if server_auth_opts.pre_signed_auth.is_none() {
            server_auth_opts.server_domains =
                super::auth::bud11_server_domain(&validated).map(|d| vec![d]);
        }
        match upload_pipeline(
            &adapter,
            shared_data.clone(),
            Some(content_type.clone()),
            server_auth_opts,
            &url,
            mode,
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
                log::warn!("Blossom upload to {validated} failed ({e}); trying next server");
            }
        }
    }

    let (descriptor, path) = succeeded.ok_or(last_err)?;
    if descriptor.mime_type.to_ascii_lowercase().contains("mpegurl")
        || descriptor.url.as_str().to_ascii_lowercase().ends_with(".m3u8")
    {
        let segments = super::references::cache_hls_segments_from_bytes(
            &descriptor.sha256.to_string(),
            &shared_data,
        );
        if !segments.is_empty() {
            let sha_hex = descriptor.sha256.to_string();
            MEDIA_ITEMS.with_mut(|items| {
                for item in items.iter_mut() {
                    if item.sha256.eq_ignore_ascii_case(&sha_hex) {
                        item.hls_segments = segments.clone();
                    }
                }
            });
        }
    }
    set_progress_if_gen_matches(generation, Some(100.0));
    progress_guard.disarm();
    spawn(async move {
        crate::platform::timer::sleep_ms(1000).await;
        clear_progress_if_gen_matches(generation);
    });

    if allow_auto_mirror && !explicit_server && candidate_servers.len() > 1 {
        let primary_origin = get_url_origin(descriptor.url.as_str());
        let backups: Vec<String> = get_servers()
            .into_iter()
            .filter(|s| get_url_origin(s) != primary_origin)
            .collect();
        // Reuse the pre-signed upload token only if the hash wasn't transformed by BUD-05.
        let reusable_auth = if path != UploadPath::Media && descriptor.sha256 == sha256 {
            pre_signed_upload_auth
        } else {
            None
        };
        spawn_auto_mirror_to_backups(
            descriptor.sha256.to_string(),
            descriptor.url.to_string(),
            descriptor.mime_type.clone(),
            descriptor.size,
            backups,
            reusable_auth,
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
            .map(|tag| tag.as_slice().iter().map(|v| v.to_string()).collect())
            .collect(),
        path,
    })
}

async fn upload_pipeline<T>(
    signer: &T,
    data: bytes::Bytes,
    content_type: Option<String>,
    auth_options: BlossomAuthorizationOptions,
    server: &Url,
    mode: BlossomOptimizationMode,
) -> Result<(BlobDescriptor, UploadPath), String>
where
    T: nostr::key::AsyncGetPublicKey + nostr::event::AsyncSignEvent,
{
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(server.clone(), http);
    let sha256 = Sha256Hash::hash(&data);
    let size = data.len() as u64;
    let ct = content_type.clone();
    let cached_caps = get_server_health(server.as_str()).map(|h| h.capabilities);

    // 1. Owned BUD-01 dedupe: skip upload when already owned on this exact server
    //    AND `HEAD /<sha256>` confirms matching Content-Length.
    let sha_hex = sha256.to_string();
    let server_prefix = server.as_str().trim_end_matches('/');
    let already_owned_on_server = MEDIA_ITEMS.peek().iter().any(|item| {
        item.sha256.eq_ignore_ascii_case(&sha_hex)
            && (item.url.trim_end_matches('/').starts_with(server_prefix)
                || item
                    .mirrors
                    .iter()
                    .any(|m| m.trim_end_matches('/').starts_with(server_prefix)))
    });
    if already_owned_on_server
        && let Ok(Some(remote_len)) = client
            .has_blob_with_size(sha256, None, None::<&nostr::key::Keys>)
            .await
        && remote_len == size
    {
        let mut existing = server.clone();
        let path = match ct.as_deref().and_then(extension_for_mime) {
            Some(ext) => format!("{sha256}.{ext}"),
            None => sha256.to_string(),
        };
        existing.set_path(&path);
        return Ok((
            BlobDescriptor {
                url: existing,
                sha256,
                size,
                mime_type: ct.unwrap_or_else(|| "application/octet-stream".to_string()),
                uploaded: Timestamp::from_secs(crate::platform::timestamp::now_secs()),
                nip94: None,
                magnet: None,
                infohash: None,
                ipfs: None,
            },
            UploadPath::Dedupe,
        ));
    }

    // 2. BUD-05 server-side optimization when mode == ServerBud05 & media_eligible.
    let mut media_proof = None;
    let try_media = mode == BlossomOptimizationMode::ServerBud05
        && ct.as_deref().is_some_and(media_eligible)
        && cached_caps
            .as_ref()
            .is_none_or(|c| !c.probed_options || c.bud05_put_media);
    if try_media {
        let mut media_auth = auth_options.clone();
        // Media endpoint uses `t=media` (cannot reuse `t=upload` pre_signed_auth).
        media_auth.pre_signed_auth = None;
        if let Ok(BlossomPreflight::PaymentRequired(requests)) = client
            .media_requirements(
                sha256,
                size,
                content_type.as_deref(),
                Some(media_auth.clone()),
                Some(signer),
            )
            .await
        {
            match payment_flow(server, &sha256, requests, PaymentOperation::Media).await? {
                Some(proof) => media_proof = Some(proof),
                None => return upload_cancelled(),
            }
        }
        match client
            .upload_media_or_402(
                data.clone(),
                content_type.clone(),
                Some(media_auth.clone()),
                Some(signer),
                media_proof.as_ref(),
            )
            .await
        {
            Ok(BlossomTransferOutcome::Ok(descriptor)) => {
                if media_proof.take().is_some() {
                    clear_paid_operation(server, &sha256, PaymentOperation::Media);
                }
                return Ok((descriptor, UploadPath::Media));
            }
            Ok(BlossomTransferOutcome::PaymentRequired(requests)) => {
                if let Some(prev) = media_proof.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&prev).await;
                }
                match payment_flow(server, &sha256, requests, PaymentOperation::Media).await? {
                    Some(proof) => match client
                        .upload_media(
                            data.clone(),
                            content_type.clone(),
                            Some(media_auth),
                            Some(signer),
                            Some(&proof),
                        )
                        .await
                    {
                        Ok(descriptor) => {
                            clear_paid_operation(server, &sha256, PaymentOperation::Media);
                            return Ok((descriptor, UploadPath::Media));
                        }
                        Err(e) => {
                            log::info!(
                                "BUD-05 /media paid retry failed ({e}); reclaiming proof before /upload fallback"
                            );
                            blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                        }
                    },
                    None => return upload_cancelled(),
                }
            }
            Err(e) => {
                if let Some(prev) = media_proof.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&prev).await;
                }
                log::info!("BUD-05 /media unavailable ({e}); falling back to upload");
            }
        }
        // Defensive guarantee: never carry any `/media` bearer proof into `/upload`.
        if let Some(prev) = media_proof.take() {
            blossom_payment::reclaim_unspent_cashu_proof(&prev).await;
        }
    }

    // 3. BUD-06 preflight for upload: fail fast on definitive 4xx rejections.
    let mut upload_proof = None;
    let should_preflight = cached_caps
        .as_ref()
        .is_none_or(|c| !c.probed_options || c.bud06_head_upload);
    if should_preflight {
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
            Ok(BlossomPreflight::PaymentRequired(requests)) => {
                match payment_flow(server, &sha256, requests, PaymentOperation::Upload).await {
                    Ok(Some(proof)) => {
                        upload_proof = Some(proof);
                    }
                    Ok(None) => return upload_cancelled(),
                    Err(e) => return Err(e),
                }
            }
            Ok(_) => {}
            Err(e) => {
                let message = e.to_string();
                if is_definitive_rejection(&message) {
                    return Err(message);
                }
            }
        }
    }

    // 4. Prefer BUD-13 `PUT /<sha256>` when advertised by BUD-01 OPTIONS,
    //    falling back cleanly to BUD-02 `PUT /upload`.
    let prefer_bud13 = cached_caps
        .as_ref()
        .is_some_and(|c| c.probed_options && c.bud13_put_hash);
    if prefer_bud13 {
        match client
            .upload_blob_at_hash_or_402(
                sha256,
                data.clone(),
                content_type.clone(),
                Some(auth_options.clone()),
                Some(signer),
                upload_proof.as_ref(),
            )
            .await
        {
            Ok(BlossomUploadOutcome::Uploaded(desc)) => {
                if upload_proof.take().is_some() {
                    clear_paid_operation(server, &sha256, PaymentOperation::Upload);
                }
                return Ok((desc, UploadPath::Upload));
            }
            Ok(BlossomUploadOutcome::PaymentRequired(requests)) => {
                if let Some(prev) = upload_proof.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&prev).await;
                }
                match payment_flow(server, &sha256, requests, PaymentOperation::Upload).await? {
                    Some(proof) => match client
                        .upload_blob_at_hash_or_402(
                            sha256,
                            data,
                            content_type,
                            Some(auth_options),
                            Some(signer),
                            Some(&proof),
                        )
                        .await
                    {
                        Ok(BlossomUploadOutcome::Uploaded(desc)) => {
                            clear_paid_operation(server, &sha256, PaymentOperation::Upload);
                            return Ok((desc, UploadPath::Upload));
                        }
                        Ok(BlossomUploadOutcome::PaymentRequired(_)) => {
                            blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                            return Err("Server requested payment twice".to_string());
                        }
                        Err(e) => {
                            blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                            return Err(e.to_string());
                        }
                    },
                    None => return upload_cancelled(),
                }
            }
            Err(e) => {
                log::info!("BUD-13 PUT /<sha256> failed ({e}); falling back to BUD-02 PUT /upload");
            }
        }
    }

    // BUD-02 `PUT /upload` with inline 402 handling.
    match client
        .upload_blob_with_payment_or_402(
            data.clone(),
            content_type.clone(),
            Some(auth_options.clone()),
            Some(signer),
            upload_proof.as_ref(),
        )
        .await
    {
        Ok(BlossomUploadOutcome::Uploaded(descriptor)) => {
            if upload_proof.take().is_some() {
                clear_paid_operation(server, &sha256, PaymentOperation::Upload);
            }
            Ok((descriptor, UploadPath::Upload))
        }
        Ok(BlossomUploadOutcome::PaymentRequired(requests)) => {
            if let Some(prev) = upload_proof.take() {
                blossom_payment::reclaim_unspent_cashu_proof(&prev).await;
            }
            match payment_flow(server, &sha256, requests, PaymentOperation::Upload).await? {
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
                    Ok(descriptor) => {
                        clear_paid_operation(server, &sha256, PaymentOperation::Upload);
                        Ok((descriptor, UploadPath::Upload))
                    }
                    Err(e) => {
                        blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                        Err(e.to_string())
                    }
                },
                None => upload_cancelled(),
            }
        }
        Err(e) => {
            if let Some(prev) = upload_proof.take() {
                blossom_payment::reclaim_unspent_cashu_proof(&prev).await;
            }
            Err(e.to_string())
        }
    }
}

fn upload_cancelled<T>() -> Result<T, String> {
    Err("payment required — upload cancelled".to_string())
}

/// Upload audio to Blossom (metadata stripped, no lossy re-encoding).
pub async fn upload_audio(
    data: Vec<u8>,
    content_type: String,
    server_url: Option<String>,
) -> Result<String, String> {
    let generation = next_upload_gen();
    let mut progress_guard = UploadProgressGuard::new(generation);
    let data = nostrblue_protocol::media_strip::strip_media_metadata(&data, &content_type);
    set_progress_if_gen_matches(generation, Some(0.0));
    let result = upload_blob_with_auth(
        data,
        content_type,
        "Upload voice message via nostr.blue".to_string(),
        25.0,
        server_url,
        generation,
        true,
        BlossomOptimizationMode::ClientLocal,
    )
    .await;
    if result.is_ok() {
        progress_guard.disarm();
    }
    result.map(|meta| meta.url)
}

/// Upload any file to Blossom.
#[cfg_attr(not(feature = "code_hosting"), allow(dead_code))]
pub async fn upload_file(
    data: Vec<u8>,
    content_type: String,
    server_url: Option<String>,
) -> Result<String, String> {
    upload_file_with_meta(data, content_type, server_url)
        .await
        .map(|meta| meta.url)
}

/// [`upload_file`] variant returning full [`UploadedMediaMeta`].
pub async fn upload_file_with_meta(
    data: Vec<u8>,
    content_type: String,
    server_url: Option<String>,
) -> Result<UploadedMediaMeta, String> {
    upload_file_with_options(
        data,
        content_type,
        100,
        server_url,
        effective_optimization_mode(),
    )
    .await
}

/// Upload already-encrypted ciphertext bytes verbatim as `application/octet-stream`.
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
        BlossomOptimizationMode::RawOriginal,
    )
    .await?;
    progress_guard.disarm();
    Ok(meta.url)
}

/// Upload a raw blob signed with an explicit keypair (per-trade / ephemeral isolation).
pub async fn upload_raw_blob_with_signer(
    data: Vec<u8>,
    content_type: String,
    server_url: Option<String>,
    signer: &nostr::key::Keys,
) -> Result<String, String> {
    let server_url = server_url.unwrap_or_else(get_primary_server);
    let server_url = crate::utils::validation::validate_blossom_server_url(&server_url)
        .map_err(|e| format!("Unsafe Blossom server URL: {e}"))?;
    let url = Url::parse(&server_url).map_err(|e| format!("Invalid server URL: {e}"))?;
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(url, http);
    let auth_options = Some(BlossomAuthorizationOptions {
        content: Some("Upload encrypted attachment via nostr.blue".to_string()),
        expiration: Some(expiration_after_secs(600)),
        server_domains: super::auth::bud11_server_domain(&server_url).map(|d| vec![d]),
        ..Default::default()
    });
    let descriptor = client
        .upload_blob(data.into(), Some(content_type), auth_options, Some(signer))
        .await
        .map_err(|e| format!("Upload failed: {e}"))?;
    Ok(descriptor.url.to_string())
}

/// Upload encrypted ciphertext using a caller-supplied ephemeral/dedicated keypair
/// (e.g., throw-away keys for encrypted media / external ratchet trees, or the
/// component-embedded `image_upload_key` for `0x8002` encrypted group avatars).
pub async fn upload_encrypted_blob_with_keys(
    ciphertext: Vec<u8>,
    upload_keys: &nostr::key::Keys,
    preferred_server: Option<String>,
) -> Result<String, String> {
    let mut candidates: Vec<String> = Vec::new();
    let mut push_unique = |raw: String| {
        if let Ok(valid) = crate::utils::validation::validate_blossom_server_url(&raw)
            && !candidates.contains(&valid)
        {
            candidates.push(valid);
        }
    };
    if let Some(pref) = preferred_server {
        push_unique(pref);
    }
    for s in get_servers() {
        push_unique(s);
    }
    push_unique(DEFAULT_SERVER.to_string());
    if candidates.is_empty() {
        return Err("No valid HTTPS Blossom servers configured".to_string());
    }
    let mut last_err = String::new();
    for server in candidates {
        match upload_raw_blob_with_signer(
            ciphertext.clone(),
            "application/octet-stream".to_string(),
            Some(server.clone()),
            upload_keys,
        )
        .await
        {
            Ok(url) if crate::utils::validation::is_public_media_url(&url) => return Ok(url),
            Ok(bad_url) => last_err = format!("Server {server} returned non-public URL: {bad_url}"),
            Err(e) => last_err = e,
        }
    }
    Err(format!(
        "Encrypted upload failed on all Blossom servers: {last_err}"
    ))
}

/// Upload encrypted ciphertext using a one-time throw-away keypair.
pub async fn upload_encrypted_blob_ephemeral(
    ciphertext: Vec<u8>,
    preferred_server: Option<String>,
) -> Result<String, String> {
    let ephemeral_keys = nostr::key::Keys::generate();
    upload_encrypted_blob_with_keys(ciphertext, &ephemeral_keys, preferred_server).await
}

/// Download a blob from a Blossom URL (simple wrapper).
#[cfg_attr(not(feature = "mostro"), allow(dead_code))]
pub async fn download_blob(url: &str) -> Result<Vec<u8>, String> {
    download_blob_checked(url, None).await
}

async fn send_public_blob_get(
    client: &reqwest::Client,
    url: &str,
    expected_sha256: Option<&str>,
) -> Result<reqwest::Response, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let parsed_url = Url::parse(url).map_err(|e| format!("invalid download URL: {e}"))?;
        let redirect_sha = expected_sha256
            .and_then(|s| s.parse::<Sha256Hash>().ok())
            .or_else(|| nostr_blossom::bud03::extract_sha256(parsed_url.path()));
        if let Some(sha) = redirect_sha {
            return nostr_blossom::client::send_following_same_hash_redirects(
                client,
                reqwest::Method::GET,
                parsed_url,
                reqwest::header::HeaderMap::new(),
                sha,
                Some(nostr_blossom::client::BLOB_FETCH_TIMEOUT),
            )
            .await
            .map_err(|e| format!("download failed: {e}"));
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = expected_sha256;
    client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download failed: {e}"))
}

/// Matches MIP-04 & Mostro encrypted attachment ceiling (25 MiB plaintext + 12B nonce + 16B AEAD tag).
const MAX_CHECKED_BLOB_BYTES: usize = 25 * 1024 * 1024 + 28;

/// Enforce the checked blob download ceiling (`MAX_CHECKED_BLOB_BYTES`) across
/// both unauthenticated fetches and HTTP 402 paid fallback downloads.
fn enforce_checked_blob_size_cap(bytes: Vec<u8>, max_bytes: usize) -> Result<Vec<u8>, String> {
    if bytes.len() > max_bytes {
        return Err(format!(
            "Downloaded blob exceeds the {max_bytes}-byte limit ({} bytes)",
            bytes.len()
        ));
    }
    Ok(bytes)
}

/// Download a public Blossom blob WITHOUT ever attaching a BUD-11
/// `Authorization: Nostr` header or triggering HTTP 402 payment/signer flows.
///
/// Enforces public-media URL validation, bounded response reading, optional
/// Local Blossom Cache (`http://127.0.0.1:24242`) lookup, and SHA-256
/// verification when `expected_sha256` is supplied. Non-2xx responses
/// (including `402 Payment Required`) return an error immediately without
/// prompting or exposing the user's Nostr identity to untrusted Blossom hosts.
pub async fn download_public_blob_unauthenticated(
    url: &str,
    expected_sha256: Option<&str>,
) -> Result<Vec<u8>, String> {
    if !crate::utils::validation::is_public_media_url(url) {
        return Err("Refusing to download from a non-public URL".to_string());
    }
    let client = crate::platform::http::http_client().map_err(|e| format!("http client: {e}"))?;
    let max_bytes: usize = MAX_CHECKED_BLOB_BYTES;

    // Try Local Blossom Cache (`http://127.0.0.1:24242`) first when available.
    if let Some(expected) = expected_sha256
        && is_local_cache_available()
        && let Some(local_url) = build_local_cache_url(expected, None, &[], &[])
        && let Ok(resp) = client.get(&local_url).send().await
        && resp.status().is_success()
        && let Ok(bytes) =
            crate::platform::http::read_response_bytes_bounded(resp, max_bytes).await
        && calculate_sha256(&bytes).eq_ignore_ascii_case(expected)
    {
        return Ok(bytes);
    }

    let resp = send_public_blob_get(&client, url, expected_sha256).await?;
    if !resp.status().is_success() {
        return Err(format!("download HTTP {}", resp.status()));
    }
    let bytes = crate::platform::http::read_response_bytes_bounded(resp, max_bytes).await?;
    if let Some(expected) = expected_sha256 {
        let actual = calculate_sha256(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "Downloaded blob is not the requested one (expected {expected}, got {actual})"
            ));
        }
    }
    Ok(bytes)
}

/// Download a blob, trying Local Blossom Cache (`127.0.0.1:24242`) first when
/// available, then falling back to the public HTTPS URL with SHA-256 verification.
pub async fn download_blob_checked(
    url: &str,
    expected_sha256: Option<&str>,
) -> Result<Vec<u8>, String> {
    if !crate::utils::validation::is_public_media_url(url) {
        return Err("Refusing to download from a non-public URL".to_string());
    }
    let client = crate::platform::http::http_client().map_err(|e| format!("http client: {e}"))?;
    let max_bytes: usize = MAX_CHECKED_BLOB_BYTES;

    // Try Local Blossom Cache (`http://127.0.0.1:24242`) first when available.
    if let Some(expected) = expected_sha256
        && is_local_cache_available()
        && let Some(local_url) = build_local_cache_url(expected, None, &[], &[])
        && let Ok(resp) = client.get(&local_url).send().await
        && resp.status().is_success()
        && let Ok(bytes) =
            crate::platform::http::read_response_bytes_bounded(resp, max_bytes).await
        && calculate_sha256(&bytes).eq_ignore_ascii_case(expected)
    {
        return Ok(bytes);
    }

    let resp = send_public_blob_get(&client, url, expected_sha256).await?;
    if resp.status() == reqwest::StatusCode::PAYMENT_REQUIRED
        && let Some(expected) = expected_sha256
        && let Ok(parsed) = Url::parse(url)
    {
        let origin = blossom_payment::canonical_origin(&parsed);
        return download_blob_with_payment_bounded(&origin, expected, max_bytes).await;
    }
    if !resp.status().is_success() {
        return Err(format!("download HTTP {}", resp.status()));
    }
    let bytes = crate::platform::http::read_response_bytes_bounded(resp, max_bytes).await?;
    if let Some(expected) = expected_sha256 {
        let actual = calculate_sha256(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "Downloaded blob is not the requested one (expected {expected}, got {actual})"
            ));
        }
    }
    Ok(bytes)
}

/// Download a blob via `BlossomClient::get_blob_with_payment_or_402`,
/// seamlessly surfacing the BUD-07 payment modal if the server returns `402`.
pub async fn download_blob_with_payment(
    server_url: &str,
    sha256_hex: &str,
) -> Result<Vec<u8>, String> {
    download_blob_with_payment_bounded(server_url, sha256_hex, MAX_CHECKED_BLOB_BYTES).await
}

async fn download_blob_with_payment_bounded(
    server_url: &str,
    sha256_hex: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let validated = crate::utils::validation::validate_blossom_server_url(server_url)?;
    let url = Url::parse(&validated).map_err(|e| format!("Invalid server URL: {e}"))?;
    let sha: Sha256Hash = sha256_hex
        .parse()
        .map_err(|_| "Invalid SHA-256 hash".to_string())?;
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(url.clone(), http);
    let signer = active_blossom_signer().ok();
    let opts = BlossomAuthorizationOptions {
        content: Some("Download blob via nostr.blue".to_string()),
        expiration: Some(expiration_after_secs(300)),
        server_domains: super::auth::bud11_server_domain(&validated).map(|d| vec![d]),
        ..Default::default()
    };

    match client
        .get_blob_with_payment_or_402(sha, None, Some(opts.clone()), signer.as_ref(), None)
        .await
        .map_err(|e| e.to_string())?
    {
        BlossomTransferOutcome::Ok(bytes) => enforce_checked_blob_size_cap(bytes, max_bytes),
        BlossomTransferOutcome::PaymentRequired(requests) => {
            match payment_flow(&url, &sha, requests, PaymentOperation::Download).await? {
                Some(proof) => match client
                    .get_blob_with_payment(sha, None, Some(opts), signer.as_ref(), Some(&proof))
                    .await
                {
                    Ok(bytes) => {
                        clear_paid_operation(&url, &sha, PaymentOperation::Download);
                        enforce_checked_blob_size_cap(bytes, max_bytes)
                    }
                    Err(e) => {
                        blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                        Err(e.to_string())
                    }
                },
                None => Err("Payment required — download cancelled".to_string()),
            }
        }
    }
}

/// Delete a blob from a Blossom server using a caller-supplied ephemeral keypair
/// (e.g., condemned `0xF2E1` external ratchet-tree blobs signed by their per-blob
/// `upload_secret_key`).
pub async fn delete_blob_with_keys(
    sha256: &str,
    server_url: &str,
    upload_keys: &nostr::key::Keys,
) -> Result<(), String> {
    let validated = crate::utils::validation::validate_blossom_server_url(server_url)?;
    let url = Url::parse(&validated).map_err(|e| format!("Invalid server URL: {e}"))?;
    let sha: Sha256Hash = sha256
        .parse()
        .map_err(|_| "Invalid SHA-256 hash".to_string())?;
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(url, http);
    let opts = BlossomAuthorizationOptions {
        content: Some("Delete expired encrypted blob".to_string()),
        expiration: Some(expiration_after_secs(300)),
        server_domains: super::auth::bud11_server_domain(&validated).map(|d| vec![d]),
        ..Default::default()
    };
    client
        .delete_blob_with_payment(sha, Some(opts), upload_keys, None)
        .await
        .map_err(|e| format!("Blossom delete failed: {e}"))
}

/// Delete a blob from a single specific Blossom server (BUD-12 + BUD-07 402 +
/// strict single-server BUD-11 token scoping).
pub async fn delete_file_from_server(sha256: &str, server_url: &str) -> Result<(), String> {
    let validated = crate::utils::validation::validate_blossom_server_url(server_url)?;
    let url = Url::parse(&validated).map_err(|e| format!("Invalid server URL: {e}"))?;
    let sha: Sha256Hash = sha256
        .parse()
        .map_err(|_| "Invalid SHA-256 hash".to_string())?;
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(url.clone(), http);
    let signer = active_blossom_signer()?;
    let opts = BlossomAuthorizationOptions {
        content: Some("Delete file via nostr.blue".to_string()),
        expiration: Some(expiration_after_secs(300)),
        ..Default::default()
    };

    set_presence_in_place(sha256, &validated, BlobPresenceState::Pending, None);
    let res = match client
        .delete_blob_with_payment_or_402(sha, Some(opts.clone()), &signer, None)
        .await
    {
        Ok(BlossomTransferOutcome::Ok(())) => Ok(()),
        Ok(BlossomTransferOutcome::PaymentRequired(requests)) => {
            match payment_flow(&url, &sha, requests, PaymentOperation::Delete).await? {
                Some(proof) => match client
                    .delete_blob_with_payment(sha, Some(opts), &signer, Some(&proof))
                    .await
                {
                    Ok(()) => {
                        clear_paid_operation(&url, &sha, PaymentOperation::Delete);
                        Ok(())
                    }
                    Err(e) => {
                        blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                        Err(e.to_string())
                    }
                },
                None => Err("Payment required — delete cancelled".to_string()),
            }
        }
        Err(e) => Err(e.to_string()),
    };

    match res {
        Ok(()) => {
            set_presence_in_place(sha256, &validated, BlobPresenceState::Missing, None);
            // If blob is no longer present on ANY server, remove from MEDIA_ITEMS.
            let still_anywhere = MEDIA_ITEMS
                .peek()
                .iter()
                .find(|i| i.sha256.eq_ignore_ascii_case(sha256))
                .is_some_and(|i| {
                    i.presence
                        .iter()
                        .any(|p| matches!(p.state, BlobPresenceState::Present { .. }))
                });
            if !still_anywhere {
                MEDIA_ITEMS
                    .write()
                    .retain(|i| !i.sha256.eq_ignore_ascii_case(sha256));
            }
            Ok(())
        }
        Err(e) => {
            set_presence_in_place(
                sha256,
                &validated,
                BlobPresenceState::Failed(e.clone()),
                None,
            );
            Err(e)
        }
    }
}

/// Delete a single file from all configured servers where it is present.
pub async fn delete_file(sha256: &str) -> Result<(), String> {
    let servers = get_servers();
    if servers.is_empty() {
        return Err("No servers configured".to_string());
    }
    let mut success_count = 0usize;
    let mut last_error = String::new();
    for server in &servers {
        match delete_file_from_server(sha256, server).await {
            Ok(()) => success_count += 1,
            Err(e) => {
                log::warn!("Failed to delete {} from {}: {}", sha256, server, e);
                last_error = e;
            }
        }
    }
    if success_count > 0 {
        if success_count == servers.len() {
            MEDIA_ITEMS
                .write()
                .retain(|item| !item.sha256.eq_ignore_ascii_case(sha256));
        }
        Ok(())
    } else {
        Err(format!("Failed to delete from all servers: {last_error}"))
    }
}

/// Delete multiple files from all configured servers.
pub async fn delete_files(sha256_list: &[String]) -> Result<usize, String> {
    let mut deleted_count = 0;
    for sha256 in sha256_list {
        if delete_file(sha256).await.is_ok() {
            deleted_count += 1;
        }
    }
    Ok(deleted_count)
}

/// Mirror a single blob to one target server using the full 3-tier waterfall:
/// 1. **BUD-13 `POST /<sha256>`** (passing all healthy HTTPS sources + BUD-10 `blossom:` URI)
/// 2. **BUD-04 `PUT /mirror`** (legacy JSON body)
/// 3. **Mirror-or-Upload client fallback**: downloads verified bytes from source
///    and uploads via BUD-13 `PUT /<sha256>` / BUD-02 `PUT /upload`!
pub async fn mirror_file_to_server(item: &MediaItem, target_server: &str) -> Result<String, String> {
    if item.is_encrypted {
        return Err(
            "Refusing to mirror an encrypted private blob to a new public server".to_string(),
        );
    }
    let sha: Sha256Hash = item
        .sha256
        .parse()
        .map_err(|_| "Invalid SHA-256 hash".to_string())?;
    let mut sources: Vec<String> = vec![item.url.clone()];
    for m in &item.mirrors {
        if !sources.contains(m) {
            sources.push(m.clone());
        }
    }
    let owner_pk = auth_store::get_pubkey();
    if let Some(uri) = build_blossom_uri(item, owner_pk.as_deref()) {
        sources.push(uri);
    }

    set_presence_in_place(&item.sha256, target_server, BlobPresenceState::Pending, None);
    match mirror_to_single_server_inner(
        sha,
        &sources,
        &item.url,
        &item.mime_type,
        item.size,
        target_server,
        None,
        true,
    )
    .await
    {
        Ok(new_url) => {
            set_presence_in_place(
                &item.sha256,
                target_server,
                BlobPresenceState::Present { sunset: None },
                Some(new_url.clone()),
            );
            Ok(new_url)
        }
        Err(e) => {
            set_presence_in_place(
                &item.sha256,
                target_server,
                BlobPresenceState::Failed(e.clone()),
                None,
            );
            Err(e)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn mirror_to_single_server_inner(
    sha: Sha256Hash,
    sources: &[String],
    primary_source_url: &str,
    mime_type: &str,
    size: u64,
    target_server: &str,
    pre_signed_auth: Option<reqwest::header::HeaderValue>,
    allow_upload_fallback: bool,
) -> Result<String, String> {
    let validated = crate::utils::validation::validate_blossom_server_url(target_server)?;
    let url = Url::parse(&validated).map_err(|e| format!("Invalid target server URL: {e}"))?;
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(url.clone(), http);
    let signer = active_blossom_signer()?;
    let auth_opts = BlossomAuthorizationOptions {
        content: Some("Mirror file via nostr.blue".to_string()),
        expiration: Some(expiration_after_secs(600)),
        server_domains: super::auth::bud11_server_domain(&validated).map(|d| vec![d]),
        pre_signed_auth,
        ..Default::default()
    };

    let caps = get_server_health(&validated).map(|h| h.capabilities);

    // Tier 1: BUD-13 `POST /<sha256>` multi-source mirror (HTTPS + blossom: URI).
    let try_bud13 = caps
        .as_ref()
        .is_none_or(|c| !c.probed_options || c.bud13_post_mirror);
    if try_bud13 {
        match client
            .mirror_blob_at_hash_or_402(sha, sources, Some(auth_opts.clone()), Some(&signer), None)
            .await
        {
            Ok(BlossomTransferOutcome::Ok(desc)) => return Ok(desc.url.to_string()),
            Ok(BlossomTransferOutcome::PaymentRequired(requests)) => {
                match payment_flow(&url, &sha, requests, PaymentOperation::Mirror).await? {
                    Some(proof) => match client
                        .mirror_blob_at_hash_or_402(
                            sha,
                            sources,
                            Some(auth_opts.clone()),
                            Some(&signer),
                            Some(&proof),
                        )
                        .await
                    {
                        Ok(BlossomTransferOutcome::Ok(desc)) => {
                            clear_paid_operation(&url, &sha, PaymentOperation::Mirror);
                            return Ok(desc.url.to_string());
                        }
                        Ok(BlossomTransferOutcome::PaymentRequired(_)) => {
                            blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                            return Err("Server requested payment twice".to_string());
                        }
                        Err(e) => {
                            blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                            log::debug!("BUD-13 paid mirror failed on {validated}: {e}");
                        }
                    },
                    None => return Err("Payment required — mirror cancelled".to_string()),
                }
            }
            Err(e) => {
                log::debug!("BUD-13 POST /<sha256> unavailable on {validated} ({e}); trying BUD-04");
            }
        }
    }

    // Tier 2: BUD-04 `PUT /mirror` (legacy).
    let try_bud04 = caps
        .as_ref()
        .is_none_or(|c| !c.probed_options || c.bud04_put_mirror);
    if try_bud04
        && let Ok(source_url) = Url::parse(primary_source_url)
    {
        let stub = BlobDescriptor {
            url: source_url,
            sha256: sha,
            size,
            mime_type: mime_type.to_string(),
            uploaded: Timestamp::from_secs(crate::platform::timestamp::now_secs()),
            nip94: None,
            magnet: None,
            infohash: None,
            ipfs: None,
        };
        match client
            .mirror_blob_or_402(&stub, Some(auth_opts.clone()), Some(&signer), None)
            .await
        {
            Ok(BlossomTransferOutcome::Ok(desc)) => return Ok(desc.url.to_string()),
            Ok(BlossomTransferOutcome::PaymentRequired(requests)) => {
                match payment_flow(&url, &sha, requests, PaymentOperation::Mirror).await? {
                    Some(proof) => match client
                        .mirror_blob(&stub, Some(auth_opts.clone()), Some(&signer), Some(&proof))
                        .await
                    {
                        Ok(desc) => {
                            clear_paid_operation(&url, &sha, PaymentOperation::Mirror);
                            return Ok(desc.url.to_string());
                        }
                        Err(e) => {
                            blossom_payment::reclaim_unspent_cashu_proof(&proof).await;
                            log::debug!("BUD-04 paid mirror failed on {validated}: {e}");
                        }
                    },
                    None => return Err("Payment required — mirror cancelled".to_string()),
                }
            }
            Err(e) => {
                log::debug!("BUD-04 PUT /mirror failed on {validated} ({e})");
            }
        }
    }

    // Tier 3: Mirror-or-Upload client fallback (download verified bytes + PUT).
    if allow_upload_fallback {
        let sha_hex = sha.to_string();
        let bytes = download_blob_checked(primary_source_url, Some(&sha_hex)).await?;
        let (desc, _) = upload_pipeline(
            &signer,
            bytes.into(),
            Some(mime_type.to_string()),
            auth_opts,
            &url,
            BlossomOptimizationMode::RawOriginal,
        )
        .await?;
        return Ok(desc.url.to_string());
    }

    Err(format!("Mirroring failed on {validated}"))
}

/// BUD-09 dual blob report: builds a signed NIP-56 `kind 1984` event using
/// `nostr::nips::nip56::{Report, Nip56Tag}` with `["x", sha256, report]` +
/// optional `e` / `p` tags, submits it to every hosting Blossom server's
/// `PUT /report` endpoint (via `BlossomClient::report_blobs`), AND publishes
/// it to Nostr relays so trusted peers can blur/hide the reported blob.
pub async fn report_blob_dual(
    sha256: &str,
    report: Report,
    details: &str,
    hosting_servers: &[String],
    event_id: Option<EventId>,
    author_pubkey: Option<PublicKey>,
) -> Result<usize, String> {
    if !is_valid_sha256(sha256) {
        return Err("Invalid blob SHA-256 hash".to_string());
    }
    let mut tags: Vec<Tag> = vec![Tag::custom(
        "x",
        vec![sha256.to_ascii_lowercase(), report.as_str().to_string()],
    )];
    if let Some(id) = event_id {
        tags.push(Tag::from(Nip56Tag::Event {
            id,
            report: report.clone(),
        }));
    }
    if let Some(public_key) = author_pubkey {
        tags.push(Tag::from(Nip56Tag::PublicKey { public_key, report }));
    }
    let builder = EventBuilder::new(Kind::Reporting, details).tags(tags);
    let signed = sign_event_with_active_signer(builder).await?;

    let mut server_accepted = 0usize;
    let http = crate::platform::http::http_client_cloned()?;
    for srv in hosting_servers {
        if let Ok(valid) = crate::utils::validation::validate_blossom_server_url(srv)
            && let Ok(url) = Url::parse(&valid)
        {
            let client = BlossomClient::with_client(url, http.clone());
            if client.report_blobs(&signed).await.is_ok() {
                server_accepted += 1;
            }
        }
    }

    // Publish to Nostr relays per BUD-09 client recommendation.
    crate::stores::publish_queue::enqueue(
        signed,
        crate::stores::publish_queue::types::QueueEventType::Media,
        None,
        std::collections::HashMap::new(),
    )
    .await;

    Ok(server_accepted)
}

/// BUD-10 URI / HTTPS Blossom URL import tool: parses a `blossom:<sha256>.<ext>?...`
/// URI or Blossom HTTPS URL, mirrors it directly into the user's configured
/// servers (passing the `blossom:` URI natively to BUD-13 `POST /<sha256>`,
/// with verified client download + upload fallback), and refreshes inventory.
pub async fn import_blossom_uri(raw_input: &str) -> Result<String, String> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err("Enter a blossom: URI or Blossom HTTPS URL".to_string());
    }

    let (sha, sources, primary_http_url, mime_type, size_hint) =
        if trimmed.starts_with("blossom:") {
            let uri: BlossomUri = trimmed
                .parse()
                .map_err(|e| format!("Invalid blossom: URI: {e}"))?;
            let candidates = uri.candidate_urls([], []);
            let primary = candidates
                .first()
                .map(ToString::to_string)
                .ok_or("blossom: URI has no server hints; add ?xs=<server> or paste an HTTPS URL")?;
            let mime = crate::utils::media::mime_type_from_filename(&format!("f.{}", uri.extension))
                .to_string();
            let mut srcs = vec![trimmed.to_string()];
            for c in candidates {
                srcs.push(c.to_string());
            }
            (uri.sha256, srcs, primary, mime, uri.size.unwrap_or(0))
        } else {
            let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
            if parsed.scheme() != "https" && parsed.scheme() != "http" {
                return Err("URL must use https://, http://, or blossom:".to_string());
            }
            let sha = nostr_blossom::bud03::extract_sha256(parsed.path())
                .ok_or("URL path does not contain a 64-char SHA-256 Blossom hash")?;
            let mime = crate::utils::media::mime_type_from_filename(parsed.path()).to_string();
            (sha, vec![trimmed.to_string()], trimmed.to_string(), mime, 0)
        };

    let targets = get_servers();
    if targets.is_empty() {
        return Err("No configured Blossom servers".to_string());
    }
    let pre_signed = if targets.len() > 1 {
        sign_multi_server_upload_header(sha, &targets, "Import blob via nostr.blue")
            .await
            .ok()
    } else {
        None
    };

    let mut imported_url: Option<String> = None;
    let mut last_err = String::new();
    for target in &targets {
        match mirror_to_single_server_inner(
            sha,
            &sources,
            &primary_http_url,
            &mime_type,
            size_hint,
            target,
            pre_signed.clone(),
            true,
        )
        .await
        {
            Ok(url) => {
                if imported_url.is_none() {
                    imported_url = Some(url);
                }
            }
            Err(e) => last_err = e,
        }
    }

    if let Some(url) = imported_url {
        let _ = super::inventory::list_files().await;
        Ok(url)
    } else {
        Err(format!("Failed to import blob to your servers: {last_err}"))
    }
}

/// Import / migrate all blobs owned by the user on an external Blossom server
/// into their currently configured servers.
pub async fn import_from_external_server(
    external_server_url: &str,
) -> Result<ExternalImportSummary, String> {
    let validated = crate::utils::validation::validate_blossom_server_url(external_server_url)?;
    let url = Url::parse(&validated).map_err(|e| format!("Invalid server URL: {e}"))?;
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::from_bech32(&pubkey_str)
        .or_else(|_| PublicKey::from_hex(&pubkey_str))
        .map_err(|e| format!("Invalid pubkey: {e}"))?;
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(url, http);
    let list_opts = BlossomListOptions {
        limit: Some(500),
        ..Default::default()
    };

    // Try unauthenticated `/list` first (public servers return 200 without prompting the signer).
    let descriptors = match client
        .list_blobs_page(&pubkey, list_opts.clone(), None, None::<&nostr::key::Keys>, None)
        .await
    {
        Ok(list) => list,
        Err(_) => {
            let auth_header = super::auth::get_or_sign_multi_server_list_header(
                &pubkey.to_hex(),
                std::slice::from_ref(&validated),
            )
            .await?;
            let auth_opts = BlossomAuthorizationOptions {
                pre_signed_auth: Some(auth_header),
                ..Default::default()
            };
            client
                .list_blobs_page(&pubkey, list_opts, Some(auth_opts), None::<&nostr::key::Keys>, None)
                .await
                .map_err(|e| format!("Failed to list blobs on {validated}: {e}"))?
        }
    };

    let existing_hashes: HashSet<String> = MEDIA_ITEMS
        .peek()
        .iter()
        .map(|i| i.sha256.to_ascii_lowercase())
        .collect();
    let targets = get_servers();
    let mut summary = ExternalImportSummary {
        found: descriptors.len(),
        ..Default::default()
    };

    for desc in descriptors {
        let sha_hex = desc.sha256.to_string().to_ascii_lowercase();
        if existing_hashes.contains(&sha_hex) {
            summary.already_present += 1;
            continue;
        }
        let sources = vec![desc.url.to_string()];
        let mut ok_any = false;
        for target in &targets {
            if mirror_to_single_server_inner(
                desc.sha256,
                &sources,
                desc.url.as_str(),
                &desc.mime_type,
                desc.size,
                target,
                None,
                true,
            )
            .await
            .is_ok()
            {
                ok_any = true;
            }
        }
        if ok_any {
            summary.imported += 1;
        } else {
            summary.failed += 1;
        }
    }

    if summary.imported > 0 {
        let _ = super::inventory::list_files().await;
    }
    Ok(summary)
}

#[cfg(test)]
mod transfer_tests {
    use super::*;

    #[test]
    fn checked_blob_size_cap_aligns_402_fallback_to_25_mib_plus_28() {
        assert_eq!(MAX_CHECKED_BLOB_BYTES, 25 * 1024 * 1024 + 28);
        let ok = enforce_checked_blob_size_cap(vec![0u8; 64], 64).expect("at-cap blob passes");
        assert_eq!(ok.len(), 64);
        let err = enforce_checked_blob_size_cap(vec![0u8; 65], 64)
            .expect_err("over-cap blob must be rejected");
        assert!(err.contains("exceeds"), "unexpected error: {err}");
    }

    #[test]
    fn canonical_origin_preserves_non_default_port_for_402_fallback() {
        let with_port = Url::parse("https://blossom.example:8443/deadbeef.bin").unwrap();
        assert_eq!(
            blossom_payment::canonical_origin(&with_port),
            "https://blossom.example:8443"
        );
        let default_port = Url::parse("https://blossom.example:443/deadbeef.bin").unwrap();
        assert_eq!(
            blossom_payment::canonical_origin(&default_port),
            "https://blossom.example"
        );
    }
}
