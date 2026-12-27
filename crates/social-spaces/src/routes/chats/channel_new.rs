//! Create a new NIP-28 Public Chat Channel (`/chats/new`, Kind 40).

use crate::components::composer::{
    ComposerCard, ComposerField, ComposerShell, ComposerTagChips, ComposerWidth,
};
use crate::components::icons::MessageCircleIcon;
use crate::components::ArticleCoverUploader;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::social::channel_store::create_channel;
use dioxus::prelude::*;

#[component]
pub fn ChatNew() -> Element {
    let mut name = use_signal(String::new);
    let mut about = use_signal(String::new);
    let picture = use_signal(String::new);
    let categories = use_signal(Vec::<String>::new);
    let mut relays_text = use_signal(String::new);
    let mut creating = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let nav = navigator();

    let content_hash = use_memo(move || {
        let cats_joined = categories.read().join(",");
        calculate_multi_hash(&[
            &name.read(),
            &about.read(),
            &picture.read(),
            &cats_joined,
            &relays_text.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let handle_submit = use_callback(move |_: ()| {
        if *creating.peek() {
            return;
        }
        let n = name.peek().trim().to_string();
        let a = about.peek().trim().to_string();
        let p = picture.peek().trim().to_string();
        let cats = categories.peek().clone();
        let relays: Vec<String> = relays_text
            .peek()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();

        if n.is_empty() {
            error.set(Some("Channel name is required".to_string()));
            return;
        }

        creating.set(true);
        error.set(None);

        spawn(async move {
            match create_channel(&n, &a, &p, &relays, &cats).await {
                Ok(event) => {
                    unsaved.mark_saved(*content_hash.peek());
                    let channel_id = event.id.to_hex();
                    nav.push(crate::route_paths::chat_detail(&(channel_id)));
                }
                Err(e) => {
                    error.set(Some(format!("Failed to create channel: {e}")));
                    creating.set(false);
                }
            }
        });
    });

    let can_submit = !*creating.read() && !name.read().trim().is_empty();

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { MessageCircleIcon { class: "w-4 h-4".to_string(), filled: false } }),
            action_accent: Some("bg-blue-500/12 text-blue-600 dark:text-blue-400"),
            title: "New Public Chat".to_string(),
            subtitle: Some("NIP-28 Kind 40 · Open public room (auto-added to My Chats)".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(crate::route_paths::chats().into()),
            submit_label: "Create Channel".to_string(),
            submitting_label: "Creating…".to_string(),
            can_submit,
            is_submitting: *creating.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some("Channel Details".to_string()),

                ComposerField { label: "Channel Name".to_string(), required: true,
                    input {
                        id: "channel-name",
                        class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        r#type: "text",
                        placeholder: "e.g. Nostr Dev Chat",
                        value: "{name}",
                        disabled: *creating.read(),
                        oninput: move |e| name.set(e.value()),
                    }
                }

                ComposerField { label: "Description".to_string(),
                    textarea {
                        id: "channel-about",
                        class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                        rows: "3",
                        placeholder: "What is this room about?",
                        value: "{about}",
                        disabled: *creating.read(),
                        oninput: move |e| about.set(e.value()),
                    }
                }

                ArticleCoverUploader {
                    cover_url: picture,
                    label: "Upload Channel Picture".to_string(),
                    show_url_input: true,
                }
            }

            ComposerCard {
                title: Some("Discovery & Relays (Optional)".to_string()),

                ComposerField {
                    label: "Topics".to_string(),
                    helper: Some("Helps people discover your room by interest.".to_string()),
                    ComposerTagChips {
                        tags: categories,
                        placeholder: "Add topic and press Enter…".to_string(),
                        suggestions: vec![
                            "nostr".to_string(),
                            "bitcoin".to_string(),
                            "dev".to_string(),
                            "music".to_string(),
                            "art".to_string(),
                        ],
                        disabled: *creating.read(),
                    }
                }

                ComposerField {
                    label: "Recommended Relays".to_string(),
                    helper: Some("Optional wss:// relay URLs (one per line) where messages should live.".to_string()),
                    textarea {
                        class: "w-full px-3.5 py-2 border border-border rounded-xl bg-background text-xs font-mono focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                        rows: "2",
                        placeholder: "wss://relay.damus.io",
                        value: "{relays_text}",
                        disabled: *creating.read(),
                        oninput: move |e| relays_text.set(e.value()),
                    }
                }
            }
        }
    }
}
