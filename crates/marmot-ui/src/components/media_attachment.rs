//! Encrypted Marmot `imeta` attachment renderer (`encrypted-media-v2` / `v1`).
//!
//! Fetches and decrypts encrypted Blossom blobs via `MarmotUiPort`, renders
//! images/videos/audio inline (using platform object URLs on Web with automatic
//! `use_drop` revocation and base64 data URIs on native), and provides 1-tap
//! encrypted file download via `nostrblue_platform::download::save_bytes`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

use dioxus::prelude::*;
use nostrblue_core::hooks::use_stale_guard;
use nostrblue_core::lifecycle::marmot_ui_port;
use nostrblue_core::stores::media::blossom_store;
use nostrblue_core::utils::validation::{is_public_media_url, parse_http_url};
use nostrblue_icons::{AlertTriangleIcon, DownloadIcon, FileIcon, LockIcon, SpinnerIcon};
use nostrblue_platform::download::{create_object_url, revoke_object_url, save_bytes};
use nostrblue_protocol::marmot_media::{
    MarmotAttachmentRiskReport, MarmotMediaAttachment, VerifiedMarmotMediaKind,
    analyze_marmot_attachment, sanitize_marmot_filename,
};
use nostrblue_protocol::thumbhash::{DecodedThumbHash, decode_thumbhash_data_url};
use nostrblue_shared_ui::components::{ConfirmModal, Modal, ModalSize};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

const THUMBHASH_CACHE_CAP: usize = 96;

#[derive(Default)]
struct BoundedThumbHashCache {
    map: HashMap<String, Option<DecodedThumbHash>>,
    order: VecDeque<String>,
}

static THUMBHASH_CACHE: LazyLock<Mutex<BoundedThumbHashCache>> =
    LazyLock::new(|| Mutex::new(BoundedThumbHashCache::default()));

fn cached_thumbhash_preview(raw: Option<&str>) -> Option<DecodedThumbHash> {
    let key = raw?.trim();
    if key.is_empty() {
        return None;
    }
    if let Ok(cache) = THUMBHASH_CACHE.lock()
        && let Some(hit) = cache.map.get(key)
    {
        return hit.clone();
    }
    let decoded = decode_thumbhash_data_url(key);
    if let Ok(mut cache) = THUMBHASH_CACHE.lock() {
        if !cache.map.contains_key(key) {
            if cache.order.len() >= THUMBHASH_CACHE_CAP
                && let Some(evicted) = cache.order.pop_front()
            {
                cache.map.remove(&evicted);
            }
            cache.order.push_back(key.to_string());
        }
        cache.map.insert(key.to_string(), decoded.clone());
    }
    decoded
}

/// Max automatic-decrypt attachment size (10 MiB); larger encrypted files stay
/// click-to-decrypt so mobile/web RAM never spikes on big video drops.
const AUTO_DECRYPT_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// Canonical `(scheme, host, port)` origin tuple for a dial-safe public HTTPS URL.
///
/// Rejects non-HTTPS schemes, embedded credentials, private/local SSRF targets,
/// and malformed URLs so an untrusted server cannot spoof a configured Blossom origin.
pub(crate) fn canonical_https_origin(raw: &str) -> Option<(String, String, u16)> {
    let trimmed = raw.trim();
    if !is_public_media_url(trimmed) {
        return None;
    }
    let parsed = parse_http_url(trimmed)?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let port = parsed.port_or_known_default()?;
    Some(("https".to_string(), host, port))
}

/// Returns `true` iff `url` is a dial-safe HTTPS URL whose canonical origin
/// `(scheme, host, port)` matches at least one configured Blossom server.
pub(crate) fn is_url_on_trusted_blossom_origin(url: &str, trusted_servers: &[String]) -> bool {
    let Some(target_origin) = canonical_https_origin(url) else {
        return false;
    };
    trusted_servers
        .iter()
        .filter_map(|server| canonical_https_origin(server))
        .any(|trusted_origin| trusted_origin == target_origin)
}

/// Returns `true` iff the MIP-04 attachment has at least one `blossom-v1`
/// locator AND every `blossom-v1` locator matches a user-configured Blossom
/// server origin.
///
/// Requiring all locators to match prevents a fallback-locator attack where a
/// dead URL on a trusted origin is listed before an attacker tracking URL.
pub(crate) fn is_attachment_on_trusted_blossom(
    attachment: &MarmotMediaAttachment,
    trusted_servers: &[String],
) -> bool {
    let urls = attachment.blossom_urls();
    !urls.is_empty()
        && urls
            .iter()
            .all(|url| is_url_on_trusted_blossom_origin(url, trusted_servers))
}

