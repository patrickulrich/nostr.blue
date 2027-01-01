//! Encrypted Mostro chat attachment downloader & bounded inline image previewer.
//!
//! Enforces `MAX_ENCRYPTED_BLOB_BYTES` (`25 MiB + 28` bytes overhead), requires
//! an explicit user click before fetching remote encrypted image previews, limits
//! concurrent inline decrypts to 3 simultaneous fetches, verifies decrypted
//! raster magic bytes (`image/png | image/jpeg | image/webp | image/gif` — never
//! `image/svg+xml`), manages object URLs via `crate::platform::download`, revokes
//! them cleanly in `use_drop`, and opens full-size previews in `open_lightbox`.

use crate::components::icons::{DownloadArrowIcon, FileIcon, ImageAltIcon, SpinnerIcon};
use crate::stores::media::{open_lightbox, LightboxImage};
use crate::stores::mostro::encrypted_attachment::{
    is_safe_inline_image_mime, AttachmentKind, AttachmentMeta, MAX_ATTACHMENT_BYTES,
    MAX_ENCRYPTED_BLOB_BYTES, NONCE_SIZE, TAG_SIZE,
};
use crate::stores::mostro::i18n;
use base64::Engine;
use dioxus::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use zeroize::Zeroizing;

const MAX_CONCURRENT_INLINE_DECRYPTS: usize = 3;
static ACTIVE_INLINE_DECRYPTS: AtomicUsize = AtomicUsize::new(0);

struct InlineDecryptPermit;

impl Drop for InlineDecryptPermit {
    fn drop(&mut self) {
        ACTIVE_INLINE_DECRYPTS.fetch_sub(1, Ordering::AcqRel);
    }
}

async fn acquire_inline_decrypt_permit() -> InlineDecryptPermit {
    loop {
        let current = ACTIVE_INLINE_DECRYPTS.load(Ordering::Acquire);
        if current < MAX_CONCURRENT_INLINE_DECRYPTS
            && ACTIVE_INLINE_DECRYPTS
                .compare_exchange(
                    current,
                    current + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
        {
            return InlineDecryptPermit;
        }
        crate::platform::timer::sleep_ms(40).await;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AttachmentDownloadTarget {
    url: String,
    expected_sha256: Option<String>,
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn strip_blossom_scheme(raw: &str) -> Option<(&str, bool)> {
    let bytes = raw.as_bytes();
    if bytes.len() >= 10 && bytes[..10].eq_ignore_ascii_case(b"blossom://") {
        Some((&raw[10..], true))
    } else if bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"blossom:") {
        Some((&raw[8..], false))
    } else {
        None
    }
}

/// Extract a trailing 64-hex SHA-256 hash from the final path segment of an
/// HTTPS URL (`/<sha256>` or `/<sha256>.<ext>`), ignoring query/fragment and
/// rejecting 64-hex directory prefixes.
fn extract_trailing_https_sha256(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let segment = parsed.path().trim_end_matches('/').rsplit('/').next()?;
    let stem = segment.split('.').next()?;
    if is_valid_sha256_hex(stem) {
        Some(stem.to_ascii_lowercase())
    } else {
        None
    }
}

/// Sniff decrypted bytes against the safe raster image magic-byte allowlist
/// (`PNG`, `JPEG`, `WebP`, `GIF`), never trusting sender-declared MIME types
/// and strictly excluding `image/svg+xml` / HTML / documents.
fn sniff_safe_raster_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.len() >= 4 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// Resolve an attachment's `blossom_url` into an ordered list of public HTTPS
/// download targets (with explicit SHA-256 verification when a 64-hex hash is
/// present).
///
/// Supports:
/// - BUD-10 content-addressed URIs: `blossom:<64-hex>[.<ext>][?xs=<host>&...]`
///   and `blossom://<64-hex>[.<ext>][?xs=<host>&...]`
/// - Host+path Blossom URIs: `blossom://<host>/<path>` (rewritten to
///   `https://<host>/<path>` and validated via `is_public_media_url`)
/// - Direct public `https://` URLs (validated via `is_public_media_url`)
///
/// For BUD-10 hash URIs, resolution uses `mostro_servers` +
/// `DEFAULT_MOSTRO_BLOSSOM_SERVERS` and appends `social_servers` ONLY when
/// `fallback_social` is explicitly `true`.
fn resolve_attachment_download_targets(
    raw_url: &str,
    mostro_servers: &[String],
    fallback_social: bool,
    social_servers: &[String],
) -> Result<Vec<AttachmentDownloadTarget>, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("Empty attachment URL.".to_string());
    }

    if let Some((rest, had_slashes)) = strip_blossom_scheme(trimmed) {
        let without_frag = rest.split('#').next().unwrap_or(rest);
        let (path_part, query_part) = without_frag.split_once('?').unwrap_or((without_frag, ""));
        let trimmed_path = path_part.trim_start_matches('/');

        // 1. BUD-10 hash URI: `blossom://<64-hex>[.<ext>][?xs=<host>]` or `blossom:<64-hex>...`.
        if !trimmed_path.contains('/') {
            let hash_candidate = trimmed_path
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if is_valid_sha256_hex(&hash_candidate) {
                let mut servers: Vec<String> = Vec::new();
                let mut push_server = |raw: &str| {
                    let raw_trimmed = raw.trim();
                    if raw_trimmed.is_empty() {
                        return;
                    }
                    let normalized = if raw_trimmed.starts_with("http://")
                        || raw_trimmed.starts_with("https://")
                    {
                        raw_trimmed.to_string()
                    } else {
                        format!("https://{raw_trimmed}")
                    };
                    if let Ok(valid) =
                        crate::utils::validation::validate_blossom_server_url(&normalized)
                        && !servers.contains(&valid)
                    {
                        servers.push(valid);
                    }
                };
                for pair in query_part.split('&') {
                    if let Some((k, v)) = pair.split_once('=')
                        && k == "xs"
                        && !v.is_empty()
                    {
                        let decoded = urlencoding::decode(v)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| v.to_string());
                        push_server(&decoded);
                    }
                }
                for s in mostro_servers {
                    push_server(s);
                }
                for s in crate::stores::ui::p2p_settings::DEFAULT_MOSTRO_BLOSSOM_SERVERS {
                    push_server(s);
                }
                if fallback_social {
                    for s in social_servers {
                        push_server(s);
                    }
                }
                if servers.is_empty() {
                    return Err(
                        "No valid Mostro Blossom servers available for blossom:// URI.".to_string(),
                    );
                }
                return Ok(servers
                    .into_iter()
                    .map(|server| AttachmentDownloadTarget {
                        url: format!("{}/{hash_candidate}", server.trim_end_matches('/')),
                        expected_sha256: Some(hash_candidate.clone()),
                    })
                    .collect());
            }
        }

        // 2. Host+path Blossom URI: `blossom://<host>/<path>` -> `https://<host>/<path>`.
        if had_slashes
            && !rest.starts_with('/')
            && !path_part.contains("://")
            && path_part.contains('/')
        {
            let https_url = format!("https://{rest}");
            if !crate::utils::validation::is_public_media_url(&https_url) {
                return Err(
                    "Refusing non-public or invalid blossom://<host>/<path> URI.".to_string(),
                );
            }
            let parsed = url::Url::parse(&https_url)
                .map_err(|e| format!("Invalid blossom://<host>/<path> URI: {e}"))?;
            if parsed.path().trim_matches('/').is_empty() {
                return Err("blossom://<host>/<path> URI is missing a blob path.".to_string());
            }
            let expected_sha256 = extract_trailing_https_sha256(&https_url);
            return Ok(vec![AttachmentDownloadTarget {
                url: https_url,
                expected_sha256,
            }]);
        }

        return Err(
            "Invalid blossom:// URI (expected 64-char SHA-256 hash or blossom://<host>/<path>)."
                .to_string(),
        );
    }

    // 3. Direct public HTTPS URL.
    if !crate::utils::validation::is_public_media_url(trimmed) {
        return Err("Refusing to download attachment from a non-public URL.".to_string());
    }
    let expected_sha256 = extract_trailing_https_sha256(trimmed);
    Ok(vec![AttachmentDownloadTarget {
        url: trimmed.to_string(),
        expected_sha256,
    }])
}

