//! Publish Music Track Composer (Kind 36787).
//!
//! Modernized on `ComposerShell` + `ComposerTagChips` for genres, unified
//! `HAS_SIGNER` gate, and platform timestamp (`platform::timestamp::now_secs()`).

use crate::components::toast::show_queued_toast;
use crate::components::{
    ComposerCard, ComposerField, ComposerShell, ComposerTagChips, ComposerWidth, MediaUploader,
};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::nostr_music;
use crate::utils::slugify;
use dioxus::prelude::*;
use nostrblue_ui::toast::consume_toast;

#[component]
pub fn MusicTrackNew() -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let mut title = use_signal(String::new);
    let mut audio_url = use_signal(String::new);
    let mut image_url = use_signal(String::new);
    let mut duration = use_signal(|| None::<u32>);
    let genres = use_signal(Vec::<String>::new);
    let mut ai_generated = use_signal(|| false);
    let mut is_publishing = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let content_hash = use_memo(move || {
        let duration_str = (*duration.read()).map(|d| d.to_string()).unwrap_or_default();
        let genres_joined = genres.read().join("\n");
        calculate_multi_hash(&[
            &title.read(),
            &audio_url.read(),
            &image_url.read(),
            &duration_str,
            &genres_joined,
            if *ai_generated.read() { "1" } else { "0" },
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let can_publish = !title.read().trim().is_empty()
        && !audio_url.read().trim().is_empty()
        && !*is_publishing.read()
        && *HAS_SIGNER.read();

    let handle_publish = move |_| {
        let title_val = title.read().trim().to_string();
        let audio_url_val = audio_url.read().trim().to_string();
        let image_url_val = image_url.read().trim().to_string();
        let duration_val = *duration.read();
        let genres_val = genres.read().clone();
        let ai_generated_val = *ai_generated.read();
        if title_val.is_empty() {
            error_msg.set(Some("Title is required".to_string()));
            return;
        }
        if audio_url_val.is_empty() {
            error_msg.set(Some("Audio file or URL is required".to_string()));
            return;
        }
        is_publishing.set(true);
        error_msg.set(None);
        let toast_api = toast;
        spawn(async move {
            let image = if image_url_val.is_empty() {
                None
            } else {
                Some(image_url_val)
            };
            let d_tag = format!(
                "{}-{}",
                slugify(&title_val),
                crate::platform::timestamp::now_secs()
            );
            match nostr_music::publish_track(
                d_tag,
                title_val,
                audio_url_val,
                image,
                None,
                duration_val,
                genres_val,
                ai_generated_val,
            )
            .await
            {
                Ok(_event_id) => {
                    show_queued_toast(toast_api, "Music track");
                    unsaved.mark_saved(*content_hash.peek());
                    navigator.push(crate::route_paths::music_home());
                }
                Err(e) => {
                    error_msg.set(Some(format!("Failed to publish: {e}")));
                    is_publishing.set(false);
                }
            }
        });
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::MusicIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::MusicIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-fuchsia-500"),
            title: "Publish Track".to_string(),
            subtitle: Some("Kind 36787 · Blossom audio + cover artwork".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(crate::route_paths::music_home().into()),
            submit_label: "Publish Track".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit: can_publish,
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_msg.read().clone(),
            on_dismiss_error: move |_| error_msg.set(None),

            ComposerCard {
                title: Some("Track Audio & Artwork".to_string()),
                ComposerField {
                    label: "Audio File".to_string(),
                    required: true,
                    helper: Some("Upload MP3, WAV, OGG, or FLAC (up to 100 MB) to Blossom, or paste a direct audio URL.".to_string()),
                    div { class: "space-y-2.5",
                        input {
                            r#type: "url",
                            placeholder: "https://example.com/track.mp3 or upload below",
                            class: "w-full px-3.5 py-2.5 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                            value: "{audio_url}",
                            oninput: move |e| audio_url.set(e.value()),
                        }
                        MediaUploader {
                            accept: "audio/*",
                            max_bytes: 100 * 1024 * 1024,
                            button_label: "Upload Audio to Blossom".to_string(),
                            on_upload: move |url: String| audio_url.set(url),
                        }
                    }
                    if !audio_url.read().is_empty() {
                        div { class: "mt-2 space-y-1.5",
                            audio {
                                src: "{audio_url}",
                                controls: true,
                                class: "w-full",
                            }
                            p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                "{audio_url}"
                            }
                        }
                    }
                }
                ComposerField {
                    label: "Cover Art".to_string(),
                    div { class: "space-y-2.5",
                        input {
                            r#type: "url",
                            placeholder: "https://example.com/cover.jpg or upload below",
                            class: "w-full px-3.5 py-2.5 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                            value: "{image_url}",
                            oninput: move |e| image_url.set(e.value()),
                        }
                        MediaUploader {
                            accept: "image/*",
                            button_label: "Upload Cover to Blossom".to_string(),
                            on_upload: move |url: String| image_url.set(url),
                        }
                    }
                    if !image_url.read().is_empty() {
                        div { class: "mt-2 flex items-center gap-3",
                            img {
                                src: "{image_url}",
                                alt: "Track cover",
                                class: "w-16 h-16 rounded-xl object-cover border border-border",
                            }
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-destructive hover:underline cursor-pointer",
                                onclick: move |_| image_url.set(String::new()),
                                "Remove cover"
                            }
                        }
                    }
                }
            }

            ComposerCard {
                title: Some("Track Details".to_string()),
                ComposerField {
                    label: "Title".to_string(),
                    required: true,
                    input {
                        r#type: "text",
                        placeholder: "My Awesome Track",
                        class: "w-full px-3.5 py-2.5 text-base border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }
                ComposerField {
                    label: "Duration (seconds)".to_string(),
                    input {
                        r#type: "number",
                        min: "1",
                        placeholder: "e.g. 214 (optional)",
                        class: "w-full px-3.5 py-2 text-sm border border-border rounded-xl bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                        value: "{(*duration.read()).map(|d| d.to_string()).unwrap_or_default()}",
                        oninput: move |e| {
                            duration.set(e.value().trim().parse::<u32>().ok().filter(|&d| d > 0));
                        },
                    }
                }
                ComposerField {
                    label: "Genres".to_string(),
                    ComposerTagChips {
                        tags: genres,
                        placeholder: "Add genre (e.g. electronic, rock, lofi)…".to_string(),
                        suggestions: vec![
                            "electronic".to_string(),
                            "rock".to_string(),
                            "lofi".to_string(),
                            "ambient".to_string(),
                            "indie".to_string(),
                        ],
                        disabled: *is_publishing.read(),
                    }
                }
                label { class: "flex items-center gap-2.5 pt-1 text-sm text-foreground cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "h-4 w-4 rounded border-border accent-blue-500",
                        checked: *ai_generated.read(),
                        onchange: move |e| ai_generated.set(e.checked()),
                    }
                    span { "AI-generated audio disclosure" }
                }
            }
        }
    }
}
