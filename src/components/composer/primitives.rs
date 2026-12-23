//! Shared form primitives for composers (`ComposerCard`, `ComposerField`,
//! `ComposerTagChips`, `ComposerSegmentedControl`, `ComposerDraftBanner`).

use crate::components::icons::{HashIcon, SparklesIcon, XIcon};
use dioxus::prelude::*;

/// Parse comma/space/newline-separated hashtag text into normalized lowercase
/// tokens (without leading `#`, deduplicated preserving order).
pub fn parse_tag_tokens(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for piece in raw.split(|c: char| c == ',' || c == '\n' || c.is_whitespace()) {
        let clean = piece.trim().trim_start_matches('#').trim().to_lowercase();
        if !clean.is_empty() && !out.contains(&clean) {
            out.push(clean);
        }
    }
    out
}

/// Elevated theme-semantic card grouping related fields inside a composer.
#[component]
pub fn ComposerCard(
    #[props(default)] title: Option<String>,
    #[props(default)] description: Option<String>,
    #[props(default)] header_right: Option<Element>,
    #[props(default)] class: Option<String>,
    children: Element,
) -> Element {
    let extra = class.unwrap_or_default();
    rsx! {
        section { class: "rounded-2xl bg-card border border-border p-4 sm:p-5 space-y-4 {extra}",
            if title.is_some() || description.is_some() || header_right.is_some() {
                div { class: "flex items-start justify-between gap-3",
                    div { class: "min-w-0 space-y-0.5",
                        if let Some(ref t) = title {
                            h2 { class: "text-sm font-semibold text-foreground tracking-tight", "{t}" }
                        }
                        if let Some(ref d) = description {
                            p { class: "text-xs text-muted-foreground leading-relaxed", "{d}" }
                        }
                    }
                    if let Some(right) = header_right {
                        div { class: "shrink-0", {right} }
                    }
                }
            }
            {children}
        }
    }
}

/// Consistent labeled field wrapper with optional required indicator, helper
/// caption, right-side meta/counter, and inline validation message.
#[component]
pub fn ComposerField(
    label: String,
    #[props(default = false)] required: bool,
    #[props(default)] helper: Option<String>,
    #[props(default)] counter: Option<String>,
    #[props(default)] error: Option<String>,
    children: Element,
) -> Element {
    rsx! {
        div { class: "space-y-1.5",
            div { class: "flex items-center justify-between gap-2",
                label { class: "text-sm font-medium text-foreground flex items-center gap-1",
                    span { "{label}" }
                    if required {
                        span { class: "text-blue-500 font-bold", aria_hidden: "true", "*" }
                    }
                }
                if let Some(ref count) = counter {
                    span { class: "text-xs text-muted-foreground tabular-nums", "{count}" }
                }
            }
            {children}
            if let Some(ref err) = error {
                p { class: "text-xs text-destructive font-medium", "{err}" }
            } else if let Some(ref h) = helper {
                p { class: "text-xs text-muted-foreground leading-snug", "{h}" }
            }
        }
    }
}