/// Extract a display-safe host label from an attachment URL for the click-to-load prompt.
fn attachment_origin_label(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if let Some((rest, had_slashes)) = strip_blossom_scheme(trimmed) {
        let without_frag = rest.split('#').next().unwrap_or(rest);
        let (path_part, query_part) = without_frag.split_once('?').unwrap_or((without_frag, ""));
        let trimmed_path = path_part.trim_start_matches('/');
        if !trimmed_path.contains('/') {
            for pair in query_part.split('&') {
                if let Some((k, v)) = pair.split_once('=')
                    && k == "xs"
                    && !v.is_empty()
                {
                    let decoded = urlencoding::decode(v)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| v.to_string());
                    let normalized =
                        if decoded.starts_with("http://") || decoded.starts_with("https://") {
                            decoded
                        } else {
                            format!("https://{decoded}")
                        };
                    if let Ok(valid) =
                        crate::utils::validation::validate_blossom_server_url(&normalized)
                        && let Ok(parsed) = url::Url::parse(&valid)
                        && let Some(host) = parsed.host_str()
                    {
                        return Some(host.to_string());
                    }
                }
            }
            return None;
        }
        if had_slashes
            && !rest.starts_with('/')
            && !path_part.contains("://")
            && path_part.contains('/')
        {
            let https_url = format!("https://{rest}");
            if crate::utils::validation::is_public_media_url(&https_url)
                && let Ok(parsed) = url::Url::parse(&https_url)
                && let Some(host) = parsed.host_str()
            {
                return Some(host.to_string());
            }
        }
        return None;
    }
    if crate::utils::validation::is_public_media_url(trimmed)
        && let Ok(parsed) = url::Url::parse(trimmed)
        && let Some(host) = parsed.host_str()
    {
        return Some(host.to_string());
    }
    None
}

