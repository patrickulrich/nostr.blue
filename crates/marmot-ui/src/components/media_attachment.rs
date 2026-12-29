//! Encrypted Marmot `imeta` attachment renderer (`encrypted-media-v2` / `v1`).
//!
//! Fetches and decrypts encrypted Blossom blobs via `MarmotUiPort`, renders
//! images/videos/audio inline (using platform object URLs on Web with automatic
//! `use_drop` revocation and base64 data URIs on native), and provides 1-tap
//! encrypted file download via `nostrblue_platform::download::save_bytes`.

use dioxus::prelude::*;
use nostrblue_core::hooks::use_stale_guard;
use nostrblue_core::lifecycle::marmot_ui_port;
use nostrblue_icons::{DownloadIcon, FileIcon, LockIcon, SpinnerIcon};
use nostrblue_platform::download::{create_object_url, revoke_object_url, save_bytes};
use nostrblue_protocol::marmot_media::{
    MarmotMediaAttachment, VerifiedMarmotMediaKind, sanitize_marmot_filename,
    verify_marmot_media_for_inline,
};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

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

    let att_key = attachment.ciphertext_sha256.clone();
    let trigger_for_effect = trigger_decrypt.clone();
    use_effect(use_reactive((&att_key, &auto_decrypt), move |(_, auto)| {
        if auto && matches!(*state.peek(), MediaState::Idle) {
            trigger_for_effect();
        }
    }));

    let filename = sanitize_marmot_filename(&attachment.filename);

    match state.read().clone() {
        MediaState::Idle => rsx! {
            button {
                r#type: "button",
                class: "inline-flex items-center gap-2 px-3 py-2 rounded-xl border border-border bg-muted/50 hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                onclick: move |_| trigger_decrypt(),
                LockIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                span { class: "truncate max-w-[200px]", "Decrypt {filename}" }
            }
        },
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
