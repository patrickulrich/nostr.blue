//! What a reader offers a selection of verses or ayahs: the toolbar that
//! floats up with it, and the dialogs its buttons open.

use crate::components::icons::{CopyIcon, HighlighterIcon, ShareIcon, SparklesIcon, XIcon};
use crate::components::{ConfirmModal, HighlightModal, ShareModal};
use crate::hooks::PassageActions;
use dioxus::prelude::*;

/// The toolbar over a selection: copy it, ask the AI about it, highlight
/// it and share it (those two for a signed-in reader), or clear it.
#[component]
pub fn PassageSelectionToolbar(
    /// How many are selected, and what one is called: "verses", "ayahs".
    count: usize,
    unit: &'static str,
    on_copy: EventHandler<()>,
    on_ask_ai: EventHandler<()>,
    #[props(default)]
    on_highlight: Option<EventHandler<()>>,
    #[props(default)]
    on_share: Option<EventHandler<()>>,
    on_clear: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "fixed bottom-20 left-1/2 -translate-x-1/2 bg-card border border-border rounded-xl shadow-lg p-3 z-50",
            div { class: "flex items-center gap-3",
                span { class: "text-sm text-muted-foreground", "{count} selected" }
                div { class: "w-px h-6 bg-border" }
                button {
                    class: "p-2 hover:bg-muted rounded-lg transition",
                    title: "Copy {unit}",
                    onclick: move |_| on_copy.call(()),
                    CopyIcon { class: "w-5 h-5".to_string() }
                }
                button {
                    class: "p-2 hover:bg-muted rounded-lg transition",
                    title: "Ask AI about these {unit}",
                    onclick: move |_| on_ask_ai.call(()),
                    SparklesIcon { class: "w-5 h-5".to_string() }
                }
                if let Some(on_highlight) = on_highlight {
                    button {
                        class: "p-2 hover:bg-muted rounded-lg transition",
                        title: "Highlight {unit}",
                        onclick: move |_| on_highlight.call(()),
                        HighlighterIcon { class: "w-5 h-5 text-yellow-500".to_string() }
                    }
                }
                if let Some(on_share) = on_share {
                    button {
                        class: "p-2 hover:bg-muted rounded-lg transition",
                        title: "Share {unit}",
                        onclick: move |_| on_share.call(()),
                        ShareIcon { class: "w-5 h-5".to_string() }
                    }
                }
                button {
                    class: "p-2 hover:bg-muted rounded-lg transition",
                    title: "Clear selection",
                    onclick: move |_| on_clear.call(()),
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
        }
    }
}

/// The dialogs a selection opens — share, the AI chat question, the
/// highlight — and the note that says how the highlight went. `on_highlight`
/// publishes the highlight with the reader's comment; which passage it is
/// for is the reader's own.
#[component]
pub fn PassageDialogs(actions: PassageActions, on_highlight: EventHandler<Option<String>>) -> Element {
    rsx! {
        if let Some(target) = actions.share_target() {
            ShareModal {
                target,
                on_close: move |_| actions.close_share(),
            }
        }
        if actions.ai_question().is_some() {
            ConfirmModal {
                title: "Start a new AI chat?".to_string(),
                message: "This opens AI Chat with the selected passage as context and switches away from your current saved conversation.".to_string(),
                confirm_text: Some("Start new chat".to_string()),
                cancel_text: Some("Cancel".to_string()),
                on_confirm: move |_| actions.answer_ai(true),
                on_cancel: move |_| actions.answer_ai(false),
            }
        }
        if let Some((content, reference)) = actions.highlight_request() {
            HighlightModal {
                content,
                reference,
                on_confirm: on_highlight,
                on_cancel: move |_| actions.close_highlight(),
            }
        }
        if let Some((saved, message)) = actions.feedback() {
            div {
                class: "fixed bottom-36 left-1/2 -translate-x-1/2 z-50 px-4 py-2 rounded-lg shadow-lg text-sm font-medium",
                class: if saved { "bg-green-100 text-green-800 dark:bg-green-900/50 dark:text-green-200" } else { "bg-red-100 text-red-800 dark:bg-red-900/50 dark:text-red-200" },
                "{message}"
            }
        }
    }
}
