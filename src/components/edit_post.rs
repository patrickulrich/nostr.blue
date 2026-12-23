use crate::components::icons::{CameraIcon, XIcon};
use crate::components::{EmojiPicker, GifPicker, MediaUploader, MentionAutocomplete, RichContent};
use crate::hooks::use_composer_editor::{use_composer_editor, ComposerConfig};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::edit_cache;
use crate::stores::nostr_client::{edits, HAS_SIGNER};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::event::Event as NostrEvent;
use std::time::Duration;
use crate::components::Modal;
use crate::components::modal::DialogTitle;
use crate::components::modal::ModalAnchor;
use crate::components::modal::ModalSize;

const MAX_LENGTH: usize = 5000;

#[component]
pub fn EditPostView(
    original_event: NostrEvent,
    on_close: EventHandler<()>,
    on_success: EventHandler<NostrEvent>,
    #[props(default)] prefill_content: Option<String>,
    #[props(default)] is_proposal: bool,
) -> Element {
    let open = use_signal(|| true);
    let initial_content = prefill_content
        .clone()
        .unwrap_or_else(|| original_event.content.clone());
    let editor = use_composer_editor(ComposerConfig {
        draft_context: None,
        initial_content,
        initial_mentions: Vec::new(),
    });
    let content = editor.content;
    let mut is_publishing = use_signal(|| false);
    let mut show_media_uploader = editor.show_media_uploader;
    let mut uploaded_media = use_signal(Vec::<String>::new);
    let toast = consume_toast();
    let content_hash = use_memo(move || {
        let media = uploaded_media.read().join("\0");
        calculate_multi_hash(&[&content.read(), &media])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let content_len = content.read().len();
    let media_len = if !uploaded_media.read().is_empty() {
        let separator_len = if content_len > 0 { 2 } else { 0 };
        let urls_with_newlines: usize = uploaded_media.read().iter().map(|url| url.len() + 1).sum();
        separator_len + urls_with_newlines
    } else {
        0
    };
    let char_count = content_len + media_len;
    let remaining = MAX_LENGTH.saturating_sub(char_count);
    let is_over_limit = char_count > MAX_LENGTH;
    let show_warning = remaining < 100 && !is_over_limit;

    let has_signer = *HAS_SIGNER.read();
    let can_publish = char_count > 0 && !is_over_limit && !*is_publishing.read() && has_signer;

    let counter_color = if is_over_limit {
        "text-destructive"
    } else if show_warning {
        "text-amber-500"
    } else {
        "text-muted-foreground"
    };

    let author_pubkey = original_event.pubkey.to_hex();
    let short_author = format_npub_short(&author_pubkey);
    let reply_content = original_event.content.clone();
    let reply_tags: Vec<_> = original_event.tags.iter().cloned().collect();

    let mut thread_participants = Vec::new();
    thread_participants.push(original_event.pubkey);
    for public_key in original_event.tags.public_keys() {
        if !thread_participants.contains(&public_key) {
            thread_participants.push(public_key);
        }
    }

    let title = if is_proposal {
        "Propose an Edit"
    } else {
        "Edit Post"
    };
    let subtitle = if is_proposal {
        format!("Proposing edit for post by @{short_author}")
    } else {
        format!("Editing post by @{short_author}")
    };
    let placeholder = if is_proposal {
        "Propose your edit...".to_string()
    } else {
        "Edit your post...".to_string()
    };
    let save_label = if is_proposal {
        "Send Proposal"
    } else {
        "Save Edit"
    };
    let notify_pubkey = if is_proposal {
        Some(original_event.pubkey)
    } else {
        None
    };

    let handle_media_uploaded = move |url: String| {
        uploaded_media.write().push(url);
        show_media_uploader.set(false);
    };

    let mut handle_remove_media = move |index: usize| {
        let mut media = uploaded_media.write();
        if index < media.len() {
            media.remove(index);
        }
    };

    let handle_emoji_selected = move |selection: crate::utils::custom_emoji::EmojiSelection| {
        editor.handle_emoji_selected(selection);
    };

    let handle_gif_selected = move |gif_url: String| {
        editor.handle_gif_selected(gif_url);
    };

    let handle_publish = move |_| {
        // Wire format: pretty @Name labels become nostr:nprofile URIs.
        let mut content_value = editor.materialized_content();
        if !uploaded_media.read().is_empty() {
            if !content_value.is_empty() {
                content_value.push_str("\n\n");
            }
            for url in uploaded_media.read().iter() {
                content_value.push_str(url);
                content_value.push('\n');
            }
        }

        if content_value.is_empty() || is_over_limit {
            return;
        }

        is_publishing.set(true);

        let content_for_publish = content_value.clone();
        let toast_for_async = toast;
        let original_event_clone = original_event.clone();
        let notify = notify_pubkey;

        spawn(async move {
            match edits::publish_edit(
                &original_event_clone,
                content_for_publish,
                None,
                notify,
            )
            .await
            {
                Ok(result) => {
                    if result.publish.is_success() {
                        log::info!("Edit published: {}", result.publish.event_id);
                        // The stored original supplies the author the edit
                        // must be checked against.
                        edit_cache::process_edit_event(
                            &original_event_clone.id,
                            &result.event,
                            original_event_clone.pubkey,
                        );
                        unsaved.mark_saved(*content_hash.peek());
                        editor.clear();
                        uploaded_media.set(Vec::new());
                        unsaved.reset();
                        on_success.call(original_event_clone);
                    } else {
                        toast_for_async.error(
                            "Failed to publish edit".to_string(),
                            ToastOptions::new()
                                .description("No relay accepted the event")
                                .duration(Duration::from_secs(3)),
                        );
                    }
                }
                Err(e) => {
                    log::error!("Failed to publish edit: {}", e);
                    toast_for_async.error(
                        "Failed to publish edit".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3)),
                    );
                }
            }

            is_publishing.set(false);
        });
    };

    let handle_cancel = move |_| {
        editor.clear();
        uploaded_media.set(Vec::new());
        unsaved.reset();
        on_close.call(());
    };

    rsx! {
        Modal {
            open: open,
            anchor: ModalAnchor::Top,
            size: ModalSize::Xl,
            class: "max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                unsaved.reset();
                on_close.call(());
            })),
            div { class: "flex items-center justify-between p-4 border-b border-border",
                DialogTitle { class: "text-lg font-bold text-foreground", "{title}" }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 text-muted-foreground hover:text-foreground hover:bg-accent rounded-full transition cursor-pointer",
                    onclick: handle_cancel,
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-4 bg-muted/40 border-b border-border",
                div { class: "text-sm text-muted-foreground mb-2",
                    "{subtitle}"
                }
                div { class: "text-sm text-foreground/85 line-clamp-3 overflow-hidden",
                    RichContent {
                        content: reply_content.clone(),
                        tags: reply_tags.clone(),
                    }
                }
            }
            if !has_signer {
                div { class: "text-center py-8 text-muted-foreground p-4",
                    p { "Sign in to edit" }
                }
            } else {
                div { class: "p-4",
                    MentionAutocomplete {
                        content,
                        on_input: move |new_value: String| {
                            editor.handle_text_input(new_value);
                        },
                        placeholder,
                        rows: 6,
                        disabled: *is_publishing.read(),
                        thread_participants: thread_participants.clone(),
                        cursor_position: Some(editor.cursor_position),
                        textarea_id: Some(editor.textarea_id),
                        mention_ranges: Some(editor.mentions),
                    }
                    div { class: "text-sm {counter_color}",
                        if is_over_limit {
                            span { "Over limit by {char_count - MAX_LENGTH}" }
                        } else {
                            span { "{char_count} / {MAX_LENGTH}" }
                        }
                    }
                    if *show_media_uploader.read() {
                        div { class: "mt-3",
                            MediaUploader {
                                on_upload: handle_media_uploaded,
                                button_label: "Upload Media",
                            }
                        }
                    }
                    if !uploaded_media.read().is_empty() {
                        div { class: "mt-3 space-y-2",
                            p { class: "text-sm font-medium", "Uploaded Media:" }
                            for (index , url) in uploaded_media.read().iter().enumerate() {
                                div {
                                    key: "{index}",
                                    class: "flex items-center gap-2 p-2 bg-accent rounded-lg",
                                    if url.ends_with(".mp4") || url.ends_with(".webm") || url.contains("video") {
                                        span { class: "text-sm", "Video" }
                                    } else {
                                        span { class: "text-sm", "Image" }
                                    }
                                    a {
                                        class: "text-sm text-primary hover:underline truncate flex-1",
                                        href: "{url}",
                                        target: "_blank",
                                        "{url}"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-1 text-xs text-destructive hover:bg-destructive/10 rounded transition cursor-pointer",
                                        onclick: move |_| handle_remove_media(index),
                                        "Remove"
                                    }
                                }
                            }
                        }
                    }
                    div { class: "mt-3 flex items-center justify-between",
                        div { class: "flex gap-2",
                            button {
                                class: if *show_media_uploader.read() { "p-2 rounded-full bg-primary text-primary-foreground transition" } else { "p-2 rounded-full hover:bg-accent transition" },
                                title: "Add media",
                                onclick: move |_| {
                                    let current = *show_media_uploader.read();
                                    show_media_uploader.set(!current);
                                },
                                disabled: *is_publishing.read(),
                                CameraIcon { class: "w-5 h-5".to_string() }
                            }
                            EmojiPicker {
                                on_emoji_selected: handle_emoji_selected,
                                icon_only: true,
                            }
                            GifPicker {
                                on_gif_selected: handle_gif_selected,
                                icon_only: true,
                            }
                        }
                        div { class: "flex gap-2",
                            button {
                                class: "px-4 py-2 text-sm font-medium hover:bg-accent rounded-full transition",
                                onclick: handle_cancel,
                                disabled: *is_publishing.read(),
                                "Cancel"
                            }
                            button {
                                class: "px-6 py-2 text-sm font-bold text-white bg-blue-500 hover:bg-blue-600 disabled:opacity-50 disabled:cursor-not-allowed rounded-full transition flex items-center gap-2",
                                disabled: !can_publish,
                                onclick: handle_publish,
                                if *is_publishing.read() {
                                    span { class: "inline-block w-4 h-4 border-2 border-white border-t-transparent rounded-full animate-spin" }
                                    "Saving..."
                                } else {
                                    "{save_label}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
