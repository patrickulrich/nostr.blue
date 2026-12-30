//! Encrypted Marmot `imeta` attachment renderer (`encrypted-media-v2` / `v1`).
//!
//! Fetches and decrypts encrypted Blossom blobs via `MarmotUiPort`, renders
//! images/videos/audio inline (using platform object URLs on Web with automatic
//! `use_drop` revocation and base64 data URIs on native), and provides 1-tap
//! encrypted file download via `nostrblue_platform::download::save_bytes`.

use dioxus::prelude::*;
use nostrblue_core::hooks::use_stale_guard;
use nostrblue_core::lifecycle::marmot_ui_port;
use nostrblue_core::stores::media::blossom_store;
use nostrblue_core::utils::validation::{is_public_media_url, parse_http_url};
use nostrblue_icons::{DownloadIcon, FileIcon, LockIcon, SpinnerIcon};
use nostrblue_platform::download::{create_object_url, revoke_object_url, save_bytes};
use nostrblue_protocol::marmot_media::{
    MarmotMediaAttachment, VerifiedMarmotMediaKind, sanitize_marmot_filename,
    verify_marmot_media_for_inline,
};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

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

/// Extract a human-readable host label (`host` or `host:port`) for the first
/// untrusted locator in `attachment`, used in the explicit click-to-load prompt.
pub(crate) fn attachment_display_host(
    attachment: &MarmotMediaAttachment,
    trusted_servers: &[String],
) -> Option<String> {
    let urls = attachment.blossom_urls();
    let candidate = urls
        .iter()
        .find(|url| !is_url_on_trusted_blossom_origin(url, trusted_servers))
        .or_else(|| urls.first())?;
    let parsed = parse_http_url(candidate.trim())?;
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    match parsed.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host.to_string()),
    }
}

#[derive(Clone, PartialEq)]
enum MediaState {
    Idle,
    Loading,
    Ready {
        kind: VerifiedMarmotMediaKind,
        src: Option<String>,
        is_object_url: bool,
        bytes: Vec<u8>,
    },
    Failed(String),
}

#[component]
pub fn MarmotMediaAttachmentView(
    group_id: String,
    attachment: MarmotMediaAttachment,
    #[props(default = true)] auto_decrypt: bool,
    #[props(default = false)] compact_emoji: bool,
) -> Element {
    let toast = consume_toast();
    let mut state = use_signal(|| MediaState::Idle);
    let stale = use_stale_guard();

    use_drop(move || {
        if let MediaState::Ready {
            src: Some(src),
            is_object_url: true,
            ..
        } = state.peek().clone()
        {
            revoke_object_url(Some(&src));
        }
    });

    let trigger_decrypt = {
        let gid = group_id.clone();
        let att = attachment.clone();
        move || {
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
                        let verified_kind =
                            verify_marmot_media_for_inline(&att.media_type, &bytes);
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
                            src,
                            is_object_url,
                            bytes,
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
    let should_auto_decrypt = auto_decrypt && is_trusted_origin;
    let untrusted_host = (!is_trusted_origin)
        .then(|| attachment_display_host(&attachment, &trusted_servers))
        .flatten();

    let att_key = attachment.ciphertext_sha256.clone();
    let trigger_for_effect = trigger_decrypt.clone();
    use_effect(use_reactive(
        (&att_key, &should_auto_decrypt),
        move |(_, auto)| {
            if auto && matches!(*state.peek(), MediaState::Idle) {
                trigger_for_effect();
            }
        },
    ));

    let filename = sanitize_marmot_filename(&attachment.filename);
    let idle_label = if !is_trusted_origin {
        match untrusted_host {
            Some(ref host) => format!("Load encrypted attachment (from {host})"),
            None => "Load encrypted attachment".to_string(),
        }
    } else {
        format!("Decrypt {filename}")
    };

    match state.read().clone() {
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
                            trigger_decrypt();
                        },
                        LockIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                    }
                }
            } else {
                rsx! {
                    button {
                        r#type: "button",
                        title: "{filename}",
                        class: "inline-flex items-center gap-2 px-3 py-2 rounded-xl border border-border bg-muted/50 hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer max-w-full",
                        onclick: move |_| trigger_decrypt(),
                        LockIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                        span { class: "truncate", "{idle_label}" }
                    }
                }
            }
        }
        MediaState::Loading => rsx! {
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
        },
        MediaState::Failed(err) => rsx! {
            div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive space-y-1",
                p { class: "font-medium truncate", "Couldn't decrypt {filename}" }
                p { class: "text-[11px] opacity-80 break-words", "{err}" }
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
        },
        MediaState::Ready {
            kind, src, bytes, ..
        } => match (kind, src) {
            (VerifiedMarmotMediaKind::Image(safe_mime), Some(src)) => {
                if compact_emoji {
                    return rsx! {
                        img {
                            src: "{src}",
                            alt: "{filename}",
                            class: "inline-block w-6 h-6 object-contain align-middle",
                        }
                    };
                }
                rsx! {
                    div { class: "group relative inline-block max-w-full overflow-hidden rounded-xl border border-border/60 bg-muted/30",
                        img {
                            src: "{src}",
                            alt: "{filename}",
                            class: "max-h-72 max-w-full object-contain block",
                        }
                        button {
                            r#type: "button",
                            title: "Download",
                            class: "absolute top-2 right-2 p-1.5 rounded-lg bg-background/85 backdrop-blur-xs border border-border/70 text-foreground opacity-0 group-hover:opacity-100 transition cursor-pointer",
                            onclick: move |_| {
                                if let Err(e) = save_bytes(&filename, &bytes, safe_mime) {
                                    toast.error(format!("Download failed: {e}"), ToastOptions::new());
                                }
                            },
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }
            (VerifiedMarmotMediaKind::Video(_), Some(src)) => {
                rsx! {
                    video {
                        src: "{src}",
                        controls: true,
                        class: "max-h-72 max-w-full rounded-xl border border-border/60 bg-black",
                    }
                }
            }
            (VerifiedMarmotMediaKind::Audio(_), Some(src)) => {
                rsx! {
                    audio {
                        src: "{src}",
                        controls: true,
                        class: "max-w-full",
                    }
                }
            }
            _ => {
                rsx! {
                    div { class: "inline-flex items-center gap-2.5 px-3 py-2 rounded-xl border border-border bg-card max-w-xs",
                        FileIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        span { class: "text-xs font-medium text-foreground truncate flex-1", "{filename}" }
                        button {
                            r#type: "button",
                            class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                            title: "Save file",
                            onclick: move |_| {
                                if let Err(e) = save_bytes(&filename, &bytes, "application/octet-stream") {
                                    toast.error(format!("Download failed: {e}"), ToastOptions::new());
                                }
                            },
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }
        },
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
            Some("tracker.example.net:9443")
        );

        let third_party = sample_attachment(&["https://cdn.thirdparty.example/blob"]);
        assert!(!is_attachment_on_trusted_blossom(&third_party, &trusted));
        assert_eq!(
            attachment_display_host(&third_party, &trusted).as_deref(),
            Some("cdn.thirdparty.example")
        );

        let empty = sample_attachment(&[]);
        assert!(!is_attachment_on_trusted_blossom(&empty, &trusted));
        assert_eq!(attachment_display_host(&empty, &trusted), None);
    }
}
