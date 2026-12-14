use crate::components::{ComposerBody, DraftDiscardModal};
use crate::components::toast::show_queued_toast;
use crate::hooks::use_composer_editor::{use_composer_editor, restore_draft_or_empty, ComposerConfig};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::{auth_store, feed_cache, nostr_client::publish_note_tracked};
use crate::utils::repost::FeedItem;
use dioxus::prelude::*;
use dioxus_primitives::toast::consume_toast;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::components::Modal;
use crate::components::modal::DialogTitle;
use crate::components::modal::ModalAnchor;
use crate::components::modal::ModalSize;

#[derive(Clone, PartialEq)]
pub enum NoteMode {
    Inline,
    FullPage { quote: Option<String> },
}

#[component]
pub fn NoteComposer(mode: NoteMode) -> Element {
    let open = use_signal(|| true);
    let navigator = navigator();
    let toast = consume_toast();
    let mut is_focused = use_signal(|| false);
    let mut publish_feedback = use_signal(|| Option::<(bool, String)>::None);
    let feedback_version = use_stale_guard();
    let mut show_discard = use_signal(|| false);
    let mut show_post_options = use_signal(|| false);
    let mut zapraiser_sats_input = use_signal(String::new);
    let mut schedule_delay_mins = use_signal(|| 0u64);
    let is_authenticated = use_memo(move || auth_store::AUTH_STATE.read().is_authenticated);

    let (draft_content, draft_mentions) = restore_draft_or_empty("root");
    let (initial_content, initial_mentions) = match &mode {
        NoteMode::FullPage { quote: Some(q) } => {
            // Quote sessions never load the persisted root draft and are not
            // persisted themselves (see draft_context below).
            let clean = q.strip_prefix("nostr:").unwrap_or(q);
            (format!("\nnostr:{}", clean), Vec::new())
        }
        _ => (draft_content, draft_mentions),
    };

    // Quote sessions are ephemeral: persisting their content under the "root"
    // draft context would clobber the user's regular home-composer draft.
    let quote_present = matches!(&mode, NoteMode::FullPage { quote: Some(_) });
    let editor = use_composer_editor(ComposerConfig {
        draft_context: if quote_present {
            None
        } else {
            Some("root".to_string())
        },
        initial_content,
        initial_mentions,
    });
    let content_hash = use_memo(move || {
        let body = editor.content.read();
        let cw = editor.sensitive_reason.read();
        calculate_multi_hash(&[&body, &cw])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let mode_for_publish = mode.clone();
    let handle_publish = move |_| {
        // Wire format: pretty @Name labels become nostr:nprofile URIs.
        let content_value = editor.materialized_content();
        if content_value.is_empty() || *editor.is_over_limit.read() {
            return;
        }
        let mut is_publishing = editor.is_publishing;
        is_publishing.set(true);

        let content_warning = if *editor.is_sensitive.read() {
            let reason = editor.sensitive_reason.read().clone();
            Some(reason).filter(|r| !r.is_empty()).or(Some(String::new()))
        } else {
            None
        };
        let is_protected = *editor.is_protected.read();
        let mut extra_tags: Vec<Vec<String>> = Vec::new();
        if let Ok(target_sats) = zapraiser_sats_input.read().trim().parse::<u64>() {
            if target_sats > 0 {
                extra_tags.push(vec![
                    "zapraiser".to_string(),
                    target_sats.saturating_mul(1000).to_string(),
                ]);
            }
        }
        let delay_mins = *schedule_delay_mins.read();

        if delay_mins > 0 {
            let mut content = editor.content;
            let mut show_media_uploader = editor.show_media_uploader;
            let nav = navigator;
            let is_fullpage = matches!(mode_for_publish, NoteMode::FullPage { .. });
            let toast_api = toast;
            let publish_at = crate::platform::timestamp::now_secs() + delay_mins.saturating_mul(60);
            spawn(async move {
                match crate::stores::content::scheduled_posts::schedule_post(
                    content_value,
                    extra_tags,
                    content_warning,
                    is_protected,
                    publish_at,
                )
                .await
                {
                    Ok(_) => {
                        toast_api.success(
                            format!("Scheduled for +{delay_mins}m"),
                            dioxus_primitives::toast::ToastOptions::new()
                                .duration(std::time::Duration::from_secs(3)),
                        );
                        content.set(String::new());
                        zapraiser_sats_input.set(String::new());
                        schedule_delay_mins.set(0);
                        show_post_options.set(false);
                        editor.clear_draft();
                        unsaved.reset();
                        show_media_uploader.set(false);
                        is_publishing.set(false);
                        if is_fullpage {
                            nav.push(crate::routes::Route::Home { list: String::new() });
                        }
                    }
                    Err(e) => {
                        publish_feedback.set(Some((false, e)));
                        is_publishing.set(false);
                    }
                }
            });
            return;
        }

        match mode_for_publish {
            NoteMode::Inline => {
                let mut content = editor.content;
                let mut show_media_uploader = editor.show_media_uploader;
                let toast_api = toast;
                publish_feedback.set(None);
                spawn(async move {
                    match publish_note_tracked(content_value, extra_tags, content_warning.clone(), is_protected).await {
                        Ok(result) => {
                            log::info!("Note published: {}", result.event_id);
                            if result.is_success() {
                                if let Some(event) = result.event {
                                    feed_cache::push_optimistic_feed_item(
                                        FeedItem::OriginalPost(event)
                                    );
                                }
                                show_queued_toast(toast_api, "Note");
                                content.set(String::new());
                                zapraiser_sats_input.set(String::new());
                                show_post_options.set(false);
                                editor.clear_draft();
                                unsaved.reset();
                                show_media_uploader.set(false);
                                is_publishing.set(false);
                            } else {
                                feedback_version.bump();
                                let current_version = feedback_version.current();
                                publish_feedback.set(Some((
                                    false,
                                    "Failed to publish".to_string(),
                                )));
                                is_publishing.set(false);
                                crate::platform::timer::sleep_ms(3000).await;
                                if feedback_version.current() == current_version {
                                    publish_feedback.set(None);
                                }
                            }
                        }
                        Err(e) => {
                            log::error!("Failed to publish note: {}", e);
                            feedback_version.bump();
                            let current_version = feedback_version.current();
                            publish_feedback.set(Some((false, format!("Error: {}", e))));
                            is_publishing.set(false);
                            crate::platform::timer::sleep_ms(5000).await;
                            if feedback_version.current() == current_version {
                                publish_feedback.set(None);
                            }
                        }
                    }
                });
            }
            NoteMode::FullPage { .. } => {
                let nav = navigator;
                let toast_api = toast;
                spawn(async move {
                    match publish_note_tracked(content_value, extra_tags, content_warning.clone(), is_protected).await {
                        Ok(result) => {
                            if let Some(event) = result.event {
                                feed_cache::push_optimistic_feed_item(
                                    FeedItem::OriginalPost(event)
                                );
                            }
                            show_queued_toast(toast_api, "Note");
                            editor.clear();
                            zapraiser_sats_input.set(String::new());
                            show_post_options.set(false);
                            editor.clear_draft();
                            unsaved.reset();
                            nav.push(crate::routes::Route::Home {
                                list: String::new(),
                            });
                        }
                        Err(e) => {
                            log::error!("Failed to publish note: {}", e);
                        }
                    }
                    is_publishing.set(false);
                });
            }
        }
    };

    let textarea_rows: u32 = match &mode {
        NoteMode::Inline => {
            if *is_focused.read() || *editor.char_count.read() > 0 {
                4
            } else {
                2
            }
        }
        NoteMode::FullPage { .. } => 8,
    };

    if matches!(mode, NoteMode::FullPage { .. }) && !*is_authenticated.read() {
        return rsx! {
            div {
                class: "flex items-center justify-center h-screen",
                onmounted: move |_| {
                    navigator.push(crate::routes::Route::Home { list: String::new() });
                },
                "Redirecting..."
            }
        };
    }

    match &mode {
        NoteMode::Inline => rsx! {
            div { class: "border-b border-border p-4 bg-background",
                if !*is_authenticated.read() {
                    div { class: "text-center py-8 text-muted-foreground",
                        p { "Sign in to create posts" }
                    }
                } else {
                    if let Some((is_success, message)) = publish_feedback.read().clone() {
                        div {
                            class: if is_success {
                                "mb-3 p-3 rounded-lg bg-yellow-500/10 border border-yellow-500/20 text-yellow-600 dark:text-yellow-400 text-sm flex items-center gap-2"
                            } else {
                                "mb-3 p-3 rounded-lg bg-red-500/10 border border-red-500/20 text-red-600 dark:text-red-400 text-sm flex items-center gap-2"
                            },
                            span { "{message}" }
                            button {
                                class: "ml-auto text-current opacity-60 hover:opacity-100",
                                onclick: move |_| publish_feedback.set(None),
                                "×"
                            }
                        }
                    }
                    ComposerBody {
                        editor,
                        placeholder: "What's happening?".to_string(),
                        textarea_rows,
                        publish_label: if *schedule_delay_mins.read() > 0 {
                            format!("Schedule (+{}m)", *schedule_delay_mins.read())
                        } else {
                            "Post".to_string()
                        },
                        on_publish: handle_publish,
                        on_cancel: move |_| {
                            if !editor.content.read().is_empty() {
                                show_discard.set(true);
                            } else {
                                editor.clear();
                                editor.clear_draft();
                                is_focused.set(false);
                            }
                        },
                        on_focus: move |_| is_focused.set(true),
                        thread_participants: None,
                    }
                    div { class: "mt-2 flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                        button {
                            r#type: "button",
                            class: "px-2 py-1 rounded hover:bg-accent hover:text-foreground transition",
                            onclick: move |_| {
                                let cur = *show_post_options.peek();
                                show_post_options.set(!cur);
                            },
                            if *show_post_options.read() { "▾ Hide options" } else { "▸ Schedule / ZapRaiser" }
                        }
                        if *show_post_options.read() {
                            div { class: "w-full grid grid-cols-1 sm:grid-cols-2 gap-2 pt-1",
                                label { class: "flex items-center gap-2",
                                    span { class: "shrink-0", "⚡ Goal (sats):" }
                                    input {
                                        r#type: "number",
                                        min: "0",
                                        placeholder: "Optional",
                                        value: "{zapraiser_sats_input}",
                                        oninput: move |e| zapraiser_sats_input.set(e.value()),
                                        class: "w-full px-2 py-1 rounded border border-border bg-background text-foreground",
                                    }
                                }
                                label { class: "flex items-center gap-2",
                                    span { class: "shrink-0", "🕒 Schedule:" }
                                    select {
                                        class: "w-full px-2 py-1 rounded border border-border bg-background text-foreground",
                                        value: "{*schedule_delay_mins.read()}",
                                        onchange: move |e| {
                                            if let Ok(m) = e.value().parse::<u64>() {
                                                schedule_delay_mins.set(m);
                                            }
                                        },
                                        option { value: "0", "Publish now" }
                                        option { value: "15", "In 15 minutes" }
                                        option { value: "60", "In 1 hour" }
                                        option { value: "360", "In 6 hours" }
                                        option { value: "1440", "In 24 hours" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if *show_discard.read() {
                DraftDiscardModal {
                    on_save: move |_| {
                        editor.clear();
                        show_discard.set(false);
                        is_focused.set(false);
                    },
                    on_discard: move |_| {
                        editor.clear();
                        editor.clear_draft();
                        show_discard.set(false);
                        is_focused.set(false);
                    },
                    on_continue: move |_| {
                        show_discard.set(false);
                    },
                }
            }
        },
        NoteMode::FullPage { quote } => {
            let mut try_close = move || {
                if !editor.content.read().is_empty() {
                    show_discard.set(true);
                } else {
                    navigator.go_back();
                }
            };
            rsx! {
                Modal {
                    open: open,
                    anchor: ModalAnchor::Top,
                            size: ModalSize::Xl,
                    class: "bg-background".to_string(),
                    on_close: Some(EventHandler::new(move |_| {
                        try_close();
                    })),
                    div { class: "flex items-center justify-between p-4 border-b border-border",
                        DialogTitle { class: "text-xl font-bold",
                            if quote.is_some() { "Quote Note" } else { "Create Note" }
                        }
                        button {
                            class: "text-muted-foreground hover:text-foreground transition",
                            onclick: move |_| try_close(),
                            crate::components::icons::XMarkAlt2Icon { class: "w-6 h-6".to_string() }
                        }
                    }
                    div { class: "p-4",
                        ComposerBody {
                            editor,
                            placeholder: "What's on your mind?".to_string(),
                            textarea_rows,
                            textarea_class: Some("w-full min-h-[200px] p-3 bg-background border border-border rounded-lg resize-y focus:outline-hidden focus:ring-2 focus:ring-blue-500".to_string()),
                            publish_label: "Post".to_string(),
                            on_publish: handle_publish,
                            thread_participants: None,
                        }
                    }
                }
                if *show_discard.read() {
                    DraftDiscardModal {
                        on_save: move |_| {
                            editor.clear();
                            show_discard.set(false);
                            navigator.go_back();
                        },
                        on_discard: move |_| {
                            editor.clear();
                            editor.clear_draft();
                            show_discard.set(false);
                            navigator.go_back();
                        },
                        on_continue: move |_| {
                            show_discard.set(false);
                        },
                    }
                }
            }
        },
    }
}
