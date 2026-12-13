//! The video composer: upload a video and a thumbnail, title it, publish it.

use crate::components::MediaUploader;
use crate::components::icons::ArrowLeftIcon;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::auth_store;
use dioxus::prelude::*;

/// How the two kinds of video differ.
#[derive(Clone, Copy, PartialEq, Eq)]
enum VideoKind {
    /// Landscape: a video.
    Video,
    /// Portrait, for the vertical feed: a short.
    Short,
}

impl VideoKind {
    fn from_portrait(portrait: bool) -> Self {
        if portrait { Self::Short } else { Self::Video }
    }

    fn heading(self) -> &'static str {
        match self {
            Self::Video => "Upload Video",
            Self::Short => "Create Short",
        }
    }

    fn video_label(self) -> &'static str {
        match self {
            Self::Video => "Video * (Landscape/Horizontal)",
            Self::Short => "Video * (Portrait/Vertical - Verts)",
        }
    }

    /// The preview's classes: the box around it (a short's is centred), the
    /// video's, and the thumbnail's.
    fn preview_classes(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Video => (
                "mb-4",
                "w-full aspect-video bg-black rounded-lg",
                "w-full max-w-md aspect-video object-cover rounded-lg border border-border",
            ),
            Self::Short => (
                "mb-4 flex justify-center",
                "max-w-sm aspect-[9/16] bg-black rounded-lg",
                "max-w-sm aspect-[9/16] object-cover rounded-lg border border-border",
            ),
        }
    }

    fn placeholders(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Video => (
                "Give your video a title",
                "Describe your video...",
                "video, tutorial, nostr (comma separated)",
            ),
            Self::Short => (
                "Give your short a title",
                "Describe your short...",
                "verts, viral, funny (comma separated)",
            ),
        }
    }

    fn hint(self) -> Option<&'static str> {
        match self {
            Self::Video => None,
            Self::Short => Some("Upload a vertical/portrait video (9:16 aspect ratio recommended)"),
        }
    }
}

