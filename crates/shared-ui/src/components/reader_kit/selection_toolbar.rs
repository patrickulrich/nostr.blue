//! Selection-to-highlight floating toolbar & NIP-84 Highlight creation modal for `ArticleViewer`.

use crate::components::icons::{
    CopyIcon, HighlighterIcon, MessageCircleIcon, QuoteIcon, SparklesIcon, XIcon, XMarkAlt2Icon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::platform::editor_dom::js_string_literal;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::utils::nip84::{self, Highlight, HighlightColor};
use dioxus::html::input_data::keyboard_types::Key;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// Selected passage and surrounding paragraph context emitted from the DOM.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSelectionPayload {
    pub text: String,
    pub context: Option<String>,
}

/// Cross-platform `document::eval` listener watching text selection inside `container_id`.
pub fn selection_listener_script(container_id: &str) -> String {
    let cid_lit = js_string_literal(container_id);
    format!(
        r#"
        (function() {{
            const cid = {cid_lit};
            if (window.__nbArticleSelectionCleanup) {{
                try {{ window.__nbArticleSelectionCleanup(); }} catch (_) {{}}
            }}
            let timer = null;
            let lastSent = '';

            function emitSelection() {{
                const root = document.getElementById(cid);
                if (!root) return;
                const sel = window.getSelection ? window.getSelection() : null;
                if (!sel || sel.isCollapsed || sel.rangeCount === 0) {{
                    if (lastSent !== '') {{
                        lastSent = '';
                        dioxus.send({{ text: '', context: null }});
                    }}
                    return;
                }}
                const range = sel.getRangeAt(0);
                const anchor = range.commonAncestorContainer;
                const anchorEl = anchor && anchor.nodeType === 1 ? anchor : (anchor ? anchor.parentElement : null);
                if (!anchorEl || !root.contains(anchorEl)) {{
                    return;
                }}
                const text = (sel.toString() || '').trim();
                if (text.length < 4 || text.length > 2000) {{
                    return;
                }}
                let block = anchorEl.closest ? anchorEl.closest('p, li, blockquote, td, h1, h2, h3, h4') : null;
                let ctx = block && block.textContent ? block.textContent.trim() : null;
                if (ctx && ctx.length > 800) {{
                    ctx = ctx.slice(0, 800);
                }}
                if (ctx === text) {{
                    ctx = null;
                }}
                const key = text + '||' + (ctx || '');
                if (key !== lastSent) {{
                    lastSent = key;
                    dioxus.send({{ text: text, context: ctx }});
                }}
            }}

            const scheduleEmit = function() {{
                if (timer) clearTimeout(timer);
                timer = setTimeout(emitSelection, 160);
            }};
            document.addEventListener('mouseup', scheduleEmit);
            document.addEventListener('touchend', scheduleEmit);
            document.addEventListener('keyup', scheduleEmit);
            window.__nbArticleSelectionCleanup = function() {{
                if (timer) clearTimeout(timer);
                document.removeEventListener('mouseup', scheduleEmit);
                document.removeEventListener('touchend', scheduleEmit);
                document.removeEventListener('keyup', scheduleEmit);
            }};
        }})();
        "#
    )
}

/// Clear active browser text selection cleanly.
pub fn clear_browser_selection() {
    let _ = document::eval(
        "if (window.getSelection) { const s = window.getSelection(); if (s && s.removeAllRanges) s.removeAllRanges(); }",
    );
}

