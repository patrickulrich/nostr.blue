//! Voice Message Composer (NIP-A0 · Kind 1222).
//!
//! Modernized on `ComposerShell` with `use_unsaved_changes`, `BlossomServerSelect`,
//! `ComposerTagChips`, and `NostrPublishOptionsBar`.

use crate::components::icons::CheckCircleIcon;
use crate::components::toast::show_queued_toast;
use crate::components::{
    BlossomServerSelect, ComposerCard, ComposerField, ComposerShell, ComposerTagChips,
    ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar, VoiceRecorder,
};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::{
    blossom_store,
    nostr_client::{self, HAS_SIGNER},
};
use crate::utils::format::format_bytes;
use dioxus::prelude::*;
use dioxus_primitives::toast::consume_toast;

#[component]
pub fn VoiceMessageNew() -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let mut audio_data = use_signal(|| None::<(Vec<u8>, f64, Vec<u8>, String)>);
    let hashtags = use_signal(Vec::<String>::new);
    let nostr_opts = use_signal(NostrOptionsState::default);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let selected_server = use_signal(blossom_store::get_primary_server);

    let content_hash = use_memo(move || {
        let audio_len = audio_data
            .read()
            .as_ref()
            .map(|(b, d, _, _)| format!("{}:{:.1}", b.len(), d))
            .unwrap_or_default();
        let tags_str = hashtags.read().join(",");
        calculate_multi_hash(&[&audio_len, &tags_str])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let can_publish =
        audio_data.read().is_some() && !*is_publishing.read() && *HAS_SIGNER.read();

    let handle_recording_complete =
        move |(bytes, duration, waveform, mime_type): (Vec<u8>, f64, Vec<u8>, String)| {
            log::info!(
                "Recording complete: {} bytes, duration: {}s, waveform points: {}, MIME: {}",
                bytes.len(),
                duration,
                waveform.len(),
                mime_type
            );
            audio_data.set(Some((bytes, duration, waveform, mime_type)));
        };

    let handle_publish = move |_| {
        if !can_publish {
            return;
        }
        let Some((bytes, duration, waveform, mime_type)) = audio_data.read().clone() else {
            return;
        };
        let tags_vec = hashtags.read().clone();
        let server_url = selected_server.read().clone();
        let opts = nostr_opts.read().to_publish_options();
        is_publishing.set(true);
        error_message.set(None);
        let toast_api = toast;
        spawn(async move {
            let target_server = blossom_store::upload_target_for_selection(&server_url);
            match blossom_store::upload_audio(bytes, mime_type.clone(), target_server).await {
                Ok(audio_url) => {
                    log::info!("Audio uploaded successfully: {}", audio_url);
                    match nostr_client::publish_voice_message_with_options(
                        audio_url,
                        duration,
                        waveform,
                        tags_vec,
                        Some(mime_type),
                        opts,
                    )
                    .await
                    {
                        Ok(res) => {
                            log::info!("Voice message published successfully: {}", res.event_id);
                            show_queued_toast(toast_api, "Voice message");
                            unsaved.mark_saved(*content_hash.peek());
                            is_publishing.set(false);
                            navigator.push(Route::VoiceMessages {});
                        }
                        Err(e) => {
                            log::error!("Failed to publish voice message: {}", e);
                            error_message.set(Some(format!("Failed to publish: {e}")));
                            is_publishing.set(false);
                        }
                    }
                }
                Err(e) => {
                    log::error!("Failed to upload audio: {}", e);
                    error_message.set(Some(format!("Failed to upload audio: {e}")));
                    is_publishing.set(false);
                }
            }
        });
    };

    let preview_tags: Vec<Vec<String>> = {
        let mut t = Vec::new();
        if let Some((_, dur, _, ref mime)) = *audio_data.read() {
            t.push(vec![
                "imeta".to_string(),
                format!("duration {}", dur.round() as u64),
                format!("m {mime}"),
            ]);
        }
        for tag in hashtags.read().iter() {
            t.push(vec!["t".to_string(), tag.clone()]);
        }
        t
    };

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Voice),
            title: "Voice Message".to_string(),
            subtitle: Some("NIP-A0 · Kind 1222 · Up to 60 seconds".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(Route::VoiceMessages {}),
            submit_label: "Post Voice".to_string(),
            submitting_label: "Uploading…".to_string(),
            can_submit: can_publish,
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),

            ComposerCard {
                title: Some("Audio Recording".to_string()),
                description: Some("Record up to 60 seconds. Waveform samples and duration are embedded as NIP-92 imeta.".to_string()),
                VoiceRecorder { on_recording_complete: handle_recording_complete }
                if let Some((ref bytes, dur, _, ref mime)) = *audio_data.read() {
                    div { class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-emerald-600 dark:text-emerald-400 text-xs font-medium",
                        div { class: "flex items-center gap-1.5",
                            CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Recording ready · {dur:.1}s · {format_bytes(bytes.len())}" }
                        }
                        span { class: "font-mono text-[11px] opacity-80", "{mime}" }
                    }
                }
            }

            ComposerCard {
                title: Some("Tags & Storage".to_string()),
                ComposerField {
                    label: "Hashtags".to_string(),
                    ComposerTagChips {
                        tags: hashtags,
                        placeholder: "Add tags (e.g. voicenote, podcast)…".to_string(),
                        suggestions: vec![
                            "voicenote".to_string(),
                            "nostr".to_string(),
                            "audio".to_string(),
                            "podcast".to_string(),
                        ],
                        disabled: *is_publishing.read(),
                    }
                }
                BlossomServerSelect {
                    selected: selected_server,
                    label: Some("Blossom Server".to_string()),
                    disabled: *is_publishing.read(),
                }
            }

            ComposerCard {
                title: Some("Nostr Publishing Options".to_string()),
                NostrPublishOptionsBar {
                    state: nostr_opts,
                    caps: NostrOptionsCaps::MEDIA,
                    event_kind: 1222,
                    preview_tags,
                    disabled: *is_publishing.read(),
                }
            }
        }
    }
}