/// Download an encrypted attachment blob unauthenticated (never attaching BUD-11
/// auth or entering 402 payment flows) from either a direct HTTPS URL or a
/// `blossom://` / `blossom:` URI (`H3`).
async fn download_attachment_blob(raw_url: &str) -> Result<Vec<u8>, String> {
    let (mostro_servers, fallback_social) = if dioxus::core::Runtime::try_current().is_some() {
        let settings = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.peek();
        (settings.blossom_servers.clone(), settings.blossom_fallback_social)
    } else {
        (Vec::new(), false)
    };
    let social_servers = if fallback_social {
        crate::stores::media::blossom_store::get_servers()
    } else {
        Vec::new()
    };
    let targets = resolve_attachment_download_targets(
        raw_url,
        &mostro_servers,
        fallback_social,
        &social_servers,
    )?;

    let mut last_err = "no Blossom servers available".to_string();
    for target in targets {
        match crate::stores::media::blossom_store::download_public_blob_unauthenticated(
            &target.url,
            target.expected_sha256.as_deref(),
        )
        .await
        {
            Ok(bytes) => return Ok(bytes),
            Err(e) => last_err = e,
        }
    }
    Err(format!("Failed to download encrypted attachment: {last_err}"))
}

/// Validate untrusted metadata-declared attachment sizes strictly in `u64`
/// (avoiding 32-bit `wasm32` truncation of `u64 as usize`) and reject declared
/// ciphertext sizes smaller than the minimum ChaCha20-Poly1305 overhead
/// (`NONCE_SIZE + TAG_SIZE = 28` bytes) (`P2-37`).
fn validate_declared_attachment_sizes(att: &AttachmentMeta) -> Result<(), String> {
    let max_plain = MAX_ATTACHMENT_BYTES as u64;
    if att.original_size > max_plain || usize::try_from(att.original_size).is_err() {
        return Err(format!(
            "Attachment exceeds {} MiB limit ({} bytes declared)",
            MAX_ATTACHMENT_BYTES / (1024 * 1024),
            att.original_size
        ));
    }
    if let Some(enc_sz) = att.encrypted_size {
        let min_enc = (NONCE_SIZE + TAG_SIZE) as u64;
        let max_enc = MAX_ENCRYPTED_BLOB_BYTES as u64;
        if enc_sz < min_enc {
            return Err(format!(
                "Encrypted attachment size ({enc_sz} bytes) is smaller than minimum AEAD overhead ({min_enc} bytes)"
            ));
        }
        if enc_sz > max_enc || usize::try_from(enc_sz).is_err() {
            return Err(format!(
                "Encrypted attachment exceeds {} MiB limit ({enc_sz} bytes declared)",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            ));
        }
    }
    Ok(())
}

fn format_declared_size(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    let mut value = bytes as f64;
    let mut unit_index = 0usize;
    while value >= 1024.0 && unit_index < UNITS.len() - 1 {
        value /= 1024.0;
        unit_index += 1;
    }
    if unit_index == 0 {
        format!("{bytes} {}", UNITS[unit_index])
    } else {
        format!("{value:.1} {}", UNITS[unit_index])
    }
}

/// Download a Blossom blob (bounded to `MAX_ENCRYPTED_BLOB_BYTES`) and decrypt
/// it into plaintext bytes using the per-attachment `"key"` override (if
/// present) or the trade/dispute ECDH `shared_key_hex`.
pub async fn fetch_and_decrypt_attachment_bytes(
    att: &AttachmentMeta,
    shared_key_hex: &str,
) -> Result<Vec<u8>, String> {
    validate_declared_attachment_sizes(att)?;

    let key: Zeroizing<[u8; 32]> = if let Some(override_key) = att.parse_key_override()? {
        Zeroizing::new(override_key)
    } else {
        let key_bytes = Zeroizing::new(
            hex::decode(shared_key_hex).map_err(|e| format!("invalid shared key hex: {e}"))?,
        );
        if key_bytes.len() != 32 {
            return Err(format!(
                "shared key must be 32 bytes, got {}",
                key_bytes.len()
            ));
        }
        let mut arr = Zeroizing::new([0u8; 32]);
        arr.copy_from_slice(&key_bytes);
        arr
    };

    let blob = download_attachment_blob(&att.blossom_url).await?;
    if blob.len() > MAX_ENCRYPTED_BLOB_BYTES {
        return Err(format!(
            "Downloaded attachment too large ({} bytes; max {} bytes)",
            blob.len(),
            MAX_ENCRYPTED_BLOB_BYTES
        ));
    }

    let plaintext = match crate::stores::mostro::encrypted_attachment::decrypt_attachment(
        &blob, &key,
    ) {
        Ok(p) => p,
        Err(spec_err) => {
            log::debug!("spec decrypt failed ({spec_err}), trying legacy nonce from meta");
            let nonce = att
                .parse_nonce()
                .map_err(|e| format!("both spec and legacy decrypt failed: nonce parse: {e}"))?;
            crate::stores::mostro::encrypted_attachment::decrypt_attachment_legacy(
                &blob, &nonce, &key,
            )?
        }
    };

    if plaintext.len() > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "Decrypted attachment exceeds {} MiB limit",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        ));
    }
    Ok(plaintext)
}

