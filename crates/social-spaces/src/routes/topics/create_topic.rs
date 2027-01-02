use crate::components::composer::{ComposerCard, ComposerField, ComposerShell, ComposerWidth};
use crate::components::icons::{CheckIcon, HashIcon};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::topic_store::{create_topic_metadata, create_topic_post, subscribe_to_topic};
use dioxus::prelude::*;

#[component]
pub fn TopicCreate() -> Element {
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut rules = use_signal(String::new);
    let mut first_post = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut step = use_signal(|| 1u8);
    let nav = navigator();

    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            &name.read(),
            &description.read(),
            &rules.read(),
            &first_post.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let sanitized_name = use_memo(move || {
        let raw = name.read().trim().to_string();
        let stripped = raw.strip_prefix('#').unwrap_or(&raw);
        stripped
            .to_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-")
    });

    let name_valid = {
        let s = sanitized_name.read();
        s.len() >= 2 && s.len() <= 32 && s.chars().any(|c| c.is_ascii_alphanumeric())
    };

    let handle_submit = use_callback(move |_: ()| {
        if *submitting.peek() {
            return;
        }
        if *step.peek() == 1 {
            let s = sanitized_name.peek().clone();
            if s.len() < 2 || s.len() > 32 || !s.chars().any(|c| c.is_ascii_alphanumeric()) {
                error.set(Some(
                    "Topic name must be 2–32 lowercase letters, numbers, or hyphens.".to_string(),
                ));
                return;
            }
            error.set(None);
            step.set(2);
            return;
        }
        let topic = sanitized_name.peek().clone();
        let desc = description.read().clone();
        let rul = rules.read().clone();
        let fp = first_post.read().trim().to_string();
        submitting.set(true);
        error.set(None);
        spawn(async move {
            if (!desc.is_empty() || !rul.is_empty())
                && let Err(e) = create_topic_metadata(&topic, &desc, &rul).await
            {
                log::warn!("Failed to publish metadata: {}", e);
            }
            let _ = subscribe_to_topic(&topic).await;
            if !fp.is_empty()
                && let Err(e) = create_topic_post(&topic, &fp).await
            {
                error.set(Some(format!("Post failed: {}", e)));
                submitting.set(false);
                return;
            }
            unsaved.mark_saved(*content_hash.peek());
            submitting.set(false);
            nav.push(crate::route_paths::topic_feed(&(topic)));
        });
    });

    let is_step_one = *step.read() == 1;
    let can_submit = !*submitting.read() && name_valid;
    let current_sanitized = sanitized_name.read().clone();

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { HashIcon { class: "w-4 h-4".to_string() } }),
            action_accent: Some("bg-emerald-500/12 text-emerald-600 dark:text-emerald-400"),
            title: "Create Topic".to_string(),
            subtitle: Some(if is_step_one {
                "Step 1 of 2 · Define topic metadata".to_string()
            } else {
                "Step 2 of 2 · Review & launch".to_string()
            }),
            width: ComposerWidth::Compact,
            back_route: Some(crate::route_paths::topics_home().into()),
            submit_label: if is_step_one {
                "Review".to_string()
            } else {
                "Create Topic".to_string()
            },
            submitting_label: "Creating…".to_string(),
            can_submit,
            is_submitting: *submitting.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if is_step_one {
                ComposerCard {
                    title: Some("Topic Setup".to_string()),

                    ComposerField {
                        label: "Topic Name".to_string(),
                        required: true,
                        helper: Some("Lowercase alphanumeric and hyphens, 2–32 characters.".to_string()),
                        div { class: "flex items-center gap-1.5",
                            span { class: "text-muted-foreground font-semibold text-base", "#" }
                            input {
                                class: "flex-1 bg-background border border-border rounded-xl px-3.5 py-2.5 text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                r#type: "text",
                                placeholder: "my-awesome-topic",
                                maxlength: "32",
                                value: "{name}",
                                oninput: move |e| name.set(e.value()),
                            }
                        }
                    }

                    ComposerField {
                        label: "Description (optional)".to_string(),
                        counter: Some(format!("{}/500", description.read().len())),
                        textarea {
                            class: "w-full bg-background border border-border rounded-xl px-3.5 py-2.5 text-sm resize-y min-h-[76px] focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "What is this topic about?",
                            maxlength: "500",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }

                    ComposerField {
                        label: "Rules (optional)".to_string(),
                        counter: Some(format!("{}/1000", rules.read().len())),
                        textarea {
                            class: "w-full bg-background border border-border rounded-xl px-3.5 py-2.5 text-sm resize-y min-h-[76px] focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "1. Be respectful\n2. No spam\n3. Stay on topic",
                            maxlength: "1000",
                            value: "{rules}",
                            oninput: move |e| rules.set(e.value()),
                        }
                    }

                    ComposerField { label: "First Post (optional)".to_string(),
                        textarea {
                            class: "w-full bg-background border border-border rounded-xl px-3.5 py-2.5 text-sm resize-y min-h-[76px] focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "Write the first post in this topic...",
                            value: "{first_post}",
                            oninput: move |e| first_post.set(e.value()),
                        }
                    }
                }
            } else {
                ComposerCard {
                    title: Some("Review Topic".to_string()),
                    header_right: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "px-3 py-1 rounded-full text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                            disabled: *submitting.read(),
                            onclick: move |_| {
                                error.set(None);
                                step.set(1);
                            },
                            "Edit Details"
                        }
                    }),

                    div { class: "p-4 bg-muted/40 border border-border/70 rounded-xl space-y-2",
                        p { class: "text-lg font-bold text-foreground", "#{current_sanitized}" }
                        if !description.read().is_empty() {
                            p { class: "text-sm text-muted-foreground", "{description}" }
                        }
                        if !rules.read().is_empty() {
                            div { class: "pt-2 border-t border-border/60",
                                p { class: "text-xs font-semibold text-muted-foreground mb-1", "Rules" }
                                p { class: "text-sm text-muted-foreground whitespace-pre-wrap", "{rules}" }
                            }
                        }
                    }

                    if !first_post.read().trim().is_empty() {
                        div { class: "p-4 bg-muted/40 border border-border/70 rounded-xl space-y-1",
                            p { class: "text-xs font-semibold text-muted-foreground", "First Post" }
                            p { class: "text-sm text-foreground whitespace-pre-wrap", "{first_post}" }
                        }
                    }

                    div { class: "text-xs text-muted-foreground space-y-1.5 pt-1",
                        div { class: "flex items-center gap-2",
                            CheckIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                            span { "Topic metadata will be published to your relays" }
                        }
                        div { class: "flex items-center gap-2",
                            CheckIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                            span { "You'll be auto-subscribed to #{current_sanitized}" }
                        }
                    }
                }
            }
        }
    }
}
