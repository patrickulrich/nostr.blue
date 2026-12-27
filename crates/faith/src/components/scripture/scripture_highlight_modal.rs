//! Scripture Highlight & Study Note Composer Modal
//!
//! Lets readers save a highlight & reflection either:
//! - **Publicly** as a Nostr NIP-84 (`kind: 9802`) highlight with NIP-73 passage
//!   indexing, NIP-32 ribbon color, mood tags, and optional Home feed quote note, OR
//! - **Privately** as an encrypted NIP-78 (`kind: 30078`, NIP-44 to self) personal
//!   study note stored locally + synced encrypted across devices.
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::auth_store;
use crate::stores::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use crate::utils::nip84::{HighlightColor, SCRIPTURE_MOOD_TAGS};
use dioxus::html::input_data::keyboard_types::Key;
use dioxus::prelude::*;

/// Submitted payload returned by [`ScriptureHighlightModal`].
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptureHighlightDraft {
    pub is_private: bool,
    pub color: HighlightColor,
    pub note: Option<String>,
    pub tags: Vec<String>,
    pub also_post_note: bool,
}

#[derive(Props, Clone, PartialEq)]
pub struct ScriptureHighlightModalProps {
    /// Highlighted scripture passage text.
    pub content: String,
    /// Human-readable reference (e.g., `"John 3:16 (BSB)"`).
    pub reference: String,
    /// Initial highlight color.
    #[props(default = HighlightColor::Gold)]
    pub initial_color: HighlightColor,
    /// Initial note text (for editing an existing private note).
    #[props(default)]
    pub initial_note: String,
    /// Initial selected tags.
    #[props(default)]
    pub initial_tags: Vec<String>,
    /// Optional forced privacy mode (e.g. `Some(true)` when editing a private note).
    #[props(default)]
    pub force_private: Option<bool>,
    /// Modal title override.
    #[props(default = "Highlight & Reflect".to_string())]
    pub title: String,
    /// Submit button label override.
    #[props(default)]
    pub submit_label: Option<String>,
    /// Submitting flag controlled by parent.
    #[props(default = false)]
    pub submitting: bool,
    pub on_confirm: EventHandler<ScriptureHighlightDraft>,
    pub on_cancel: EventHandler<()>,
}