/// Download a Blossom blob, decrypt it with the shared key, and save the
/// plaintext locally. Returns the filename on success.
pub async fn download_and_decrypt_attachment(
    att: &AttachmentMeta,
    shared_key_hex: &str,
) -> Result<String, String> {
    let plaintext = fetch_and_decrypt_attachment_bytes(att, shared_key_hex).await?;
    let fallback = format!("attachment.{}", mime_to_extension(&att.mime_type));
    let filename = sanitize_remote_filename(att.filename.as_deref().unwrap_or(""), &fallback);
    crate::platform::download::save_bytes(&filename, &plaintext, &att.mime_type)?;
    Ok(filename)
}

/// Longest sanitized remote file name we keep, in bytes.
const MAX_FILENAME_BYTES: usize = 120;

/// Turn a remote-supplied file name into a safe local file name.
fn sanitize_remote_filename(raw: &str, fallback: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let stripped: String = base.chars().filter(|c| !c.is_control()).collect();
    let cleaned = stripped
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end_matches(char::is_whitespace);
    let name = crate::utils::format::safe_slice(cleaned, MAX_FILENAME_BYTES);
    if name.is_empty() {
        fallback.to_string()
    } else {
        name.to_string()
    }
}

fn mime_to_extension(mime: &str) -> &str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/wav" => "wav",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "application/json" => "json",
        "application/zip" => "zip",
        _ => "bin",
    }
}

#[derive(Clone, Copy)]
struct InlinePreviewState {
    stale: crate::hooks::StaleGuard,
    loading: Signal<bool>,
    preview_err: Signal<Option<String>>,
    preview_url: Signal<Option<String>>,
    is_blob_url: Signal<bool>,
}

impl InlinePreviewState {
    fn revoke_existing_blob(&self) {
        let old_blob = if *self.is_blob_url.peek() {
            self.preview_url.peek().clone()
        } else {
            None
        };
        if let Some(old) = old_blob {
            crate::platform::download::revoke_object_url(Some(&old));
        }
    }

    fn reset(mut self) {
        self.stale.bump();
        self.revoke_existing_blob();
        if *self.is_blob_url.peek() {
            self.is_blob_url.set(false);
        }
        if self.preview_url.peek().is_some() {
            self.preview_url.set(None);
        }
        if self.preview_err.peek().is_some() {
            self.preview_err.set(None);
        }
        if *self.loading.peek() {
            self.loading.set(false);
        }
    }
}

fn spawn_inline_image_load(
    att: AttachmentMeta,
    shared_key_hex: String,
    mut state: InlinePreviewState,
) {
    if *state.loading.peek() {
        return;
    }
    let stamp = state.stale.bump();
    state.loading.set(true);
    state.preview_err.set(None);
    spawn(async move {
        let _permit = acquire_inline_decrypt_permit().await;
        if state.stale.is_stale(stamp) {
            return;
        }
        match fetch_and_decrypt_attachment_bytes(&att, &shared_key_hex).await {
            Ok(plaintext) => {
                if state.stale.is_stale(stamp) {
                    return;
                }
                let Some(verified_mime) = sniff_safe_raster_image_mime(&plaintext) else {
                    state.preview_err.set(Some(
                        "Decrypted file is not a valid PNG, JPEG, WebP, or GIF image.".to_string(),
                    ));
                    state.loading.set(false);
                    return;
                };
                if let Some(obj_url) =
                    crate::platform::download::create_object_url(&plaintext, verified_mime)
                {
                    state.revoke_existing_blob();
                    state.is_blob_url.set(true);
                    state.preview_url.set(Some(obj_url));
                } else {
                    state.revoke_existing_blob();
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&plaintext);
                    state.is_blob_url.set(false);
                    state
                        .preview_url
                        .set(Some(format!("data:{verified_mime};base64,{b64}")));
                }
            }
            Err(e) => {
                if !state.stale.is_stale(stamp) {
                    state.preview_err.set(Some(e));
                }
            }
        }
        if !state.stale.is_stale(stamp) {
            state.loading.set(false);
        }
    });
}

