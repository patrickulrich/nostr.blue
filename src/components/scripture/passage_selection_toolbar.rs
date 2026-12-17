//! What a reader offers a selection of verses or ayahs: the toolbar that
//! floats up with it, and the dialogs its buttons open.

use crate::components::icons::{
    BookOpenIcon, CopyIcon, HighlighterIcon, ImageAltIcon, MessageCircleIcon, ShareIcon,
    SparklesIcon, VolumeIcon, XIcon,
};
use crate::components::{ConfirmModal, HighlightModal, ShareModal};
use crate::hooks::PassageActions;
use dioxus::prelude::*;

/// The toolbar over a selection: copy it, highlight/reflect (public or private),
/// view reflections, compare translations, listen from here, create a verse card,
/// ask AI, share, or clear selection.
#[component]
pub fn PassageSelectionToolbar(
    /// How many are selected, and what one is called: "verses", "ayahs".
    count: usize,
    unit: &'static str,
    on_copy: EventHandler<()>,
    on_ask_ai: EventHandler<()>,
    #[props(default)] on_highlight: Option<EventHandler<()>>,
    #[props(default)] on_share: Option<EventHandler<()>>,
    #[props(default)] on_compare: Option<EventHandler<()>>,
    #[props(default)] on_verse_card: Option<EventHandler<()>>,
    #[props(default)] on_reflections: Option<EventHandler<()>>,
    #[props(default)] on_listen_here: Option<EventHandler<()>>,
    on_clear: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "fixed bottom-20 left-1/2 -translate-x-1/2 bg-card/95 backdrop-blur border border-border rounded-2xl shadow-xl px-3 py-2 z-50 max-w-[95vw] overflow-x-auto scrollbar-hide",
            div { class: "flex items-center gap-1.5 sm:gap-2 whitespace-nowrap",
                span { class: "text-xs font-semibold text-muted-foreground px-1", "{count} selected" }
                div { class: "w-px h-5 bg-border" }
                if let Some(on_highlight) = on_highlight {
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-muted rounded-lg transition inline-flex items-center gap-1 text-xs font-medium",
                        title: "Highlight or add note ({unit})",
                        onclick: move |_| on_highlight.call(()),
                        HighlighterIcon { class: "w-4 h-4 text-amber-500".to_string() }
                        span { class: "hidden sm:inline", "Highlight" }
                    }
                }
                if let Some(on_reflections) = on_reflections {
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-muted rounded-lg transition",
                        title: "Community reflections & notes",
                        onclick: move |_| on_reflections.call(()),
                        MessageCircleIcon { class: "w-4 h-4".to_string() }
                    }
                }
                if let Some(on_compare) = on_compare {
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-muted rounded-lg transition",
                        title: "Compare translations",
                        onclick: move |_| on_compare.call(()),
                        BookOpenIcon { class: "w-4 h-4".to_string() }
                    }
                }
                if let Some(on_listen_here) = on_listen_here {
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-muted rounded-lg transition",
                        title: "Listen from this verse",
                        onclick: move |_| on_listen_here.call(()),
                        VolumeIcon { class: "w-4 h-4 text-primary".to_string() }
                    }
                }
                if let Some(on_verse_card) = on_verse_card {
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-muted rounded-lg transition",
                        title: "Create Verse Card",
                        onclick: move |_| on_verse_card.call(()),
                        ImageAltIcon { class: "w-4 h-4".to_string() }
                    }
                }
                button {
                    r#type: "button",
                    class: "p-2 hover:bg-muted rounded-lg transition",
                    title: "Copy {unit}",
                    onclick: move |_| on_copy.call(()),
                    CopyIcon { class: "w-4 h-4".to_string() }
                }
                button {
                    r#type: "button",
                    class: "p-2 hover:bg-muted rounded-lg transition",
                    title: "Ask AI about these {unit}",
                    onclick: move |_| on_ask_ai.call(()),
                    SparklesIcon { class: "w-4 h-4".to_string() }
                }
                if let Some(on_share) = on_share {
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-muted rounded-lg transition",
                        title: "Share {unit}",
                        onclick: move |_| on_share.call(()),
                        ShareIcon { class: "w-4 h-4".to_string() }
                    }
                }
                button {
                    r#type: "button",
                    class: "p-2 hover:bg-muted rounded-lg transition text-muted-foreground",
                    title: "Clear selection",
                    onclick: move |_| on_clear.call(()),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }
        }
    }
}

/// The dialogs a selection opens — share, the AI chat question, optional simple
/// highlight dialog — and the feedback toast.
#[component]
pub fn PassageDialogs(
    actions: PassageActions,
    #[props(default)] on_highlight: Option<EventHandler<Option<String>>>,
) -> Element {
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
        if let Some(on_highlight) = on_highlight
            && let Some((content, reference)) = actions.highlight_request()
        {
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