/// Extract a human-readable, punycode- and BiDi-safe host label (`host` or
/// `host:port`) for the first untrusted locator in `attachment`, used in the
/// explicit click-to-load prompt.
pub(crate) fn attachment_display_host(
    attachment: &MarmotMediaAttachment,
    trusted_servers: &[String],
) -> Option<String> {
    let urls = attachment.blossom_urls();
    let candidate = urls
        .iter()
        .find(|url| !is_url_on_trusted_blossom_origin(url, trusted_servers))
        .or_else(|| urls.first())?;
    super::message_index::format_untrusted_host_display(candidate)
}

#[derive(Clone, PartialEq)]
enum MediaState {
    Idle,
    Loading,
    Ready {
        kind: VerifiedMarmotMediaKind,
        risk_report: MarmotAttachmentRiskReport,
        src: Option<String>,
        is_object_url: bool,
        bytes: Arc<Vec<u8>>,
    },
    Failed(String),
}

#[component]
pub fn MarmotMediaAttachmentView(
    group_id: String,
    attachment: MarmotMediaAttachment,
    #[props(default = true)] auto_decrypt: bool,
    #[props(default = false)] compact_emoji: bool,
    #[props(default = false)] withhold_remote: bool,
) -> Element {
    let toast = consume_toast();
    let mut state = use_signal(|| MediaState::Idle);
    let mut show_lightbox = use_signal(|| false);
    let mut show_risk_save_confirm = use_signal(|| false);
    let mut last_att_key = use_signal(|| attachment.ciphertext_sha256.clone());
    let stale = use_stale_guard();

    use_drop(move || {
        let old_url = match &*state.peek() {
            MediaState::Ready {
                src: Some(src),
                is_object_url: true,
                ..
            } => Some(src.clone()),
            _ => None,
        };
        if let Some(src) = old_url {
            revoke_object_url(Some(&src));
        }
    });

    let trigger_decrypt = {
        let gid = group_id.clone();
        let att = attachment.clone();
        move || {
            if withhold_remote {
                return;
            }
            let mut state = state;
            if matches!(*state.peek(), MediaState::Loading | MediaState::Ready { .. }) {
                return;
            }
            let stamp = stale.bump();
            let gid = gid.clone();
            let att = att.clone();
            state.set(MediaState::Loading);
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    if !stale.is_stale(stamp) {
                        state.set(MediaState::Failed("Marmot port unavailable".to_string()));
                    }
                    return;
                };
                match port.fetch_and_decrypt_group_media(gid, att.clone()).await {
                    Ok(bytes) => {
                        if stale.is_stale(stamp) {
                            return;
                        }
                        let risk_report =
                            analyze_marmot_attachment(&att.media_type, &att.filename, &bytes);
                        let verified_kind = risk_report.verified_kind;
                        let (src, is_object_url) = if let Some(safe_mime) =
                            verified_kind.inline_mime()
                        {
                            if let Some(url) = create_object_url(&bytes, safe_mime) {
                                (Some(url), true)
                            } else {
                                use base64::Engine as _;
                                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                                (Some(format!("data:{safe_mime};base64,{b64}")), false)
                            }
                        } else {
                            // Never create a same-origin blob: or data: URI for unverified,
                            // mismatched, or active document types (SVG/HTML/scripts).
                            (None, false)
                        };
                        state.set(MediaState::Ready {
                            kind: verified_kind,
                            risk_report,
                            src,
                            is_object_url,
                            bytes: Arc::new(bytes),
                        });
                    }
                    Err(e) => {
                        if !stale.is_stale(stamp) {
                            state.set(MediaState::Failed(e));
                        }
                    }
                }
            });
        }
    };

    let trusted_servers = blossom_store::get_servers();
    let is_trusted_origin = is_attachment_on_trusted_blossom(&attachment, &trusted_servers);
    let pref_auto_decrypt = marmot_ui_port()
        .map(|p| p.auto_decrypt_known_media())
        .unwrap_or(true);
    let size_within_auto_cap = attachment
        .dim
        .as_deref()
        .and_then(|d| d.split_once('x'))
        .and_then(|(w, h)| {
            let w: u64 = w.trim().parse().ok()?;
            let h: u64 = h.trim().parse().ok()?;
            Some(w.saturating_mul(h).saturating_mul(4) <= AUTO_DECRYPT_MAX_BYTES * 4)
        })
        .unwrap_or(true);
    let should_auto_decrypt = !withhold_remote
        && auto_decrypt
        && pref_auto_decrypt
        && is_trusted_origin
        && size_within_auto_cap;
    let untrusted_host = (!is_trusted_origin)
        .then(|| attachment_display_host(&attachment, &trusted_servers))
        .flatten();

    let att_key = attachment.ciphertext_sha256.clone();
    let trigger_for_effect = trigger_decrypt.clone();
    use_effect(use_reactive(
        (&att_key, &should_auto_decrypt),
        move |(cur_key, auto)| {
            if *last_att_key.peek() != cur_key {
                last_att_key.set(cur_key);
                let old_url = match &*state.peek() {
                    MediaState::Ready {
                        src: Some(src),
                        is_object_url: true,
                        ..
                    } => Some(src.clone()),
                    _ => None,
                };
                if let Some(src) = old_url {
                    revoke_object_url(Some(&src));
                }
                let _ = stale.bump();
                show_lightbox.set(false);
                state.set(MediaState::Idle);
            }
            if auto && matches!(*state.peek(), MediaState::Idle) {
                trigger_for_effect();
            }
        },
    ));

    let filename = sanitize_marmot_filename(&attachment.filename);
    let thumbhash_preview = if compact_emoji {
        None
    } else {
        cached_thumbhash_preview(attachment.thumbhash.as_deref())
    };
    let idle_label = if withhold_remote {
        "Encrypted attachment withheld (pending or blocked)".to_string()
    } else if !is_trusted_origin {
        match untrusted_host {
            Some(ref host) => format!("Load encrypted attachment (from {host})"),
            None => "Load encrypted attachment".to_string(),
        }
    } else {
        format!("Decrypt {filename}")
    };

    let state_ref = state.read();
    match &*state_ref {
        MediaState::Idle => {
            if compact_emoji {
                rsx! {
                    span {
                        role: "button",
                        tabindex: "0",
                        title: "{idle_label}",
                        class: "inline-flex items-center justify-center w-6 h-6 rounded bg-muted/60 hover:bg-accent text-muted-foreground transition cursor-pointer",
                        onclick: move |e| {
                            e.stop_propagation();
                            if !withhold_remote {
                                trigger_decrypt();
                            }
                        },
                        LockIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                    }
                }
            } else if let Some(ref th) = thumbhash_preview {
                let ratio_style = format!(
                    "aspect-ratio: {:.3};",
                    th.aspect_ratio.clamp(0.4, 2.5)
                );
                rsx! {
                    button {
                        r#type: "button",
                        disabled: withhold_remote,
                        title: "{filename}",
                        style: "{ratio_style}",
                        class: "relative w-56 max-w-full max-h-64 overflow-hidden rounded-xl border border-border bg-muted/40 flex items-center justify-center cursor-pointer disabled:cursor-not-allowed group",
                        onclick: move |_| {
                            if !withhold_remote {
                                trigger_decrypt();
                            }
                        },
                        img {
                            src: "{th.data_url}",
                            alt: "Encrypted preview placeholder",
                            class: "absolute inset-0 w-full h-full object-cover scale-110 blur-md opacity-90",
                        }
                        div { class: "relative z-10 inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-background/85 backdrop-blur-xs border border-border/80 text-xs font-medium text-foreground shadow-sm max-w-[90%]",
                            LockIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                            span { class: "truncate", "{idle_label}" }
                        }
                    }
                }
            } else {
                rsx! {
                    button {
                        r#type: "button",
                        disabled: withhold_remote,
                        title: "{filename}",
                        class: "inline-flex items-center gap-2 px-3 py-2 rounded-xl border border-border bg-muted/50 hover:bg-accent disabled:opacity-60 disabled:cursor-not-allowed text-xs font-medium text-foreground transition cursor-pointer max-w-full",
                        onclick: move |_| {
                            if !withhold_remote {
                                trigger_decrypt();
                            }
                        },
                        LockIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                        span { class: "truncate", "{idle_label}" }
                    }
                }
            }
        }
        MediaState::Loading => {
            if let Some(ref th) = thumbhash_preview {
                let ratio_style = format!(
                    "aspect-ratio: {:.3};",
                    th.aspect_ratio.clamp(0.4, 2.5)
                );
                rsx! {
                    div {
                        style: "{ratio_style}",
                        class: "relative w-56 max-w-full max-h-64 overflow-hidden rounded-xl border border-border bg-muted/40 flex items-center justify-center",
                        img {
                            src: "{th.data_url}",
                            alt: "Decrypting encrypted image",
                            class: "absolute inset-0 w-full h-full object-cover scale-110 blur-md opacity-85",
                        }
                        div { class: "relative z-10 inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-background/85 backdrop-blur-xs border border-border/80 text-xs text-foreground shadow-sm",
                            SpinnerIcon { class: "w-3.5 h-3.5 animate-spin shrink-0".to_string() }
                            span { class: "truncate", "Decrypting {filename}…" }
                        }
                    }
                }
            } else {
                rsx! {
                    div { class: if compact_emoji {
                            "inline-flex items-center justify-center w-6 h-6 rounded bg-muted/60"
                        } else {
                            "inline-flex items-center gap-2 px-3 py-2 rounded-xl border border-border bg-muted/40 text-xs text-muted-foreground"
                        },
                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                        if !compact_emoji {
                            span { "Decrypting {filename}…" }
                        }
                    }
                }
            }
        }
        MediaState::Failed(err) => {
            let err_msg = err.clone();
            rsx! {
                div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive space-y-1",
                    p { class: "font-medium truncate", "Couldn't decrypt {filename}" }
                    p { class: "text-[11px] opacity-80 break-words", "{err_msg}" }
                    button {
                        r#type: "button",
                        class: "underline font-medium cursor-pointer",
                        onclick: move |_| {
                            state.set(MediaState::Idle);
                            trigger_decrypt();
                        },
                        "Retry"
                    }
                }
            }
        }
        MediaState::Ready {
            kind,
            risk_report,
            src,
            bytes,
            ..
        } => {
            let bytes_arc = Arc::clone(bytes);
            let risk_report = risk_report.clone();
            match (*kind, src.as_deref()) {
                (VerifiedMarmotMediaKind::Image(safe_mime), Some(src_str)) => {
                    let src_owned = src_str.to_string();
                    if compact_emoji {
                        return rsx! {
                            img {
                                src: "{src_owned}",
                                alt: "{filename}",
                                class: "inline-block w-6 h-6 object-contain align-middle",
                            }
                        };
                    }
                    let dl_bytes = Arc::clone(&bytes_arc);
                    let dl_name = filename.clone();
                    let lb_src = src_owned.clone();
                    let lb_name = filename.clone();
                    let lb_dl_bytes = Arc::clone(&bytes_arc);
                    rsx! {
                        div { class: "group relative inline-block max-w-full overflow-hidden rounded-xl border border-border/60 bg-muted/30",
                            img {
                                src: "{src_owned}",
                                alt: "{filename}",
                                class: "max-h-72 max-w-full object-contain block cursor-zoom-in",
                                onclick: move |_| show_lightbox.set(true),
                            }
                            button {
                                r#type: "button",
                                title: "Download",
                                class: "absolute top-2 right-2 p-1.5 rounded-lg bg-background/85 backdrop-blur-xs border border-border/70 text-foreground opacity-80 sm:opacity-0 sm:group-hover:opacity-100 transition cursor-pointer",
                                onclick: move |e| {
                                    e.stop_propagation();
                                    if let Err(err) = save_bytes(&dl_name, &dl_bytes, safe_mime) {
                                        toast.error(format!("Download failed: {err}"), ToastOptions::new());
                                    }
                                },
                                DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        if *show_lightbox.read() {
                            Modal {
                                open: show_lightbox,
                                on_close: move |_| show_lightbox.set(false),
                                title: Some(lb_name.clone()),
                                size: Some(ModalSize::Xl),
                                div { class: "p-3 flex flex-col items-center gap-3",
                                    img {
                                        src: "{lb_src}",
                                        alt: "{lb_name}",
                                        class: "max-h-[75vh] max-w-full object-contain rounded-lg",
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                        onclick: move |_| {
                                            if let Err(err) = save_bytes(&lb_name, &lb_dl_bytes, safe_mime) {
                                                toast.error(format!("Download failed: {err}"), ToastOptions::new());
                                            }
                                        },
                                        DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Download"
                                    }
                                }
                            }
                        }
                    }
                }
                (VerifiedMarmotMediaKind::Video(safe_mime), Some(src_str)) => {
                    let src_owned = src_str.to_string();
                    let dl_bytes = Arc::clone(&bytes_arc);
                    let dl_name = filename.clone();
                    rsx! {
                        div { class: "space-y-1 max-w-full",
                            video {
                                src: "{src_owned}",
                                controls: true,
                                class: "max-h-72 max-w-full rounded-xl border border-border/60 bg-black",
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 text-[11px] text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| {
                                    if let Err(err) = save_bytes(&dl_name, &dl_bytes, safe_mime) {
                                        toast.error(format!("Download failed: {err}"), ToastOptions::new());
                                    }
                                },
                                DownloadIcon { class: "w-3 h-3".to_string() }
                                "Download {filename}"
                            }
                        }
                    }
                }
                (VerifiedMarmotMediaKind::Audio(safe_mime), Some(src_str)) => {
                    let src_owned = src_str.to_string();
                    let dl_bytes = Arc::clone(&bytes_arc);
                    let dl_name = filename.clone();
                    rsx! {
                        div { class: "space-y-1 max-w-full",
                            audio {
                                src: "{src_owned}",
                                controls: true,
                                class: "max-w-full",
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 text-[11px] text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| {
                                    if let Err(err) = save_bytes(&dl_name, &dl_bytes, safe_mime) {
                                        toast.error(format!("Download failed: {err}"), ToastOptions::new());
                                    }
                                },
                                DownloadIcon { class: "w-3 h-3".to_string() }
                                "Download {filename}"
                            }
                        }
                    }
                }
                _ => {
                    let dl_bytes = Arc::clone(&bytes_arc);
                    let dl_name = risk_report.sanitized_filename.clone();
                    let dl_bytes_confirm = Arc::clone(&bytes_arc);
                    let dl_name_confirm = risk_report.sanitized_filename.clone();
                    let needs_confirm = risk_report.requires_save_confirmation;
                    let risk_summary = risk_report
                        .risks
                        .iter()
                        .map(|r| r.warning_text())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let detected_label = risk_report.detected_magic_label;
                    rsx! {
                        div { class: "space-y-1.5 max-w-xs",
                            div { class: if needs_confirm {
                                    "inline-flex items-center gap-2.5 px-3 py-2 rounded-xl border border-amber-500/45 bg-amber-500/10 max-w-xs"
                                } else {
                                    "inline-flex items-center gap-2.5 px-3 py-2 rounded-xl border border-border bg-card max-w-xs"
                                },
                                if needs_confirm {
                                    AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                                } else {
                                    FileIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                }
                                div { class: "min-w-0 flex-1",
                                    p { class: "text-xs font-medium text-foreground truncate", "{dl_name}" }
                                    if let Some(magic) = detected_label {
                                        p { class: "text-[10px] text-amber-700 dark:text-amber-300 truncate",
                                            "Detected: {magic}"
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                                    title: if needs_confirm { "Review warning before saving" } else { "Save file" },
                                    onclick: move |_| {
                                        if needs_confirm {
                                            show_risk_save_confirm.set(true);
                                        } else if let Err(err) = save_bytes(&dl_name, &dl_bytes, "application/octet-stream") {
                                            toast.error(format!("Download failed: {err}"), ToastOptions::new());
                                        }
                                    },
                                    DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                            if needs_confirm {
                                p { class: "text-[11px] text-amber-700 dark:text-amber-300 leading-snug",
                                    "{risk_summary}"
                                }
                            }
                            if *show_risk_save_confirm.read() {
                                ConfirmModal {
                                    title: "Potentially Unsafe Attachment".to_string(),
                                    message: format!(
                                        "{} Save sanitized file \"{}\" anyway?",
                                        risk_summary, dl_name_confirm
                                    ),
                                    confirm_text: Some("Save Anyway".to_string()),
                                    cancel_text: Some("Cancel".to_string()),
                                    destructive: true,
                                    on_cancel: move |_| show_risk_save_confirm.set(false),
                                    on_confirm: move |_| {
                                        show_risk_save_confirm.set(false);
                                        if let Err(err) = save_bytes(
                                            &dl_name_confirm,
                                            &dl_bytes_confirm,
                                            "application/octet-stream",
                                        ) {
                                            toast.error(format!("Download failed: {err}"), ToastOptions::new());
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_protocol::marmot_media::BLOSSOM_LOCATOR_KIND_V1;

    fn sample_attachment(urls: &[&str]) -> MarmotMediaAttachment {
        MarmotMediaAttachment {
            version: "encrypted-media-v2".to_string(),
            locators: urls
                .iter()
                .map(|u| (BLOSSOM_LOCATOR_KIND_V1.to_string(), (*u).to_string()))
                .collect(),
            ciphertext_sha256: "aa".repeat(32),
            plaintext_sha256: "bb".repeat(32),
            nonce_hex: "cc".repeat(12),
            media_type: "image/png".to_string(),
            filename: "photo.png".to_string(),
            dim: None,
            thumbhash: None,
        }
    }

    #[test]
    fn trusted_blossom_origin_matching_is_canonical_and_strict() {
        let trusted = vec![
            "https://blossom.example.com".to_string(),
            "https://media.example.org:8443".to_string(),
        ];

        // Exact origin, case-insensitivity, and default HTTPS port normalization.
        assert!(is_url_on_trusted_blossom_origin(
            "https://blossom.example.com/abcdef",
            &trusted
        ));
        assert!(is_url_on_trusted_blossom_origin(
            "https://blossom.example.com:443/abcdef",
            &trusted
        ));
        assert!(is_url_on_trusted_blossom_origin(
            "HTTPS://BLOSSOM.EXAMPLE.COM/abcdef",
            &trusted
        ));
        assert!(is_url_on_trusted_blossom_origin(
            "https://media.example.org:8443/blob/1234",
            &trusted
        ));

        // Scheme downgrade, port mismatch, subdomain/suffix spoofing, and credentials must fail.
        for untrusted in [
            "http://blossom.example.com/abcdef",
            "https://blossom.example.com:8443/abcdef",
            "https://media.example.org/blob/1234",
            "https://media.example.org:443/blob/1234",
            "https://blossom.example.com.evil.example/abcdef",
            "https://sub.blossom.example.com/abcdef",
            "https://blossom.example.com@evil.example/abcdef",
            "https://user:pass@blossom.example.com/abcdef",
            "https://evil.example/abcdef",
        ] {
            assert!(
                !is_url_on_trusted_blossom_origin(untrusted, &trusted),
                "{untrusted} must not match trusted Blossom origins"
            );
        }

        // Private/local addresses are never treated as trusted public Blossom origins.
        assert!(!is_url_on_trusted_blossom_origin(
            "https://127.0.0.1/abcdef",
            &["https://127.0.0.1".to_string()]
        ));
    }

    #[test]
    fn multi_locator_attachment_requires_all_locators_trusted() {
        let trusted = vec![
            "https://blossom.example.com".to_string(),
            "https://mirror.example.org".to_string(),
        ];

        let all_trusted = sample_attachment(&[
            "https://blossom.example.com/deadbeef",
            "https://mirror.example.org/deadbeef",
        ]);
        assert!(is_attachment_on_trusted_blossom(&all_trusted, &trusted));

        // Fallback tracking URL attack: trusted URL first, attacker URL second -> rejected.
        let mixed = sample_attachment(&[
            "https://blossom.example.com/missing",
            "https://tracker.example.net:9443/leak",
        ]);
        assert!(!is_attachment_on_trusted_blossom(&mixed, &trusted));
        assert_eq!(
            attachment_display_host(&mixed, &trusted).as_deref(),
            Some("\u{2066}tracker.example.net:9443\u{2069}")
        );

        let third_party = sample_attachment(&["https://cdn.thirdparty.example/blob"]);
        assert!(!is_attachment_on_trusted_blossom(&third_party, &trusted));
        assert_eq!(
            attachment_display_host(&third_party, &trusted).as_deref(),
            Some("\u{2066}cdn.thirdparty.example\u{2069}")
        );

        let empty = sample_attachment(&[]);
        assert!(!is_attachment_on_trusted_blossom(&empty, &trusted));
        assert_eq!(attachment_display_host(&empty, &trusted), None);
    }
}