/// Click-to-load bounded inline decrypted image thumbnail with lightbox preview
/// and clean object-URL revocation on unmount (`use_drop`). Never auto-fetches
/// remote origins on mount, verifies decrypted raster magic bytes before
/// rendering, and falls back to a file card for non-image or unsafe MIME types.
#[component]
pub fn InlineAttachmentPreview(
    att: AttachmentMeta,
    shared_key_hex: String,
    #[props(default = false)] is_me: bool,
) -> Element {
    let is_inline_image = is_safe_inline_image_mime(&att.mime_type)
        || (att.kind == AttachmentKind::Image
            && att.mime_type.trim().eq_ignore_ascii_case("application/octet-stream"));
    let preview_url = use_signal(|| Option::<String>::None);
    let is_blob_url = use_signal(|| false);
    let loading = use_signal(|| false);
    let preview_err = use_signal(|| Option::<String>::None);
    let stale = crate::hooks::use_stale_guard();
    let state = InlinePreviewState {
        stale,
        loading,
        preview_err,
        preview_url,
        is_blob_url,
    };

    // Reset cached preview if attachment props change — never auto-fetch on mount.
    {
        let url_key = att.blossom_url.clone();
        let key_for_reset = shared_key_hex.clone();
        use_effect(use_reactive!(|(url_key, key_for_reset, is_inline_image)| {
            let _ = (url_key, key_for_reset, is_inline_image);
            state.reset();
        }));
    }

    // Revoke any allocated Blob URL when this attachment unmounts.
    use_drop(move || {
        state.revoke_existing_blob();
    });

    let display_name = att
        .filename
        .as_deref()
        .map(|raw| sanitize_remote_filename(raw, &att.mime_type))
        .unwrap_or_else(|| att.mime_type.clone());
    let size_label = format_declared_size(att.original_size);
    let card_surface = if is_me {
        "bg-primary-foreground/12 border-primary-foreground/20 text-primary-foreground"
    } else {
        "bg-background/80 border-border text-foreground"
    };

    if is_inline_image {
        let alt_text = display_name.clone();
        let remote_origin_hint = attachment_origin_label(&att.blossom_url);
        let load_btn_cls = if is_me {
            "w-full px-3 py-4 flex flex-col items-center justify-center gap-1.5 text-xs hover:bg-primary-foreground/10 transition cursor-pointer focus:outline-hidden text-primary-foreground"
        } else {
            "w-full px-3 py-4 flex flex-col items-center justify-center gap-1.5 text-xs hover:bg-accent/60 transition cursor-pointer focus:outline-hidden text-foreground"
        };
        let retry_btn_cls = if is_me {
            "mt-1.5 inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] font-medium bg-primary-foreground/15 hover:bg-primary-foreground/25 text-primary-foreground cursor-pointer transition"
        } else {
            "mt-1.5 inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] font-medium bg-muted hover:bg-accent text-foreground cursor-pointer transition"
        };
        let att_load = att.clone();
        let key_load = shared_key_hex.clone();
        let att_retry = att.clone();
        let key_retry = shared_key_hex.clone();
        return rsx! {
            div { class: "mt-1.5 rounded-xl border overflow-hidden {card_surface}",
                if let Some(ref url) = *state.preview_url.read() {
                    {
                        let url_click = url.clone();
                        let alt_click = alt_text.clone();
                        let dim = att.width.zip(att.height);
                        rsx! {
                            button {
                                r#type: "button",
                                class: "block w-full text-left cursor-zoom-in focus:outline-hidden",
                                title: "Open full-size image",
                                onclick: move |_| {
                                    let mut img = LightboxImage::simple(
                                        url_click.clone(),
                                        Some(alt_click.clone()),
                                    );
                                    img.dim = dim;
                                    open_lightbox(vec![img], 0);
                                },
                                img {
                                    src: "{url}",
                                    alt: "{alt_text}",
                                    class: "max-h-56 w-full object-cover bg-black/10",
                                    loading: "lazy",
                                }
                            }
                        }
                    }
                } else if *state.loading.read() {
                    div { class: "h-28 w-48 flex items-center justify-center gap-2 text-xs opacity-80",
                        SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        span { "Decrypting image…" }
                    }
                } else if let Some(ref err) = *state.preview_err.read() {
                    div { class: "p-2.5 text-[11px] opacity-90",
                        p { "Preview unavailable: {err}" }
                        button {
                            r#type: "button",
                            class: "{retry_btn_cls}",
                            onclick: move |_| {
                                spawn_inline_image_load(
                                    att_retry.clone(),
                                    key_retry.clone(),
                                    state,
                                );
                            },
                            {i18n::tr("common.retry")}
                        }
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "{load_btn_cls}",
                        onclick: move |_| {
                            spawn_inline_image_load(att_load.clone(), key_load.clone(), state);
                        },
                        div { class: "inline-flex items-center gap-1.5 font-medium",
                            ImageAltIcon { class: "w-4 h-4 shrink-0 opacity-85".to_string() }
                            span { "Load & decrypt image" }
                        }
                        span { class: "text-[11px] opacity-75 text-center",
                            if let Some(ref host) = remote_origin_hint {
                                "Click to fetch from {host}"
                            } else {
                                "Click to fetch encrypted image"
                            }
                        }
                    }
                }
                div { class: "px-2.5 py-1.5 flex items-center justify-between gap-2 text-[11px]",
                    span { class: "truncate opacity-85", "{display_name} · {size_label}" }
                    AttachmentDownloadButton {
                        att: att.clone(),
                        shared_key_hex: shared_key_hex.clone(),
                        inverted: is_me,
                    }
                }
            }
        };
    }

    rsx! {
        div { class: "mt-1.5 p-2.5 rounded-xl border flex items-center justify-between gap-2.5 text-xs {card_surface}",
            div { class: "flex items-center gap-2 min-w-0",
                FileIcon { class: "w-4 h-4 shrink-0 opacity-80".to_string() }
                div { class: "min-w-0",
                    p { class: "font-medium truncate", "{display_name}" }
                    p { class: "text-[11px] opacity-75 tabular-nums", "{att.mime_type} · {size_label}" }
                }
            }
            AttachmentDownloadButton {
                att,
                shared_key_hex,
                inverted: is_me,
            }
        }
    }
}

/// Standalone download button component for chat attachments.
#[derive(Props, Clone, PartialEq)]
pub struct AttachmentDownloadButtonProps {
    pub att: AttachmentMeta,
    pub shared_key_hex: String,
    #[props(default = false)]
    pub inverted: bool,
}

