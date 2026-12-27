//! Publish Podcast Episode Composer (NIP-F4 Kind 54).
//!
//! Uses `ComposerShell` + `ComposerCard` + `ComposerField`, unified `HAS_SIGNER`
//! gate, Blossom audio/artwork upload with direct URL fallback, and queues
//! publication via `publish_queue::enqueue_builder`.

use crate::components::toast::show_queued_toast;
use crate::components::{
    ComposerCard, ComposerField, ComposerShell, ComposerWidth, MediaUploader,
};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::publish_queue;
use crate::utils::podcast;
use dioxus::prelude::*;
use nostrblue_ui::toast::consume_toast;
use nostr_sdk::prelude::Tag;

fn infer_audio_mime(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    let path = lower.split('?').next().unwrap_or(&lower);
    if path.ends_with(".m4a") || path.ends_with(".mp4") {
        "audio/mp4".to_string()
    } else if path.ends_with(".ogg") || path.ends_with(".oga") {
        "audio/ogg".to_string()
    } else if path.ends_with(".opus") {
        "audio/opus".to_string()
    } else if path.ends_with(".wav") {
        "audio/wav".to_string()
    } else if path.ends_with(".flac") {
        "audio/flac".to_string()
    } else {
        "audio/mpeg".to_string()
    }
}