/// Interactive `#hashtag` chip editor replacing raw comma-separated inputs.
#[component]
pub fn ComposerTagChips(
    mut tags: Signal<Vec<String>>,
    #[props(default = "Add tag and press Enter…".to_string())] placeholder: String,
    #[props(default)] suggestions: Vec<String>,
    #[props(default = false)] disabled: bool,
    #[props(default = 20)] max_tags: usize,
) -> Element {
    let mut draft = use_signal(String::new);

    let mut commit_draft = move || {
        let raw = draft.peek().clone();
        let parsed = parse_tag_tokens(&raw);
        if parsed.is_empty() {
            draft.set(String::new());
            return;
        }
        let mut list = tags.write();
        for tok in parsed {
            if list.len() >= max_tags {
                break;
            }
            if !list.contains(&tok) {
                list.push(tok);
            }
        }
        drop(list);
        draft.set(String::new());
    };

    let current_tags = tags.read().clone();
    let unused_suggestions: Vec<String> = suggestions
        .into_iter()
        .map(|s| s.trim().trim_start_matches('#').to_lowercase())
        .filter(|s| !s.is_empty() && !current_tags.contains(s))
        .collect();

    rsx! {
        div { class: "space-y-2",
            div { class: "flex flex-wrap items-center gap-1.5 p-2 rounded-xl bg-background border border-border focus-within:ring-2 focus-within:ring-blue-500/50 focus-within:border-blue-500/60 transition",
                for (idx, tag) in current_tags.iter().enumerate() {
                    span {
                        key: "chip-{tag}",
                        class: "inline-flex items-center gap-1 pl-2.5 pr-1.5 py-1 rounded-full text-xs font-medium bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/20",
                        "#{tag}"
                        if !disabled {
                            button {
                                r#type: "button",
                                aria_label: "Remove tag {tag}",
                                class: "p-0.5 rounded-full hover:bg-blue-500/20 transition cursor-pointer",
                                onclick: move |_| {
                                    let mut list = tags.write();
                                    if idx < list.len() {
                                        list.remove(idx);
                                    }
                                },
                                XIcon { class: "w-3 h-3".to_string() }
                            }
                        }
                    }
                }
                if current_tags.len() < max_tags {
                    input {
                        r#type: "text",
                        disabled,
                        value: "{draft}",
                        placeholder: if current_tags.is_empty() { placeholder.clone() } else { "Add another…".to_string() },
                        class: "flex-1 min-w-[130px] px-1.5 py-1 text-sm bg-transparent text-foreground placeholder:text-muted-foreground focus:outline-hidden",
                        oninput: move |e| {
                            let val = e.value();
                            if val.contains(',') || val.ends_with(' ') {
                                draft.set(val);
                                commit_draft();
                            } else {
                                draft.set(val);
                            }
                        },
                        onkeydown: move |e: KeyboardEvent| {
                            if e.key() == Key::Enter {
                                e.prevent_default();
                                commit_draft();
                            } else if e.key() == Key::Backspace && draft.peek().is_empty() {
                                tags.write().pop();
                            }
                        },
                        onblur: move |_| commit_draft(),
                    }
                }
            }
            if !unused_suggestions.is_empty() && !disabled && current_tags.len() < max_tags {
                div { class: "flex items-center flex-wrap gap-1.5",
                    span { class: "inline-flex items-center gap-1 text-[11px] text-muted-foreground mr-0.5",
                        HashIcon { class: "w-3 h-3".to_string() }
                        "Suggested:"
                    }
                    for s in unused_suggestions.iter().take(6) {
                        {
                            let s_val = s.clone();
                            rsx! {
                                button {
                                    key: "sug-{s}",
                                    r#type: "button",
                                    class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted/70 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer",
                                    onclick: move |_| {
                                        let mut list = tags.write();
                                        if list.len() < max_tags && !list.contains(&s_val) {
                                            list.push(s_val.clone());
                                        }
                                    },
                                    "+ #{s}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Option descriptor for [`ComposerSegmentedControl`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentedOption {
    pub value: String,
    pub label: String,
}

impl SegmentedOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

/// Tactile pill segmented toggle (Write/Preview, Standard/Zap Poll, Live/Scheduled).
#[component]
pub fn ComposerSegmentedControl(
    options: Vec<SegmentedOption>,
    value: String,
    on_change: EventHandler<String>,
    #[props(default = false)] compact: bool,
    #[props(default = false)] disabled: bool,
) -> Element {
    let pad = if compact {
        "px-2.5 py-1 text-xs"
    } else {
        "px-3.5 py-1.5 text-sm"
    };
    rsx! {
        div {
            role: "tablist",
            class: "inline-flex items-center p-1 rounded-xl bg-muted/75 border border-border/70 gap-0.5",
            for opt in options {
                {
                    let is_active = opt.value == value;
                    let val_click = opt.value.clone();
                    rsx! {
                        button {
                            key: "seg-{opt.value}",
                            r#type: "button",
                            role: "tab",
                            aria_selected: is_active,
                            disabled,
                            class: if is_active {
                                format!("{pad} rounded-lg font-semibold bg-card text-foreground shadow-xs transition cursor-pointer")
                            } else {
                                format!("{pad} rounded-lg font-medium text-muted-foreground hover:text-foreground transition cursor-pointer")
                            },
                            onclick: move |_| on_change.call(val_click.clone()),
                            "{opt.label}"
                        }
                    }
                }
            }
        }
    }
}

/// Frosted draft-recovery notice bar for composers with local or NIP-37 drafts.
#[component]
pub fn ComposerDraftBanner(
    message: String,
    #[props(default = "Resume".to_string())] resume_label: String,
    on_resume: EventHandler<()>,
    on_discard: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "p-3.5 rounded-2xl bg-blue-500/8 border border-blue-500/25 flex flex-wrap items-center justify-between gap-3",
            div { class: "flex items-center gap-2.5 min-w-0",
                span { class: "w-7 h-7 rounded-full bg-blue-500/15 text-blue-500 flex items-center justify-center shrink-0",
                    SparklesIcon { class: "w-4 h-4".to_string() }
                }
                span { class: "text-sm text-foreground font-medium truncate", "{message}" }
            }
            div { class: "flex items-center gap-2 shrink-0",
                button {
                    r#type: "button",
                    class: "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_discard.call(()),
                    "Discard"
                }
                button {
                    r#type: "button",
                    class: "px-3.5 py-1 rounded-full text-xs font-semibold text-white bg-blue-500 hover:bg-blue-600 transition cursor-pointer",
                    onclick: move |_| on_resume.call(()),
                    "{resume_label}"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tag_tokens_normalizes_and_deduplicates() {
        assert_eq!(
            parse_tag_tokens("#Nostr, bitcoin  #NOSTR\nphotos"),
            vec!["nostr", "bitcoin", "photos"]
        );
    }
}
