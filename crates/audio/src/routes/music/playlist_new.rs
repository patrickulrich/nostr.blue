use crate::components::composer::{
    ComposerCard, ComposerField, ComposerShell, ComposerTagChips, ComposerWidth,
};
use crate::components::toast::show_queued_toast;
use crate::components::MediaUploader;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::nostr_music;
use crate::utils::slugify;
use dioxus::prelude::*;
use nostrblue_ui::toast::consume_toast;

#[component]
pub fn MusicPlaylistNew() -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let mut title = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut image_url = use_signal(String::new);
    let mut is_public = use_signal(|| true);
    let mut is_collaborative = use_signal(|| false);
    let categories = use_signal(Vec::<String>::new);
    let mut is_publishing = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let content_hash = use_memo(move || {
        let categories_joined = categories.read().join("\n");
        calculate_multi_hash(&[
            &title.read(),
            &description.read(),
            &image_url.read(),
            if *is_public.read() { "public" } else { "private" },
            if *is_collaborative.read() {
                "collaborative"
            } else {
                "solo"
            },
            &categories_joined,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let handle_publish = use_callback(move |_: ()| {
        if *is_publishing.peek() {
            return;
        }
        let title_val = title.read().trim().to_string();
        let description_val = description.read().trim().to_string();
        let image_url_val = image_url.read().trim().to_string();
        let is_public_val = *is_public.read();
        let is_collaborative_val = *is_collaborative.read();
        let categories_val = categories.read().clone();
        if title_val.is_empty() {
            error_msg.set(Some("Title is required".to_string()));
            return;
        }
        is_publishing.set(true);
        error_msg.set(None);
        let toast_api = toast;
        spawn(async move {
            let description = if description_val.is_empty() {
                None
            } else {
                Some(description_val)
            };
            let image = if image_url_val.is_empty() {
                None
            } else {
                Some(image_url_val)
            };
            let d_tag = format!(
                "{}-{}",
                slugify(&title_val),
                crate::platform::timestamp::now_secs(),
            );
            match nostr_music::publish_playlist(
                d_tag,
                title_val,
                description,
                image,
                Vec::new(),
                categories_val,
                is_public_val,
                is_collaborative_val,
            )
            .await
            {
                Ok(_event_id) => {
                    show_queued_toast(toast_api, "Music playlist");
                    unsaved.mark_saved(*content_hash.peek());
                    navigator.push(crate::route_paths::music_home());
                }
                Err(e) => {
                    error_msg.set(Some(format!("Failed to create playlist: {}", e)));
                    is_publishing.set(false);
                }
            }
        });
    });

    let can_submit =
        !*is_publishing.read() && !title.read().trim().is_empty() && *HAS_SIGNER.read();

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::MusicIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::MusicIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-fuchsia-500"),
            title: "Create Playlist".to_string(),
            subtitle: Some("Curated Nostr music playlist".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(crate::route_paths::music_home().into()),
            submit_label: "Create Playlist".to_string(),
            submitting_label: "Creating…".to_string(),
            can_submit,
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            error: error_msg.read().clone(),
            on_dismiss_error: move |_| error_msg.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some("Playlist Details".to_string()),
                ComposerField { label: "Title".to_string(), required: true,
                    input {
                        r#type: "text",
                        placeholder: "My Awesome Playlist",
                        class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }
                ComposerField { label: "Description".to_string(),
                    textarea {
                        placeholder: "What's this playlist about?",
                        rows: "3",
                        class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                        value: "{description}",
                        oninput: move |e| description.set(e.value()),
                    }
                }
                ComposerField { label: "Cover Image".to_string(),
                    div { class: "space-y-2.5",
                        input {
                            r#type: "url",
                            placeholder: "https://example.com/cover.jpg or upload below",
                            class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            value: "{image_url}",
                            oninput: move |e| image_url.set(e.value()),
                        }
                        MediaUploader {
                            accept: "image/*",
                            button_label: "Upload Cover to Blossom".to_string(),
                            on_upload: move |url: String| image_url.set(url),
                        }
                    }
                }
                ComposerField { label: "Categories".to_string(),
                    ComposerTagChips {
                        tags: categories,
                        placeholder: "chill, workout, synthwave…".to_string(),
                    }
                }
            }

            ComposerCard {
                title: Some("Visibility & Collaboration".to_string()),
                label { class: "flex items-center gap-3 cursor-pointer select-none",
                    input {
                        r#type: "checkbox",
                        id: "is-public",
                        class: "w-4 h-4 rounded border-border accent-blue-500",
                        checked: *is_public.read(),
                        onchange: move |e| is_public.set(e.checked()),
                    }
                    span { class: "text-sm text-foreground", "Public playlist" }
                }
                label { class: "flex items-center gap-3 cursor-pointer select-none",
                    input {
                        r#type: "checkbox",
                        id: "is-collaborative",
                        class: "w-4 h-4 rounded border-border accent-blue-500",
                        checked: *is_collaborative.read(),
                        onchange: move |e| is_collaborative.set(e.checked()),
                    }
                    span { class: "text-sm text-foreground",
                        "Allow others to add tracks (collaborative)"
                    }
                }
                p { class: "text-xs text-muted-foreground pt-1 leading-relaxed",
                    "After creating the playlist, use the add-to-playlist action on any Nostr track from search results, your library, or any playlist view."
                }
            }
        }
    }
}
