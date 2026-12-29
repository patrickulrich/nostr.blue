//! Encrypted Mostro chat attachment downloader & bounded inline image previewer.
//!
//! Enforces `MAX_ENCRYPTED_BLOB_BYTES` (`10 MiB + 28` bytes overhead), limits
//! concurrent inline decrypts to 3 simultaneous fetches, allows inline raster
//! previews ONLY for `image/png | image/jpeg | image/webp | image/gif` (never
//! `image/svg+xml`), manages object URLs via `crate::platform::download`, revokes
//! them cleanly in `use_drop`, and opens full-size previews in `open_lightbox`.

use crate::components::icons::{DownloadArrowIcon, FileIcon, SpinnerIcon};
use crate::stores::media::{open_lightbox, LightboxImage};
use crate::stores::mostro::encrypted_attachment::{
    is_safe_inline_image_mime, AttachmentMeta, MAX_ATTACHMENT_BYTES, MAX_ENCRYPTED_BLOB_BYTES,
};
use base64::Engine;
use dioxus::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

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

/// Download an encrypted attachment blob from either a direct HTTPS URL or a
/// `blossom://` / `blossom:` content-addressed URI (`H3`).
async fn download_attachment_blob(raw_url: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw_url.trim();
    if let Some(rest) = trimmed
        .strip_prefix("blossom://")
        .or_else(|| trimmed.strip_prefix("blossom:"))
    {
        let (path_part, query_part) = rest.split_once('?').unwrap_or((rest, ""));
        let hash_candidate = path_part
            .trim_start_matches('/')
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if hash_candidate.len() != 64
            || !hash_candidate.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("Invalid blossom:// URI (expected 64-char SHA-256 hash).".to_string());
        }
        let mut servers: Vec<String> = Vec::new();
        let mut push_server = |raw: String| {
            let normalized = if raw.starts_with("http://") || raw.starts_with("https://") {
                raw
            } else {
                format!("https://{raw}")
            };
            if let Ok(valid) = crate::utils::validation::validate_blossom_server_url(&normalized)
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
                push_server(decoded);
            }
        }
        for s in crate::stores::media::blossom_store::get_servers() {
            push_server(s);
        }
        for s in crate::stores::media::blossom_store::RECOMMENDED_DEFAULT_SERVERS {
            push_server((*s).to_string());
        }
        push_server(crate::stores::media::blossom_store::DEFAULT_SERVER.to_string());

        let mut last_err = "no Blossom servers available".to_string();
        for server in servers {
            let candidate_url = format!("{}/{hash_candidate}", server.trim_end_matches('/'));
            match crate::stores::media::blossom_store::download_blob_checked(
                &candidate_url,
                Some(&hash_candidate),
            )
            .await
            {
                Ok(bytes) => return Ok(bytes),
                Err(e) => last_err = e,
            }
        }
        return Err(format!("Failed to resolve blossom:// attachment: {last_err}"));
    }
    crate::stores::media::blossom_store::download_blob(trimmed).await
}