#[component]
pub fn ScriptureHighlightModal(props: ScriptureHighlightModalProps) -> Element {
    let open = use_signal(|| true);
    let is_authenticated = auth_store::is_authenticated();
    let default_private = props.force_private.unwrap_or_else(|| {
        if !is_authenticated {
            true
        } else {
            SETTINGS.resolve().faith().peek().reader.default_highlight_private
        }
    });

    let mut is_private = use_signal(move || default_private);
    let mut color = use_signal(move || props.initial_color);
    let mut note = use_signal(move || props.initial_note.clone());
    let mut selected_tags = use_signal(move || props.initial_tags.clone());
    let mut custom_tag_open = use_signal(|| false);
    let mut custom_tag_input = use_signal(String::new);
    let mut also_post_note = use_signal(|| false);

    let submitting = props.submitting;
    let force_private = props.force_private;
    let on_confirm = props.on_confirm;
    let on_cancel = props.on_cancel;

    let normalize_custom_tag = |raw: &str| -> Option<String> {
        let cleaned: String = raw
            .trim()
            .trim_start_matches('#')
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        }
    };

    let mut commit_custom_tag = move || {
        let draft = custom_tag_input.read().clone();
        if let Some(tag) = normalize_custom_tag(&draft) {
            let mut tags = selected_tags.write();
            if !tags.iter().any(|t| t.eq_ignore_ascii_case(&tag)) {
                tags.push(tag);
            }
        }
        custom_tag_input.set(String::new());
    };

    let do_submit = move || {
        if submitting {
            return;
        }
        let priv_flag = force_private.unwrap_or(*is_private.read());
        // Remember user's last public/private preference when signed in.
        if is_authenticated && force_private.is_none() {
            let mut reader = SETTINGS.resolve().faith().peek().reader.clone();
            if reader.default_highlight_private != priv_flag {
                reader.default_highlight_private = priv_flag;
                spawn(async move {
                    settings_store::update_faith_reader_prefs(reader).await;
                });
            }
        }
        let mut tags = selected_tags.read().clone();
        if let Some(extra) = normalize_custom_tag(&custom_tag_input.read())
            && !tags.iter().any(|t| t.eq_ignore_ascii_case(&extra))
        {
            tags.push(extra);
        }
        let raw_note = note.read().trim().to_string();
        let draft = ScriptureHighlightDraft {
            is_private: priv_flag,
            color: *color.read(),
            note: if raw_note.is_empty() {
                None
            } else {
                Some(raw_note)
            },
            tags,
            also_post_note: !priv_flag && *also_post_note.read(),
        };
        on_confirm.call(draft);
    };

    let active_color = *color.read();
    let cur_private = force_private.unwrap_or(*is_private.read());
    let btn_label = props.submit_label.clone().unwrap_or_else(|| {
        if cur_private {
            "Save Private Note".to_string()
        } else if *also_post_note.read() {
            "Publish Highlight & Post".to_string()
        } else {
            "Publish Highlight".to_string()
        }
    });

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "max-h-[88vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !submitting {
                    on_cancel.call(());
                }
            })),
            div { class: "flex items-center justify-between px-5 py-4 border-b border-border shrink-0",
                DialogTitle { class: "text-lg font-bold", "{props.title}" }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded-lg transition",
                    aria_label: "Close",
                    disabled: submitting,
                    onclick: move |_| on_cancel.call(()),
                    crate::components::icons::XMarkAlt2Icon { class: "w-5 h-5".to_string() }
                }
            }

            div { class: "p-5 space-y-4 overflow-y-auto scrollbar-styled",
                // Live ribbon preview of the highlighted passage
                div {
                    class: "border-l-4 {active_color.border_class()} {active_color.ribbon_bg_class()} rounded-r-xl pl-4 pr-3 py-3",
                    p { class: "font-serif text-base text-foreground leading-relaxed line-clamp-5",
                        "“{props.content}”"
                    }
                    p { class: "text-xs font-medium text-muted-foreground mt-2",
                        "— {props.reference}"
                    }
                }

                // Public vs Private selector
                if force_private.is_none() {
                    div { class: "space-y-1.5",
                        p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                            "Visibility"
                        }
                        div { class: "grid grid-cols-2 gap-2",
                            button {
                                r#type: "button",
                                disabled: !is_authenticated,
                                class: if !cur_private {
                                    "p-2.5 rounded-xl border-2 border-primary bg-primary/10 text-left transition"
                                } else {
                                    "p-2.5 rounded-xl border border-border hover:bg-accent/50 text-left transition disabled:opacity-50"
                                },
                                onclick: move |_| is_private.set(false),
                                div { class: "flex items-center gap-1.5 text-xs font-semibold text-foreground",
                                    crate::components::icons::GlobeIcon { class: "w-3.5 h-3.5 text-blue-500".to_string() }
                                    span { "Public (Nostr)" }
                                }
                                p { class: "text-[11px] text-muted-foreground mt-0.5",
                                    if is_authenticated {
                                        "Share as NIP-84 highlight for community fellowship"
                                    } else {
                                        "Sign in to share publicly on Nostr"
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: if cur_private {
                                    "p-2.5 rounded-xl border-2 border-primary bg-primary/10 text-left transition"
                                } else {
                                    "p-2.5 rounded-xl border border-border hover:bg-accent/50 text-left transition"
                                },
                                onclick: move |_| is_private.set(true),
                                div { class: "flex items-center gap-1.5 text-xs font-semibold text-foreground",
                                    crate::components::icons::LockIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                    span { "Private (Only You)" }
                                }
                                p { class: "text-[11px] text-muted-foreground mt-0.5",
                                    if is_authenticated {
                                        "NIP-44 encrypted to your key & synced across devices"
                                    } else {
                                        "Saved privately on this device"
                                    }
                                }
                            }
                        }
                    }
                }

                // 8-color highlight ribbon picker
                div { class: "space-y-1.5",
                    p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                        "Highlight Color"
                    }
                    div { class: "flex flex-wrap gap-2",
                        for swatch in HighlightColor::ALL.iter().copied() {
                            {
                                let is_sel = active_color == swatch;
                                rsx! {
                                    button {
                                        key: "{swatch.id()}",
                                        r#type: "button",
                                        title: "{swatch.label()}",
                                        aria_label: "Highlight color {swatch.label()}",
                                        class: if is_sel {
                                            "w-8 h-8 rounded-full {swatch.swatch_class()} ring-2 ring-offset-2 ring-offset-background ring-foreground scale-110 transition"
                                        } else {
                                            "w-8 h-8 rounded-full {swatch.swatch_class()} opacity-75 hover:opacity-100 hover:scale-105 transition"
                                        },
                                        onclick: move |_| color.set(swatch),
                                    }
                                }
                            }
                        }
                    }
                }

                // Reflection / Personal study note textarea
                div { class: "space-y-1.5",
                    label {
                        class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                        r#for: "scripture-highlight-note",
                        if cur_private {
                            "Personal Study Note or Prayer (Optional)"
                        } else {
                            "Share Your Reflection or Thoughts (Optional)"
                        }
                    }
                    textarea {
                        id: "scripture-highlight-note",
                        class: "w-full p-3 bg-background border border-border rounded-xl text-sm resize-none focus:outline-hidden focus:ring-2 focus:ring-primary transition",
                        rows: 3,
                        placeholder: if cur_private {
                            "Write personal notes, prayers, or study observations..."
                        } else {
                            "What spoke to you in this passage? Share encouragement, a prayer, or insight..."
                        },
                        value: "{note}",
                        oninput: move |e| note.set(e.value()),
                        onkeydown: move |evt: KeyboardEvent| {
                            if evt.key() == Key::Enter
                                && (evt.modifiers().ctrl() || evt.modifiers().meta())
                            {
                                evt.stop_propagation();
                                evt.prevent_default();
                                do_submit();
                            }
                        },
                    }
                }

                // Feeling / topic tags (curated presets + custom free-type box)
                div { class: "space-y-1.5",
                    p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                        "Theme / Mood (Optional)"
                    }
                    div { class: "flex flex-wrap items-center gap-1.5",
                        for (tag_id, tag_label) in SCRIPTURE_MOOD_TAGS.iter().copied() {
                            {
                                let active = selected_tags
                                    .read()
                                    .iter()
                                    .any(|t| t.eq_ignore_ascii_case(tag_id));
                                rsx! {
                                    button {
                                        key: "{tag_id}",
                                        r#type: "button",
                                        class: if active {
                                            "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition"
                                        } else {
                                            "px-2.5 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground transition"
                                        },
                                        onclick: move |_| {
                                            let mut tags = selected_tags.write();
                                            if let Some(pos) = tags.iter().position(|t| t.eq_ignore_ascii_case(tag_id)) {
                                                tags.remove(pos);
                                            } else {
                                                tags.push(tag_id.to_string());
                                            }
                                        },
                                        "#{tag_label}"
                                    }
                                }
                            }
                        }

                        // Any custom themes already added by the user
                        for custom_tag in selected_tags
                            .read()
                            .iter()
                            .filter(|t| {
                                !SCRIPTURE_MOOD_TAGS
                                    .iter()
                                    .any(|(preset, _)| t.eq_ignore_ascii_case(preset))
                            })
                            .cloned()
                            .collect::<Vec<_>>()
                        {
                            {
                                let tag_to_remove = custom_tag.clone();
                                rsx! {
                                    button {
                                        key: "custom-{custom_tag}",
                                        r#type: "button",
                                        title: "Click to remove #{custom_tag}",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition",
                                        onclick: move |_| {
                                            selected_tags
                                                .write()
                                                .retain(|t| !t.eq_ignore_ascii_case(&tag_to_remove));
                                        },
                                        "#{custom_tag}"
                                        crate::components::icons::XIcon { class: "w-3 h-3 opacity-80".to_string() }
                                    }
                                }
                            }
                        }

                        // Last option: custom free-type theme pill
                        if *custom_tag_open.read() {
                            div { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full border border-primary bg-background focus-within:ring-2 focus-within:ring-primary/40",
                                span { class: "text-xs font-semibold text-muted-foreground select-none", "#" }
                                input {
                                    r#type: "text",
                                    autofocus: true,
                                    maxlength: 32,
                                    placeholder: "Humbled",
                                    class: "w-24 bg-transparent text-xs text-foreground placeholder:text-muted-foreground/70 focus:outline-hidden py-0.5",
                                    value: "{custom_tag_input}",
                                    oninput: move |e| custom_tag_input.set(e.value()),
                                    onkeydown: move |evt: KeyboardEvent| {
                                        match evt.key() {
                                            Key::Enter => {
                                                evt.prevent_default();
                                                evt.stop_propagation();
                                                commit_custom_tag();
                                                custom_tag_open.set(false);
                                            }
                                            Key::Escape => {
                                                evt.prevent_default();
                                                evt.stop_propagation();
                                                custom_tag_input.set(String::new());
                                                custom_tag_open.set(false);
                                            }
                                            _ => {}
                                        }
                                    },
                                }
                                button {
                                    r#type: "button",
                                    class: "text-[11px] font-semibold text-primary hover:underline px-1",
                                    onclick: move |_| {
                                        commit_custom_tag();
                                        custom_tag_open.set(false);
                                    },
                                    "Add"
                                }
                            }
                        } else {
                            button {
                                r#type: "button",
                                class: "px-2.5 py-1 rounded-full text-xs font-medium border border-dashed border-border bg-muted/40 text-muted-foreground hover:text-foreground hover:border-primary/60 transition",
                                onclick: move |_| custom_tag_open.set(true),
                                "# Custom..."
                            }
                        }
                    }
                }

                // Optional Home feed cross-post when public
                if !cur_private && is_authenticated {
                    label { class: "flex items-start gap-2.5 p-3 rounded-xl bg-muted/40 border border-border/60 cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "mt-0.5 rounded border-border",
                            checked: *also_post_note.read(),
                            onchange: move |evt| also_post_note.set(evt.checked()),
                        }
                        div {
                            p { class: "text-xs font-semibold text-foreground",
                                "Also share to my Home feed"
                            }
                            p { class: "text-[11px] text-muted-foreground",
                                "Publishes a Nostr note quoting this NIP-84 highlight so all your followers see it."
                            }
                        }
                    }
                }
            }

            div { class: "flex items-center justify-between gap-3 px-5 py-3.5 border-t border-border shrink-0",
                span { class: "text-[11px] text-muted-foreground hidden sm:inline",
                    "Ctrl/⌘+Enter to save"
                }
                div { class: "flex items-center gap-2 ml-auto",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg text-sm hover:bg-accent transition",
                        disabled: submitting,
                        onclick: move |_| on_cancel.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition disabled:opacity-50",
                        disabled: submitting,
                        onclick: move |_| do_submit(),
                        if submitting { "Saving..." } else { "{btn_label}" }
                    }
                }
            }
        }
    }
}
