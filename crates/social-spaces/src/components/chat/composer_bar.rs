//! Shared sticky chat composer bar with reply/edit banners, Blossom media
//! upload popover, NIP-30 custom emoji picker, and keyboard send shortcuts.

use crate::components::icons::{ImageAltIcon, SendIcon, XIcon};
use crate::components::{EmojiPicker, MediaUploader};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::utils::custom_emoji::EmojiSelection;
use dioxus::prelude::*;

/// Sticky chat input bar reused by NIP-28 Chats and NIP-29 Groups.
#[component]
pub fn ChatComposerBar(
    /// Bound draft text signal.
    mut draft: Signal<String>,
    /// Whether a send request is currently in flight.
    #[props(default = false)]
    sending: bool,
    /// Input placeholder text.
    #[props(default = "Write a message…".to_string())]
    placeholder: String,
    /// Optional reply banner context `(author_name, snippet)`.
    #[props(default)]
    reply_banner: Option<(String, String)>,
    /// Callback to cancel the active reply.
    #[props(default)]
    on_cancel_reply: Option<EventHandler<()>>,
    /// Optional editing banner text.
    #[props(default)]
    edit_banner: Option<String>,
    /// Callback to cancel the active edit.
    #[props(default)]
    on_cancel_edit: Option<EventHandler<()>>,
    /// Optional extra action button rendered on the left (e.g. "+ Poll" in NIP-29 Groups).
    #[props(default)]
    extra_left_actions: Option<Element>,
    /// Custom message when signed out (defaults to "Sign in to chat").
    #[props(default = "Sign in to join the conversation".to_string())]
    signed_out_label: String,
    /// Called with the trimmed message content when submitted.
    on_send: EventHandler<String>,
) -> Element {
    let has_signer = *HAS_SIGNER.read();
    let mut show_uploader = use_signal(|| false);

    let can_send = has_signer && !sending && !draft.read().trim().is_empty();

    let submit_now = move || {
        let content = draft.peek().trim().to_string();
        if content.is_empty() || sending || !*HAS_SIGNER.peek() {
            return;
        }
        on_send.call(content);
    };

    if !has_signer {
        return rsx! {
            div { class: "shrink-0 border-t border-border/70 bg-background/90 backdrop-blur-md px-4 py-3 text-center text-xs text-muted-foreground",
                "{signed_out_label}"
            }
        };
    }

    rsx! {
        div { class: "shrink-0 border-t border-border/70 bg-background/95 backdrop-blur-md px-3 sm:px-4 py-2.5 space-y-2",
            // Active reply banner
            if let Some((ref reply_author, ref reply_snippet)) = reply_banner {
                div { class: "flex items-center justify-between gap-2 px-3 py-1.5 rounded-xl bg-muted/60 border border-border/60 text-xs",
                    div { class: "flex items-center gap-1.5 min-w-0",
                        span { class: "font-semibold text-blue-600 dark:text-blue-400 shrink-0",
                            "Replying to {reply_author}"
                        }
                        span { class: "text-muted-foreground truncate", "{reply_snippet}" }
                    }
                    if let Some(cancel) = on_cancel_reply {
                        button {
                            r#type: "button",
                            aria_label: "Cancel reply",
                            class: "p-1 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| cancel.call(()),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            // Active edit banner
            if let Some(ref edit_label) = edit_banner {
                div { class: "flex items-center justify-between gap-2 px-3 py-1.5 rounded-xl bg-amber-500/10 border border-amber-500/30 text-xs",
                    span { class: "font-medium text-amber-700 dark:text-amber-300 truncate",
                        "{edit_label}"
                    }
                    if let Some(cancel) = on_cancel_edit {
                        button {
                            r#type: "button",
                            aria_label: "Cancel edit",
                            class: "p-1 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| cancel.call(()),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            // Optional Blossom attachment panel
            if *show_uploader.read() {
                div { class: "p-3 rounded-xl bg-card border border-border/70 space-y-2",
                    div { class: "flex items-center justify-between",
                        span { class: "text-xs font-semibold text-foreground", "Attach media (Blossom)" }
                        button {
                            r#type: "button",
                            aria_label: "Close media uploader",
                            class: "p-1 rounded-lg hover:bg-accent text-muted-foreground cursor-pointer",
                            onclick: move |_| show_uploader.set(false),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                    MediaUploader {
                        button_label: "Choose image or file".to_string(),
                        show_server_selector: false,
                        on_upload: move |url: String| {
                            let cur = draft.peek().clone();
                            let next = if cur.trim().is_empty() {
                                url
                            } else if cur.ends_with(' ') || cur.ends_with('\n') {
                                format!("{cur}{url}")
                            } else {
                                format!("{cur} {url}")
                            };
                            draft.set(next);
                            show_uploader.set(false);
                        },
                    }
                }
            }

            // Input bar
            div { class: "flex items-end gap-1.5",
                button {
                    r#type: "button",
                    title: "Attach media",
                    aria_label: "Attach media",
                    aria_expanded: *show_uploader.read(),
                    class: if *show_uploader.read() {
                        "p-2 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 transition cursor-pointer shrink-0"
                    } else {
                        "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0"
                    },
                    onclick: move |_| show_uploader.toggle(),
                    ImageAltIcon { class: "w-4 h-4".to_string() }
                }

                EmojiPicker {
                    icon_only: true,
                    on_emoji_selected: move |selection: EmojiSelection| {
                        let current = draft.peek().clone();
                        draft.set(format!("{}{}", current, selection.insertion_text()));
                    },
                }

                if let Some(extra) = extra_left_actions {
                    {extra}
                }

                textarea {
                    rows: "1",
                    class: "flex-1 min-h-[38px] max-h-32 px-3.5 py-2 text-sm rounded-xl bg-muted/50 border border-border/70 focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 focus:bg-background resize-none leading-snug",
                    placeholder: "{placeholder}",
                    value: "{draft}",
                    disabled: sending,
                    oninput: move |e| draft.set(e.value()),
                    onkeydown: move |e: KeyboardEvent| {
                        if e.key() == Key::Enter && !e.modifiers().shift() {
                            e.prevent_default();
                            submit_now();
                        }
                    },
                }

                button {
                    r#type: "button",
                    aria_label: "Send message",
                    disabled: !can_send,
                    class: "h-[38px] px-3.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white font-medium text-sm inline-flex items-center justify-center gap-1.5 transition cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed shrink-0",
                    onclick: move |_| submit_now(),
                    if sending {
                        span { class: "inline-block w-4 h-4 border-2 border-white border-t-transparent rounded-full animate-spin" }
                    } else {
                        SendIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }
        }
    }
}