/// Download a Blossom blob (bounded to `MAX_ENCRYPTED_BLOB_BYTES`) and decrypt
/// it into plaintext bytes using the per-attachment `"key"` override (if
/// present) or the trade/dispute ECDH `shared_key_hex`.
pub async fn fetch_and_decrypt_attachment_bytes(
    att: &AttachmentMeta,
    shared_key_hex: &str,
) -> Result<Vec<u8>, String> {
    if att.original_size as usize > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "Attachment exceeds {} MiB limit ({} bytes declared)",
            MAX_ATTACHMENT_BYTES / (1024 * 1024),
            att.original_size
        ));
    }
    if let Some(enc_sz) = att.encrypted_size
        && enc_sz as usize > MAX_ENCRYPTED_BLOB_BYTES
    {
        return Err(format!(
            "Encrypted attachment exceeds {} MiB limit",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        ));
    }

    let key: [u8; 32] = if let Some(override_key) = att.parse_key_override()? {
        override_key
    } else {
        let key_bytes =
            hex::decode(shared_key_hex).map_err(|e| format!("invalid shared key hex: {e}"))?;
        if key_bytes.len() != 32 {
            return Err(format!(
                "shared key must be 32 bytes, got {}",
                key_bytes.len()
            ));
        }
        let mut arr = [0u8; 32];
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

/// Bounded inline decrypted image thumbnail with lightbox preview and clean
/// object-URL revocation on unmount (`use_drop`). Falls back to file card for
/// non-image attachments or unsupported MIME types (strictly never `svg+xml`).
#[component]
pub fn InlineAttachmentPreview(
    att: AttachmentMeta,
    shared_key_hex: String,
    #[props(default = false)] is_me: bool,
) -> Element {
    let is_inline_image = is_safe_inline_image_mime(&att.mime_type);
    let mut preview_url = use_signal(|| Option::<String>::None);
    let mut is_blob_url = use_signal(|| false);
    let mut loading = use_signal(|| is_inline_image);
    let mut preview_err = use_signal(|| Option::<String>::None);
    let stale = crate::hooks::use_stale_guard();

    // Auto-decrypt safe raster images bounded by the concurrency semaphore.
    {
        let att_for_fx = att.clone();
        let key_for_fx = shared_key_hex.clone();
        let url_key = att.blossom_url.clone();
        use_effect(use_reactive!(|(url_key, key_for_fx, is_inline_image)| {
            let _ = url_key;
            if !is_inline_image {
                loading.set(false);
                return;
            }
            let stamp = stale.bump();
            loading.set(true);
            preview_err.set(None);
            let att_inner = att_for_fx.clone();
            let key_inner = key_for_fx.clone();
            spawn(async move {
                let _permit = acquire_inline_decrypt_permit().await;
                if stale.is_stale(stamp) {
                    return;
                }
                match fetch_and_decrypt_attachment_bytes(&att_inner, &key_inner).await {
                    Ok(plaintext) => {
                        if stale.is_stale(stamp) {
                            return;
                        }
                        if let Some(obj_url) = crate::platform::download::create_object_url(
                            &plaintext,
                            &att_inner.mime_type,
                        ) {
                            // Revoke any prior blob URL before replacing.
                            if *is_blob_url.peek()
                                && let Some(old) = preview_url.peek().clone()
                            {
                                crate::platform::download::revoke_object_url(Some(&old));
                            }
                            is_blob_url.set(true);
                            preview_url.set(Some(obj_url));
                        } else {
                            let b64 = base64::engine::general_purpose::STANDARD.encode(&plaintext);
                            is_blob_url.set(false);
                            preview_url.set(Some(format!(
                                "data:{};base64,{b64}",
                                att_inner.mime_type
                            )));
                        }
                    }
                    Err(e) => {
                        if !stale.is_stale(stamp) {
                            preview_err.set(Some(e));
                        }
                    }
                }
                if !stale.is_stale(stamp) {
                    loading.set(false);
                }
            });
        }));
    }

    // Revoke any allocated Blob URL when this attachment unmounts.
    use_drop(move || {
        if *is_blob_url.peek()
            && let Some(url) = preview_url.peek().clone()
        {
            crate::platform::download::revoke_object_url(Some(&url));
        }
    });

    let display_name = att
        .filename
        .as_deref()
        .map(|raw| sanitize_remote_filename(raw, &att.mime_type))
        .unwrap_or_else(|| att.mime_type.clone());
    let size_label = crate::utils::format::format_bytes(att.original_size as usize);
    let card_surface = if is_me {
        "bg-primary-foreground/12 border-primary-foreground/20 text-primary-foreground"
    } else {
        "bg-background/80 border-border text-foreground"
    };

    if is_inline_image {
        let alt_text = display_name.clone();
        return rsx! {
            div { class: "mt-1.5 rounded-xl border overflow-hidden {card_surface}",
                if let Some(ref url) = *preview_url.read() {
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
                } else if *loading.read() {
                    div { class: "h-28 w-48 flex items-center justify-center gap-2 text-xs opacity-80",
                        SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        span { "Decrypting image…" }
                    }
                } else if let Some(ref err) = *preview_err.read() {
                    div { class: "p-2.5 text-[11px] opacity-90",
                        "Preview unavailable: {err}"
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
            if *downloading.read() { "Downloading…" } else { "Save" }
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
}