#[component]
pub fn AttachmentDownloadButton(props: AttachmentDownloadButtonProps) -> Element {
    let toast = nostrblue_ui::toast::consume_toast();
    let mut downloading = use_signal(|| false);
    let btn_cls = if props.inverted {
        "inline-flex items-center gap-1 text-[11px] font-semibold underline-offset-2 hover:underline shrink-0 cursor-pointer disabled:opacity-50 text-primary-foreground"
    } else {
        "inline-flex items-center gap-1 text-[11px] font-semibold text-primary hover:underline shrink-0 cursor-pointer disabled:opacity-50"
    };
    rsx! {
        button {
            r#type: "button",
            class: "{btn_cls}",
            disabled: *downloading.read(),
            onclick: move |_| {
                let att = props.att.clone();
                let key = props.shared_key_hex.clone();
                spawn(async move {
                    downloading.set(true);
                    match download_and_decrypt_attachment(&att, &key).await {
                        Ok(filename) => {
                            toast.info(
                                "Downloaded".to_string(),
                                nostrblue_ui::toast::ToastOptions::new()
                                    .description(filename)
                                    .duration(Duration::from_secs(3)),
                            );
                        }
                        Err(e) => {
                            log::warn!("attachment download failed: {e}");
                            toast.error(
                                "Download failed".to_string(),
                                nostrblue_ui::toast::ToastOptions::new()
                                    .description(e)
                                    .duration(Duration::from_secs(5)),
                            );
                        }
                    }
                    downloading.set(false);
                });
            },
            DownloadArrowIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
            if *downloading.read() {
                {i18n::tr("mostro.downloading")}
            } else {
                {i18n::tr("mostro.download")}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FALLBACK: &str = "attachment.bin";

    #[test]
    fn path_components_are_stripped() {
        assert_eq!(sanitize_remote_filename("../../etc/passwd", FALLBACK), "passwd");
        assert_eq!(sanitize_remote_filename("/etc/shadow", FALLBACK), "shadow");
        assert_eq!(sanitize_remote_filename("a\\b.txt", FALLBACK), "b.txt");
        assert_eq!(sanitize_remote_filename("C:\\Users\\x\\invoice.pdf", FALLBACK), "invoice.pdf");
        assert_eq!(sanitize_remote_filename("docs/report.pdf", FALLBACK), "report.pdf");
        assert_eq!(sanitize_remote_filename("..\\../mixed/..\\name.txt", FALLBACK), "name.txt");
    }

    #[test]
    fn leading_dots_are_stripped() {
        assert_eq!(sanitize_remote_filename("..hidden", FALLBACK), "hidden");
        assert_eq!(sanitize_remote_filename(".bashrc", FALLBACK), "bashrc");
        assert_eq!(sanitize_remote_filename("..  .x.txt", FALLBACK), "x.txt");
        assert_eq!(sanitize_remote_filename(".", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename("..", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename("dir/..", FALLBACK), FALLBACK);
    }

    #[test]
    fn control_characters_are_removed() {
        assert_eq!(sanitize_remote_filename("evil\n.txt", FALLBACK), "evil.txt");
        assert_eq!(sanitize_remote_filename("a\u{0}b\r\n.txt", FALLBACK), "ab.txt");
        assert_eq!(sanitize_remote_filename("\u{7f}\u{9f}x.txt", FALLBACK), "x.txt");
        assert_eq!(sanitize_remote_filename("\n\r\u{0}", FALLBACK), FALLBACK);
    }

    #[test]
    fn long_names_are_capped_on_a_char_boundary() {
        let long = "a".repeat(10 * 1024);
        let out = sanitize_remote_filename(&long, FALLBACK);
        assert_eq!(out.len(), MAX_FILENAME_BYTES);
        assert!(long.starts_with(&out));

        let emoji = "é".repeat(200);
        let out = sanitize_remote_filename(&emoji, FALLBACK);
        assert!(out.len() <= MAX_FILENAME_BYTES);
        assert_eq!(out.len() % "é".len(), 0);
        assert!(emoji.starts_with(&out));

        let cjk = "名".repeat(200);
        let out = sanitize_remote_filename(&cjk, FALLBACK);
        assert!(out.len() <= MAX_FILENAME_BYTES);
        assert_eq!(out.len() % "名".len(), 0);
        assert!(cjk.starts_with(&out));

        assert_eq!(sanitize_remote_filename("photo.jpg", FALLBACK), "photo.jpg");
    }

    #[test]
    fn empty_and_missing_names_use_the_fallback() {
        assert_eq!(sanitize_remote_filename("", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename("   ", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename(" . ", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename("dir/", FALLBACK), FALLBACK);
    }

    #[test]
    fn output_never_carries_a_separator_or_leading_dot() {
        let hostile = [
            "../../etc/passwd",
            "a\\b.txt",
            "..hidden",
            "./.",
            "/",
            "\\",
            "....//....//x",
            "..\\..\\..\\",
            "a/b\\c/d.txt",
            "…/…/…",
        ];
        for raw in hostile {
            let out = sanitize_remote_filename(raw, FALLBACK);
            assert!(!out.contains('/'), "{raw:?} -> {out:?}");
            assert!(!out.contains('\\'), "{raw:?} -> {out:?}");
            assert!(!out.starts_with('.'), "{raw:?} -> {out:?}");
            assert!(!out.is_empty(), "{raw:?} -> {out:?}");
        }
    }

    #[test]
    fn resolves_bud10_blossom_uri_with_xs_and_isolates_social_servers() {
        let hash = "b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553";
        let mostro_custom = vec!["https://opaque-mostro.example".to_string()];
        let social = vec!["https://social-only.example".to_string()];

        // Default (`fallback_social = false`): xs hint first, then Mostro custom + defaults, NEVER social.
        let targets_isolated = resolve_attachment_download_targets(
            &format!("blossom://{hash}?xs=https%3A%2F%2Fpeer-hint.example&xs=http://127.0.0.1:8080"),
            &mostro_custom,
            false,
            &social,
        )
        .unwrap();
        assert_eq!(
            targets_isolated[0],
            AttachmentDownloadTarget {
                url: format!("https://peer-hint.example/{hash}"),
                expected_sha256: Some(hash.to_string()),
            }
        );
        assert!(targets_isolated
            .iter()
            .any(|t| t.url == format!("https://opaque-mostro.example/{hash}")));
        assert!(targets_isolated
            .iter()
            .all(|t| t.expected_sha256.as_deref() == Some(hash)));
        assert!(!targets_isolated
            .iter()
            .any(|t| t.url.contains("social-only.example")));
        assert!(!targets_isolated.iter().any(|t| t.url.contains("127.0.0.1")));

        // Opt-in (`fallback_social = true`): social server appended at the end.
        let targets_with_social = resolve_attachment_download_targets(
            &format!("blossom:{hash}.bin?xs=peer-hint.example"),
            &mostro_custom,
            true,
            &social,
        )
        .unwrap();
        assert_eq!(
            targets_with_social.last().unwrap().url,
            format!("https://social-only.example/{hash}")
        );
    }

    #[test]
    fn resolves_host_path_blossom_uri_and_rejects_non_public_hosts() {
        let hash = "b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553";
        let targets = resolve_attachment_download_targets(
            &format!("blossom://cdn.hzrd149.com/{hash}"),
            &[],
            false,
            &[],
        )
        .unwrap();
        assert_eq!(
            targets,
            vec![AttachmentDownloadTarget {
                url: format!("https://cdn.hzrd149.com/{hash}"),
                expected_sha256: Some(hash.to_string()),
            }]
        );
        assert_eq!(
            attachment_origin_label(&format!("blossom://cdn.hzrd149.com/{hash}")).as_deref(),
            Some("cdn.hzrd149.com")
        );
        assert_eq!(
            attachment_origin_label(&format!("blossom://{hash}?xs=peer-hint.example")).as_deref(),
            Some("peer-hint.example")
        );
        assert_eq!(
            attachment_origin_label(&format!("blossom://{hash}")),
            None
        );

        let nested = resolve_attachment_download_targets(
            &format!("blossom://cdn.hzrd149.com:8443/blobs/{hash}.enc?v=1"),
            &[],
            false,
            &[],
        )
        .unwrap();
        assert_eq!(
            nested,
            vec![AttachmentDownloadTarget {
                url: format!("https://cdn.hzrd149.com:8443/blobs/{hash}.enc?v=1"),
                expected_sha256: Some(hash.to_string()),
            }]
        );

        let non_hash_path = resolve_attachment_download_targets(
            "blossom://cdn.hzrd149.com/files/custom-blob",
            &[],
            false,
            &[],
        )
        .unwrap();
        assert_eq!(
            non_hash_path,
            vec![AttachmentDownloadTarget {
                url: "https://cdn.hzrd149.com/files/custom-blob".to_string(),
                expected_sha256: None,
            }]
        );

        // Private/loopback/userinfo/empty-path/malformed blossom:// URIs must fail closed.
        for bad in [
            format!("blossom://127.0.0.1/{hash}"),
            format!("blossom://localhost/{hash}"),
            format!("blossom://user:pass@cdn.hzrd149.com/{hash}"),
            "blossom://cdn.hzrd149.com/".to_string(),
            "blossom://not-a-hash".to_string(),
            format!("blossom://http://cdn.hzrd149.com/{hash}"),
        ] {
            assert!(
                resolve_attachment_download_targets(&bad, &[], false, &[]).is_err(),
                "expected rejection for {bad}"
            );
        }
    }

    #[test]
    fn extracts_trailing_https_sha256_strictly_from_final_segment() {
        let hash = "ec4425ff5e9446080d2f70440188e3ca5d6da8713db7bdeef73d0ed54d9093f0";
        let upper = hash.to_ascii_uppercase();

        assert_eq!(
            extract_trailing_https_sha256(&format!("https://cdn.example/{hash}")).as_deref(),
            Some(hash)
        );
        assert_eq!(
            extract_trailing_https_sha256(&format!(
                "https://cdn.example/blobs/{upper}.png?token=1#frag"
            ))
            .as_deref(),
            Some(hash)
        );
        // Directory-level 64-hex segment (e.g. pubkey) must NOT be mistaken for blob hash.
        assert_eq!(
            extract_trailing_https_sha256(&format!("https://cdn.example/{hash}/avatar.png")),
            None
        );
        // 65 hex chars is not a valid SHA-256 stem.
        assert_eq!(
            extract_trailing_https_sha256(&format!("https://cdn.example/{hash}a.bin")),
            None
        );
        // Plain HTTP is rejected.
        assert_eq!(
            extract_trailing_https_sha256(&format!("http://cdn.example/{hash}")),
            None
        );

        // Direct HTTPS target resolution carries the trailing SHA-256 and blocks private URLs.
        let direct = resolve_attachment_download_targets(
            &format!("https://cdn.example/blobs/{hash}.bin"),
            &[],
            false,
            &[],
        )
        .unwrap();
        assert_eq!(
            direct,
            vec![AttachmentDownloadTarget {
                url: format!("https://cdn.example/blobs/{hash}.bin"),
                expected_sha256: Some(hash.to_string()),
            }]
        );
        assert!(resolve_attachment_download_targets(
            &format!("http://cdn.example/{hash}"),
            &[],
            false,
            &[],
        )
        .is_err());
        assert!(resolve_attachment_download_targets(
            &format!("https://127.0.0.1/{hash}"),
            &[],
            false,
            &[],
        )
        .is_err());
    }

    #[test]
    fn sniffs_safe_raster_image_magic_bytes_and_rejects_svg_or_spoofed_payloads() {
        assert_eq!(
            sniff_safe_raster_image_mime(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"),
            Some("image/png")
        );
        assert_eq!(
            sniff_safe_raster_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]),
            Some("image/jpeg")
        );
        assert_eq!(sniff_safe_raster_image_mime(b"GIF87a\x01\x00"), Some("image/gif"));
        assert_eq!(sniff_safe_raster_image_mime(b"GIF89a\x01\x00"), Some("image/gif"));
        assert_eq!(
            sniff_safe_raster_image_mime(b"RIFF\x24\x00\x00\x00WEBPVP8 "),
            Some("image/webp")
        );

        // SVG, HTML, PDF, WAV, and short/random payloads must be rejected.
        assert_eq!(
            sniff_safe_raster_image_mime(
                b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>"
            ),
            None
        );
        assert_eq!(
            sniff_safe_raster_image_mime(b"<!DOCTYPE html><html><body>hi</body></html>"),
            None
        );
        assert_eq!(sniff_safe_raster_image_mime(b"%PDF-1.7\n"), None);
        assert_eq!(sniff_safe_raster_image_mime(b"RIFF\x24\x00\x00\x00WAVEfmt "), None);
        assert_eq!(sniff_safe_raster_image_mime(b""), None);
        assert_eq!(sniff_safe_raster_image_mime(&[0xFF, 0xD8, 0xFF]), None);
    }

    #[test]
    fn declared_attachment_sizes_prevent_u64_truncation_and_sub_overhead_ciphertext() {
        let mk_meta = |original_size: u64, encrypted_size: Option<u64>| AttachmentMeta {
            kind: AttachmentKind::File,
            blossom_url: "https://cdn.example/blob".to_string(),
            nonce: String::new(),
            mime_type: "application/octet-stream".to_string(),
            original_size,
            key: None,
            filename: Some("test.bin".to_string()),
            encrypted_size,
            file_type: None,
            width: None,
            height: None,
        };

        // Valid boundary values pass.
        assert!(validate_declared_attachment_sizes(&mk_meta(0, Some((NONCE_SIZE + TAG_SIZE) as u64))).is_ok());
        assert!(validate_declared_attachment_sizes(&mk_meta(
            MAX_ATTACHMENT_BYTES as u64,
            Some(MAX_ENCRYPTED_BLOB_BYTES as u64),
        ))
        .is_ok());

        // 32-bit wasm32 truncation attacks (`(1u64 << 32) + 100` truncates to 100 under `as usize`) MUST fail.
        let truncated_attack = (1u64 << 32) + 100;
        assert!(validate_declared_attachment_sizes(&mk_meta(truncated_attack, None)).is_err());
        assert!(validate_declared_attachment_sizes(&mk_meta(100, Some(truncated_attack))).is_err());
        assert_eq!(format_declared_size(truncated_attack), "4.0 GB");
        assert_eq!(format_declared_size(512), "512 B");

        // Exceeding 25 MiB plaintext or 25 MiB + 28 ciphertext fails.
        assert!(validate_declared_attachment_sizes(&mk_meta(MAX_ATTACHMENT_BYTES as u64 + 1, None)).is_err());
        assert!(validate_declared_attachment_sizes(&mk_meta(100, Some(MAX_ENCRYPTED_BLOB_BYTES as u64 + 1))).is_err());

        // Declared encrypted_size smaller than NONCE_SIZE + TAG_SIZE (28 bytes) MUST fail.
        for too_small in [0u64, 1, 15, (NONCE_SIZE + TAG_SIZE - 1) as u64] {
            assert!(
                validate_declared_attachment_sizes(&mk_meta(0, Some(too_small))).is_err(),
                "encrypted_size={too_small} must be rejected"
            );
        }
    }
}