/// The video composer. `portrait` for a short (published to the vertical
/// feed), landscape for a video.
#[component]
pub fn VideoComposerForm(portrait: bool) -> Element {
    let navigator = navigator();
    let kind = VideoKind::from_portrait(portrait);
    let mut title = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut video_url = use_signal(|| None::<String>);
    let mut thumbnail_url = use_signal(String::new);
    let mut hashtags = use_signal(String::new);
    let mut is_publishing = use_signal(|| false);
    let mut show_video_uploader = use_signal(|| true);
    let mut show_thumbnail_uploader = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);
    // Leaving with a composer that has something in it asks first (on the web).
    let content_hash = use_memo(move || {
        let video = video_url.read().clone().unwrap_or_default();
        calculate_multi_hash(&[
            &title.read(),
            &description.read(),
            &video,
            &thumbnail_url.read(),
            &hashtags.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let is_authenticated = use_memo(move || auth_store::AUTH_STATE.read().is_authenticated);
    let can_publish =
        title.read().chars().count() > 0 && video_url.read().is_some() && !*is_publishing.read();
    let handle_close = move |_| {
        navigator.go_back();
    };
    let handle_video_uploaded = move |url: String| {
        video_url.set(Some(url.clone()));
        show_video_uploader.set(false);
        log::info!("Video uploaded: {}", url);
    };
    let handle_thumbnail_uploaded = move |url: String| {
        thumbnail_url.set(url.clone());
        show_thumbnail_uploader.set(false);
        log::info!("Thumbnail uploaded: {}", url);
    };
    let handle_publish = move |_| {
        if !can_publish {
            return;
        }
        let title_val = title.read().clone();
        let description_val = description.read().clone();
        let video_url_val = video_url.read().clone().unwrap_or_default();
        let thumbnail_url_val = thumbnail_url.read().clone();
        let hashtags_val = hashtags.read().clone();
        is_publishing.set(true);
        error_message.set(None);
        spawn(async move {
            let tags_vec: Vec<String> = hashtags_val
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            match crate::stores::nostr_client::publish_video(
                title_val,
                description_val,
                video_url_val,
                thumbnail_url_val,
                tags_vec,
                portrait,
            )
            .await
            {
                Ok(event_id) => {
                    log::info!("Video published successfully: {}", event_id);
                    unsaved.mark_saved(*content_hash.read());
                    is_publishing.set(false);
                    navigator.push(crate::routes::Route::Videos {});
                }
                Err(e) => {
                    log::error!("Failed to publish video: {}", e);
                    error_message.set(Some(format!("Failed to publish: {}", e)));
                    is_publishing.set(false);
                }
            }
        });
    };
    use_effect(move || {
        if !*is_authenticated.read() {
            navigator.push(crate::routes::Route::Home {
                list: String::new(),
            });
        }
    });
    if !*is_authenticated.read() {
        return rsx! {
            div { class: "flex items-center justify-center h-screen", "Redirecting..." }
        };
    }
    let (preview_box, video_class, thumbnail_class) = kind.preview_classes();
    let (title_placeholder, description_placeholder, hashtags_placeholder) = kind.placeholders();

    rsx! {
        div { class: "min-h-screen bg-background",
            div { class: "border-b border-border bg-background sticky top-0 z-10",
                div { class: "max-w-4xl mx-auto px-4 py-4 flex items-center justify-between",
                    div { class: "flex items-center gap-4",
                        button {
                            class: "text-muted-foreground hover:text-foreground transition",
                            onclick: handle_close,
                            ArrowLeftIcon { class: "w-6 h-6".to_string() }
                        }
                        h1 { class: "text-2xl font-bold", "{kind.heading()}" }
                    }
                    button {
                        class: if can_publish { "px-6 py-2 bg-blue-500 hover:bg-blue-600 text-white font-bold rounded-full transition" } else { "px-6 py-2 bg-gray-300 text-gray-500 font-bold rounded-full cursor-not-allowed" },
                        disabled: !can_publish,
                        onclick: handle_publish,
                        if *is_publishing.read() {
                            "Publishing..."
                        } else {
                            "Post"
                        }
                    }
                }
            }
            div { class: "max-w-4xl mx-auto px-4 py-8",
                if let Some(err) = error_message.read().as_ref() {
                    div { class: "mb-4 p-4 bg-red-100 dark:bg-red-900/20 border border-red-300 dark:border-red-800 rounded-lg text-red-800 dark:text-red-200",
                        "{err}"
                    }
                }
                div { class: "space-y-6",
                    div {
                        label { class: "block text-sm font-medium mb-2", "{kind.video_label()}" }
                        if let Some(url) = video_url.read().as_ref() {
                            div { class: "{preview_box}",
                                video {
                                    src: "{url}",
                                    class: "{video_class}",
                                    controls: true,
                                }
                                button {
                                    class: "mt-2 text-sm text-red-500 hover:text-red-600",
                                    onclick: move |_| {
                                        video_url.set(None);
                                        show_video_uploader.set(true);
                                    },
                                    "Remove video"
                                }
                            }
                        } else if *show_video_uploader.read() {
                            MediaUploader {
                                accept: "video/*",
                                on_upload: handle_video_uploaded
                            }
                        }
                        if let Some(hint) = kind.hint() {
                            p { class: "mt-2 text-xs text-muted-foreground", "{hint}" }
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Thumbnail (optional)" }
                        if !thumbnail_url.read().is_empty() {
                            div { class: "{preview_box}",
                                img {
                                    src: "{thumbnail_url}",
                                    class: "{thumbnail_class}",
                                }
                                button {
                                    class: "mt-2 text-sm text-red-500 hover:text-red-600",
                                    onclick: move |_| {
                                        thumbnail_url.set(String::new());
                                        show_thumbnail_uploader.set(true);
                                    },
                                    "Remove thumbnail"
                                }
                            }
                        } else if *show_thumbnail_uploader.read() {
                            MediaUploader {
                                accept: "image/*",
                                on_upload: handle_thumbnail_uploaded
                            }
                        } else {
                            button {
                                class: "px-4 py-2 bg-accent hover:bg-accent/80 text-foreground rounded-lg transition",
                                onclick: move |_| show_thumbnail_uploader.set(true),
                                "+ Add thumbnail"
                            }
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Title *" }
                        input {
                            r#type: "text",
                            class: "w-full px-4 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                            placeholder: "{title_placeholder}",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Description (optional)" }
                        textarea {
                            class: "w-full px-4 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500 resize-none",
                            rows: 4,
                            placeholder: "{description_placeholder}",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Hashtags (optional)" }
                        input {
                            r#type: "text",
                            class: "w-full px-4 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                            placeholder: "{hashtags_placeholder}",
                            value: "{hashtags}",
                            oninput: move |e| hashtags.set(e.value()),
                        }
                    }
                }
            }
        }
    }
}