#[component]
pub fn PodcastEpisodeNew() -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let mut title = use_signal(String::new);
    let mut summary = use_signal(String::new);
    let mut show_notes = use_signal(String::new);
    let mut audio_url = use_signal(String::new);
    let mut image_url = use_signal(String::new);
    let mut duration_secs = use_signal(String::new);
    let mut season = use_signal(String::new);
    let mut episode_num = use_signal(String::new);
    let mut chapters_url = use_signal(String::new);
    let mut transcript_url = use_signal(String::new);
    let mut show_title = use_signal(String::new);
    let mut publish_show_meta = use_signal(|| false);
    let mut is_publishing = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            &title.read(),
            &summary.read(),
            &show_notes.read(),
            &audio_url.read(),
            &image_url.read(),
            &duration_secs.read(),
            &season.read(),
            &episode_num.read(),
            &chapters_url.read(),
            &transcript_url.read(),
            &show_title.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let can_publish = !title.read().trim().is_empty()
        && !audio_url.read().trim().is_empty()
        && !*is_publishing.read()
        && *HAS_SIGNER.read();

    let handle_publish = move |_| {
        if *is_publishing.peek() {
            return;
        }
        let title_val = title.read().trim().to_string();
        let summary_val = summary.read().trim().to_string();
        let notes_val = show_notes.read().trim().to_string();
        let audio_val = audio_url.read().trim().to_string();
        let image_val = image_url.read().trim().to_string();
        let duration_val = duration_secs.read().trim().parse::<u64>().ok().filter(|&d| d > 0);
        let season_val = season.read().trim().parse::<u32>().ok().filter(|&s| s > 0);
        let ep_val = episode_num.read().trim().parse::<u32>().ok().filter(|&n| n > 0);
        let chapters_val = chapters_url.read().trim().to_string();
        let transcript_val = transcript_url.read().trim().to_string();
        let show_title_val = show_title.read().trim().to_string();
        let also_show_meta = *publish_show_meta.read();

        if title_val.is_empty() {
            error_msg.set(Some("Episode title is required".to_string()));
            return;
        }
        if !audio_val.starts_with("https://") && !audio_val.starts_with("http://") {
            error_msg.set(Some("Please upload audio or enter a valid http(s) audio URL".to_string()));
            return;
        }

        is_publishing.set(true);
        error_msg.set(None);
        let toast_api = toast;
        spawn(async move {
            // Optional NIP-F4 show metadata (kind 10154) when creating a new Nostr podcast.
            if also_show_meta && !show_title_val.is_empty() {
                let meta_builder = podcast::build_f4_metadata_event(
                    show_title_val,
                    (!summary_val.is_empty()).then(|| summary_val.clone()),
                    (!image_val.is_empty()).then(|| image_val.clone()),
                    Vec::new(),
                    Vec::new(),
                );
                if let Err(e) = publish_queue::enqueue_builder(
                    meta_builder,
                    publish_queue::types::QueueEventType::Other("Podcast Show".to_string()),
                )
                .await
                {
                    error_msg.set(Some(format!("Failed to queue show metadata: {e}")));
                    is_publishing.set(false);
                    return;
                }
            }

            let mime = infer_audio_mime(&audio_val);
            let mut builder = podcast::build_f4_episode_event(
                title_val,
                (!summary_val.is_empty()).then_some(summary_val),
                (!image_val.is_empty()).then_some(image_val),
                audio_val,
                Some(mime),
                notes_val,
            );
            let mut extra_tags = Vec::new();
            if let Some(dur) = duration_val {
                extra_tags.push(Tag::custom("duration", vec![dur.to_string()]));
            }
            if let Some(s) = season_val {
                extra_tags.push(Tag::custom("season", vec![s.to_string()]));
            }
            if let Some(n) = ep_val {
                extra_tags.push(Tag::custom("episode", vec![n.to_string()]));
            }
            if !chapters_val.is_empty() {
                extra_tags.push(Tag::custom("chapters", vec![chapters_val]));
            }
            if !transcript_val.is_empty() {
                extra_tags.push(Tag::custom(
                    "transcript",
                    vec![transcript_val, "text/vtt".to_string()],
                ));
            }
            if !extra_tags.is_empty() {
                builder = builder.tags(extra_tags);
            }

            match publish_queue::enqueue_builder(
                builder,
                publish_queue::types::QueueEventType::Other("Podcast Episode".to_string()),
            )
            .await {
                Ok(_event_id) => {
                    show_queued_toast(toast_api, "Podcast episode");
                    unsaved.mark_saved(*content_hash.peek());
                    navigator.push(crate::route_paths::podcast_home());
                }
                Err(e) => {
                    error_msg.set(Some(format!("Failed to publish episode: {e}")));
                    is_publishing.set(false);
                }
            }
        });
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::PodcastIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::PodcastIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-indigo-500"),
            title: "Publish Episode".to_string(),
            subtitle: Some("NIP-F4 Kind 54 · Blossom audio + show notes".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(crate::route_paths::podcast_home().into()),
            submit_label: "Publish Episode".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit: can_publish,
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_msg.read().clone(),
            on_dismiss_error: move |_| error_msg.set(None),

            ComposerCard {
                title: Some("Audio & Cover Artwork".to_string()),
                ComposerField {
                    label: "Episode Audio".to_string(),
                    required: true,
                    helper: Some("Upload MP3, M4A, OGG, or Opus to Blossom, or paste a direct audio URL.".to_string()),
                    div { class: "space-y-2.5",
                        input {
                            r#type: "url",
                            placeholder: "https://example.com/episode.mp3 or upload below",
                            class: "w-full px-3.5 py-2.5 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                            value: "{audio_url}",
                            oninput: move |e| audio_url.set(e.value()),
                        }
                        MediaUploader {
                            accept: "audio/*",
                            max_bytes: 250 * 1024 * 1024,
                            button_label: "Upload Audio to Blossom".to_string(),
                            on_upload: move |url: String| audio_url.set(url),
                        }
                        if !audio_url.read().is_empty() {
                            audio {
                                src: "{audio_url}",
                                controls: true,
                                class: "w-full mt-1",
                            }
                        }
                    }
                }
                ComposerField {
                    label: "Episode Artwork".to_string(),
                    div { class: "space-y-2.5",
                        input {
                            r#type: "url",
                            placeholder: "https://example.com/artwork.jpg or upload below",
                            class: "w-full px-3.5 py-2.5 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                            value: "{image_url}",
                            oninput: move |e| image_url.set(e.value()),
                        }
                        MediaUploader {
                            accept: "image/*",
                            button_label: "Upload Cover to Blossom".to_string(),
                            on_upload: move |url: String| image_url.set(url),
                        }
                        if !image_url.read().is_empty() {
                            div { class: "flex items-center gap-3",
                                img {
                                    src: "{image_url}",
                                    alt: "Episode artwork",
                                    class: "w-16 h-16 rounded-xl object-cover border border-border",
                                    referrerpolicy: "no-referrer",
                                }
                                button {
                                    r#type: "button",
                                    class: "text-xs font-medium text-destructive hover:underline cursor-pointer",
                                    onclick: move |_| image_url.set(String::new()),
                                    "Remove artwork"
                                }
                            }
                        }
                    }
                }
            }

            ComposerCard {
                title: Some("Episode Details".to_string()),
                ComposerField {
                    label: "Title".to_string(),
                    required: true,
                    input {
                        r#type: "text",
                        placeholder: "Episode 1: Building Open Podcasting",
                        class: "w-full px-3.5 py-2.5 text-base border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }
                ComposerField {
                    label: "Short Summary".to_string(),
                    input {
                        r#type: "text",
                        placeholder: "One-line summary shown in podcast feeds",
                        class: "w-full px-3.5 py-2.5 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                        value: "{summary}",
                        oninput: move |e| summary.set(e.value()),
                    }
                }
                ComposerField {
                    label: "Show Notes (Markdown)".to_string(),
                    helper: Some("Timestamps like 04:15 or 1:02:05 become clickable jump pills on the episode page.".to_string()),
                    textarea {
                        rows: "5",
                        placeholder: "00:00 Intro\n05:30 Main topic\n\nLinks and notes…",
                        class: "w-full px-3.5 py-2.5 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y transition",
                        value: "{show_notes}",
                        oninput: move |e| show_notes.set(e.value()),
                    }
                }
                div { class: "grid grid-cols-1 sm:grid-cols-3 gap-3",
                    ComposerField {
                        label: "Duration (sec)".to_string(),
                        input {
                            r#type: "number",
                            min: "1",
                            placeholder: "e.g. 2400",
                            class: "w-full px-3 py-2 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            value: "{duration_secs}",
                            oninput: move |e| duration_secs.set(e.value()),
                        }
                    }
                    ComposerField {
                        label: "Season #".to_string(),
                        input {
                            r#type: "number",
                            min: "1",
                            placeholder: "1",
                            class: "w-full px-3 py-2 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            value: "{season}",
                            oninput: move |e| season.set(e.value()),
                        }
                    }
                    ComposerField {
                        label: "Episode #".to_string(),
                        input {
                            r#type: "number",
                            min: "1",
                            placeholder: "1",
                            class: "w-full px-3 py-2 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            value: "{episode_num}",
                            oninput: move |e| episode_num.set(e.value()),
                        }
                    }
                }
            }

            ComposerCard {
                title: Some("Podcasting 2.0 & Show Metadata (Optional)".to_string()),
                ComposerField {
                    label: "Chapters JSON URL".to_string(),
                    input {
                        r#type: "url",
                        placeholder: "https://example.com/chapters.json",
                        class: "w-full px-3.5 py-2 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        value: "{chapters_url}",
                        oninput: move |e| chapters_url.set(e.value()),
                    }
                }
                ComposerField {
                    label: "Transcript URL (VTT/SRT)".to_string(),
                    input {
                        r#type: "url",
                        placeholder: "https://example.com/transcript.vtt",
                        class: "w-full px-3.5 py-2 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        value: "{transcript_url}",
                        oninput: move |e| transcript_url.set(e.value()),
                    }
                }
                label { class: "flex items-center gap-2.5 pt-1 text-sm text-foreground cursor-pointer select-none",
                    input {
                        r#type: "checkbox",
                        class: "h-4 w-4 rounded border-border accent-blue-500",
                        checked: *publish_show_meta.read(),
                        onchange: move |e| publish_show_meta.set(e.checked()),
                    }
                    span { "Also publish/update Nostr show profile (NIP-F4 kind 10154)" }
                }
                if *publish_show_meta.read() {
                    ComposerField {
                        label: "Show Title".to_string(),
                        required: true,
                        input {
                            r#type: "text",
                            placeholder: "My Nostr Podcast",
                            class: "w-full px-3.5 py-2 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            value: "{show_title}",
                            oninput: move |e| show_title.set(e.value()),
                        }
                    }
                }
            }
        }
    }
}
