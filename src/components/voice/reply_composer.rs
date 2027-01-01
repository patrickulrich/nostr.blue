use super::VoiceRecorder;
use crate::components::icons::{CheckCircleIcon, MicrophoneIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalAnchor, ModalSize};
use crate::components::{BlossomServerSelect, Modal, RichContent};
use crate::stores::{blossom_store, nostr_client::HAS_SIGNER};
use crate::utils::format::format_bytes;
use crate::utils::thread_tree::invalidate_thread_tree_cache;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, EventId};

#[component]
pub fn VoiceReplyComposer(
    reply_to: NostrEvent,
    on_close: EventHandler<()>,
    on_success: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut audio_data = use_signal(|| None::<(Vec<u8>, f64, Vec<u8>, String)>);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let selected_server = use_signal(blossom_store::get_primary_server);
    let has_signer = *HAS_SIGNER.read();
    let can_publish = audio_data.read().is_some() && !*is_publishing.read() && has_signer;
    let author_pubkey = reply_to.pubkey.to_hex();
    let short_author = truncate_pubkey(&author_pubkey);
    let reply_content = reply_to.content.clone();
    let reply_tags: Vec<_> = reply_to.tags.iter().cloned().collect();
    let reply_event = reply_to.clone();

    let handle_recording_complete =
        move |(bytes, duration, waveform, mime_type): (Vec<u8>, f64, Vec<u8>, String)| {
            audio_data.set(Some((bytes, duration, waveform, mime_type)));
        };

    let handle_publish = move |_| {
        let Some((bytes, duration, waveform, mime_type)) = audio_data.peek().clone() else {
            return;
        };
        if *is_publishing.peek() || !*HAS_SIGNER.peek() {
            return;
        }
        is_publishing.set(true);
        error_message.set(None);
        let event_for_reply = reply_event.clone();
        let server_url = selected_server.peek().clone();
        let parent_root = nostr::nips::nip22::extract_root(&event_for_reply)
            .and_then(|target| match target {
                nostr::nips::nip22::CommentTarget::Event { id, .. } => Some(id.to_hex()),
                _ => None,
            })
            .or_else(|| {
                event_for_reply.tags.iter().find_map(|tag| {
                    let tag_vec = tag.clone().to_vec();
                    if tag_vec.len() >= 4 && tag_vec[0] == "e" && tag_vec[3] == "root" {
                        Some(tag_vec[1].clone())
                    } else {
                        None
                    }
                })
            });
        let thread_root_id = parent_root.unwrap_or_else(|| event_for_reply.id.to_hex());

        spawn(async move {
            let target_server = blossom_store::upload_target_for_selection(&server_url);
            match blossom_store::upload_audio(bytes, mime_type.clone(), target_server).await {
                Ok(audio_url) => {
                    match crate::stores::nostr_client::publish_voice_message_reply(
                        audio_url,
                        duration,
                        waveform,
                        event_for_reply,
                        Some(mime_type),
                    )
                    .await
                    {
                        Ok(_) => {
                            if let Ok(root_event_id) = EventId::from_hex(&thread_root_id) {
                                invalidate_thread_tree_cache(&root_event_id);
                            }
                            audio_data.set(None);
                            error_message.set(None);
                            is_publishing.set(false);
                            on_success.call(());
                        }
                        Err(e) => {
                            error_message.set(Some(format!("Failed to publish: {e}")));
                            is_publishing.set(false);
                        }
                    }
                }
                Err(e) => {
                    error_message.set(Some(format!("Failed to upload audio: {e}")));
                    is_publishing.set(false);
                }
            }
        });
    };

    let handle_cancel = move |_| {
        audio_data.set(None);
        on_close.call(());
    };

    rsx! {
        Modal {
            open,
            anchor: ModalAnchor::Top,
            size: ModalSize::Xl,
            class: "bg-card border border-border overflow-hidden".to_string(),
            on_close: Some(on_close),
            div { class: "flex items-center justify-between px-5 py-4 border-b border-border",
                div { class: "flex items-center gap-2",
                    MicrophoneIcon { class: "w-5 h-5 text-blue-500".to_string() }
                    DialogTitle { class: "text-base font-bold text-foreground", "Voice Reply" }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 hover:bg-accent rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer",
                    aria_label: "Close",
                    onclick: handle_cancel,
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }
            div { class: "px-5 py-3.5 bg-muted/35 border-b border-border/70",
                div { class: "text-xs text-muted-foreground mb-1.5",
                    "Replying to @{short_author}"
                }
                div { class: "text-sm text-foreground/90 line-clamp-3 overflow-hidden",
                    if reply_content.starts_with("http")
                        && (reply_content.contains(".mp4")
                            || reply_content.contains(".webm")
                            || reply_content.contains(".ogg")
                            || reply_content.contains(".wav"))
                    {
                        div { class: "flex items-center gap-2 text-muted-foreground",
                            MicrophoneIcon { class: "w-4 h-4 text-blue-500".to_string() }
                            span { "Voice message" }
                        }
                    } else {
                        RichContent {
                            content: reply_content,
                            tags: reply_tags,
                        }
                    }
                }
            }
            if !has_signer {
                div { class: "text-center py-8 text-sm text-muted-foreground p-5",
                    p { "Sign in to reply with voice" }
                }
            } else {
                div { class: "p-5 space-y-4 overflow-y-auto scrollbar-styled max-h-[75vh]",
                    div { class: "space-y-2",
                        VoiceRecorder { on_recording_complete: handle_recording_complete }
                        if let Some((ref bytes, dur, _, ref mime)) = *audio_data.read() {
                            div { class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-emerald-600 dark:text-emerald-400 text-xs font-medium",
                                div { class: "flex items-center gap-1.5",
                                    CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { "Ready to publish · {dur:.1}s · {format_bytes(bytes.len())}" }
                                }
                                span { class: "font-mono text-[11px] opacity-80", "{mime}" }
                            }
                        }
                    }

                    BlossomServerSelect {
                        selected: selected_server,
                        label: Some("Blossom Server".to_string()),
                        disabled: *is_publishing.read(),
                    }

                    if let Some(err) = error_message.read().as_ref() {
                        div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-xs text-destructive",
                            "{err}"
                        }
                    }

                    div { class: "flex items-center justify-end gap-2 pt-2 border-t border-border/60",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-xs font-medium border border-border hover:bg-accent rounded-full transition cursor-pointer",
                            onclick: handle_cancel,
                            disabled: *is_publishing.read(),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-5 py-2 text-xs font-semibold text-white bg-gradient-to-r from-blue-500 to-blue-600 hover:opacity-95 disabled:opacity-50 disabled:cursor-not-allowed rounded-full shadow-sm shadow-blue-500/25 transition flex items-center gap-2 cursor-pointer",
                            disabled: !can_publish,
                            onclick: handle_publish,
                            if *is_publishing.read() {
                                span { class: "inline-block w-3.5 h-3.5 border-2 border-white border-t-transparent rounded-full animate-spin" }
                                "Publishing..."
                            } else {
                                "Publish Voice Reply"
                            }
                        }
                    }
                }
            }
        }
    }
}