/// Floating pill toolbar displayed over a text selection inside `ArticleViewer`.
#[component]
pub fn ArticleSelectionToolbar(
    selection: TextSelectionPayload,
    quick_saving: bool,
    on_quick_highlight: EventHandler<()>,
    on_annotate: EventHandler<()>,
    on_quote: EventHandler<()>,
    on_copy: EventHandler<()>,
    #[props(default)] on_ask_ai: Option<EventHandler<()>>,
    on_clear: EventHandler<()>,
) -> Element {
    let has_signer = *HAS_SIGNER.read();
    let word_cnt = selection.text.split_whitespace().count();

    rsx! {
        div {
            class: "fixed bottom-safe-banner left-1/2 -translate-x-1/2 bg-card/95 backdrop-blur-xl border border-border rounded-2xl shadow-2xl px-3 py-2 z-40 max-w-[94vw] overflow-x-auto scrollbar-hide",
            div { class: "flex items-center gap-1 sm:gap-1.5 whitespace-nowrap",
                span { class: "text-[11px] font-semibold text-muted-foreground px-1.5 tabular-nums",
                    "{word_cnt}w"
                }
                div { class: "w-px h-5 bg-border" }
                if has_signer {
                    button {
                        r#type: "button",
                        disabled: quick_saving,
                        class: "px-2.5 py-1.5 rounded-xl bg-amber-500/15 text-amber-600 dark:text-amber-400 hover:bg-amber-500/25 transition inline-flex items-center gap-1.5 text-xs font-semibold cursor-pointer disabled:opacity-50",
                        title: "Publish public NIP-84 highlight",
                        onclick: move |_| on_quick_highlight.call(()),
                        HighlighterIcon { class: "w-4 h-4".to_string() }
                        span {
                            if quick_saving { "Saving…" } else { "Highlight" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1.5 rounded-xl hover:bg-accent transition inline-flex items-center gap-1.5 text-xs font-medium text-foreground cursor-pointer",
                        title: "Highlight with color & note",
                        onclick: move |_| on_annotate.call(()),
                        MessageCircleIcon { class: "w-4 h-4".to_string() }
                        span { class: "hidden sm:inline", "Note" }
                    }
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1.5 rounded-xl hover:bg-accent transition inline-flex items-center gap-1.5 text-xs font-medium text-foreground cursor-pointer",
                        title: "Quote passage in a new note",
                        onclick: move |_| on_quote.call(()),
                        QuoteIcon { class: "w-4 h-4".to_string() }
                        span { class: "hidden sm:inline", "Quote" }
                    }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 rounded-xl hover:bg-accent transition text-muted-foreground hover:text-foreground cursor-pointer",
                    title: "Copy passage",
                    aria_label: "Copy passage",
                    onclick: move |_| on_copy.call(()),
                    CopyIcon { class: "w-4 h-4".to_string() }
                }
                if let Some(ask_ai) = on_ask_ai {
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-xl hover:bg-accent transition text-blue-500 cursor-pointer",
                        title: "Ask AI about this passage",
                        aria_label: "Ask AI about this passage",
                        onclick: move |_| ask_ai.call(()),
                        SparklesIcon { class: "w-4 h-4".to_string() }
                    }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 rounded-xl hover:bg-accent transition text-muted-foreground hover:text-foreground cursor-pointer",
                    title: "Clear selection",
                    aria_label: "Clear selection",
                    onclick: move |_| on_clear.call(()),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }
        }
    }
}

/// Modal for creating a public NIP-84 (`Kind 9802`) highlight with color swatch,
/// optional reflection commentary, and optional Kind 1 quote-note broadcast.
#[component]
pub fn ArticleHighlightModal(
    selection: TextSelectionPayload,
    article_title: String,
    coordinate: String,
    author_pubkey: String,
    hashtags: Vec<String>,
    on_created: EventHandler<Highlight>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut color = use_signal(|| HighlightColor::Gold);
    let mut comment = use_signal(String::new);
    let mut share_to_feed = use_signal(|| false);
    let mut submitting = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let mut submit = {
        let sel = selection.clone();
        let coord = coordinate.clone();
        let author_pk = author_pubkey.clone();
        let tags = hashtags.clone();
        move || {
            if *submitting.peek() {
                return;
            }
            submitting.set(true);
            error_msg.set(None);
            let quote = sel.text.clone();
            let ctx = sel.context.clone();
            let cmt = comment.peek().trim().to_string();
            let cmt_opt = (!cmt.is_empty()).then_some(cmt);
            let chosen_color = *color.peek();
            let also_quote = *share_to_feed.peek();
            let coord_c = coord.clone();
            let author_c = author_pk.clone();
            let tags_c = tags.clone();
            spawn(async move {
                match nip84::create_article_highlight(
                    &quote,
                    &coord_c,
                    &author_c,
                    ctx.as_deref(),
                    cmt_opt.as_deref(),
                    Some(chosen_color),
                    tags_c.clone(),
                    None,
                )
                .await
                {
                    Ok(ev) => {
                        if also_quote {
                            let _ = nip84::publish_highlight_quote_note(
                                &ev,
                                cmt_opt.as_deref(),
                                &tags_c,
                            )
                            .await;
                        }
                        if let Some(parsed) = nip84::parse_highlight(&ev) {
                            on_created.call(parsed);
                        }
                        submitting.set(false);
                        on_close.call(());
                    }
                    Err(e) => {
                        error_msg.set(Some(e));
                        submitting.set(false);
                    }
                }
            });
        }
    };

    let border_cls = color.read().border_class();

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "max-h-[85vh] overflow-hidden".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !*submitting.peek() {
                    on_close.call(());
                }
            })),
            div { class: "flex items-center justify-between px-5 py-4 border-b border-border",
                div { class: "flex items-center gap-2",
                    HighlighterIcon { class: "w-5 h-5 text-amber-500".to_string() }
                    DialogTitle { class: "text-base font-bold", "Publish NIP-84 Highlight" }
                }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded-lg transition cursor-pointer",
                    aria_label: "Close",
                    onclick: move |_| {
                        if !*submitting.peek() {
                            on_close.call(());
                        }
                    },
                    XMarkAlt2Icon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-5 space-y-4 overflow-y-auto scrollbar-styled",
                // Quoted passage preview
                div { class: "border-l-4 {border_cls} pl-4 py-2 bg-muted/35 rounded-r-xl space-y-1.5",
                    p { class: "nb-font-editorial italic text-foreground leading-relaxed text-[15px]",
                        "“{selection.text}”"
                    }
                    p { class: "text-xs text-muted-foreground", "— {article_title}" }
                }

                // Highlight ribbon color swatches
                div { class: "space-y-2",
                    label { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Highlight Ribbon"
                    }
                    div { class: "flex items-center gap-2 flex-wrap",
                        for swatch_color in HighlightColor::ALL.iter().copied() {
                            {
                                let selected = *color.read() == swatch_color;
                                let swatch = swatch_color.swatch_class();
                                rsx! {
                                    button {
                                        key: "{swatch_color.id()}",
                                        r#type: "button",
                                        title: "{swatch_color.label()}",
                                        aria_label: "{swatch_color.label()}",
                                        class: if selected {
                                            "w-7 h-7 rounded-full {swatch} ring-2 ring-offset-2 ring-offset-card ring-blue-500 transition cursor-pointer"
                                        } else {
                                            "w-7 h-7 rounded-full {swatch} opacity-75 hover:opacity-100 transition cursor-pointer"
                                        },
                                        onclick: move |_| color.set(swatch_color),
                                    }
                                }
                            }
                        }
                    }
                }

                // Optional reflection commentary
                div { class: "space-y-1.5",
                    label {
                        r#for: "nb-article-hl-comment",
                        class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Reflection (optional)"
                    }
                    textarea {
                        id: "nb-article-hl-comment",
                        rows: 3,
                        class: "w-full p-3 text-sm bg-background border border-border rounded-xl resize-none focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 transition",
                        placeholder: "Add your thoughts about this passage…",
                        value: "{comment}",
                        oninput: move |e| comment.set(e.value()),
                        onkeydown: {
                            let mut submit = submit.clone();
                            move |evt: KeyboardEvent| {
                                if evt.key() == Key::Enter
                                    && (evt.modifiers().ctrl() || evt.modifiers().meta())
                                {
                                    evt.prevent_default();
                                    evt.stop_propagation();
                                    submit();
                                }
                            }
                        },
                    }
                }

                // Optional quote-note promotion
                label { class: "flex items-center gap-2.5 text-sm cursor-pointer select-none",
                    input {
                        r#type: "checkbox",
                        class: "rounded border-border accent-blue-500 w-4 h-4",
                        checked: *share_to_feed.read(),
                        onchange: move |e| share_to_feed.set(e.checked()),
                    }
                    span { class: "text-foreground", "Also share as a quote note on Home feed" }
                }

                if let Some(ref err) = *error_msg.read() {
                    div { class: "p-3 rounded-xl bg-destructive/10 text-destructive text-xs",
                        "{err}"
                    }
                }
            }
            div { class: "flex items-center justify-between px-5 py-3.5 border-t border-border bg-muted/20",
                span { class: "text-xs text-muted-foreground", "Public NIP-84 · Kind 9802" }
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        disabled: *submitting.read(),
                        class: "px-3.5 py-2 rounded-full text-xs font-medium hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: *submitting.read(),
                        class: "px-4 py-2 rounded-full text-xs font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-sm hover:opacity-95 transition disabled:opacity-50 cursor-pointer",
                        onclick: move |_| submit(),
                        if *submitting.read() {
                            "Publishing…"
                        } else {
                            "Publish Highlight"
                        }
                    }
                }
            }
        }
    }
}
