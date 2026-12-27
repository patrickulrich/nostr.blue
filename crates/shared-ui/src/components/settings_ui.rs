//! Shared Settings UI Kit built strictly on semantic Tailwind tokens
//! (`bg-card`, `border-border`, `text-foreground`, `text-muted-foreground`)
//! and `crates/icons` SVG components (zero hardcoded gray backgrounds, zero
//! raw emoji or Unicode arrow chrome).

use crate::components::icons::{ArrowLeftIcon, ChevronRightAltIcon};
use crate::components::PublishQueueIndicator;
use crate::ports::MobileMenuAvatarTrigger;
use dioxus::prelude::*;

/// Semantic accent tone for Settings icons, badges, and status pills.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTone {
    #[default]
    Primary,
    Neutral,
    Emerald,
    Amber,
    Destructive,
    Cyan,
    Violet,
}

impl SettingsTone {
    pub fn icon_box_class(self) -> &'static str {
        match self {
            Self::Primary => {
                "bg-blue-500/12 border-blue-500/25 text-blue-600 dark:text-blue-400"
            }
            Self::Neutral => "bg-muted border-border text-muted-foreground",
            Self::Emerald => {
                "bg-emerald-500/12 border-emerald-500/25 text-emerald-600 dark:text-emerald-400"
            }
            Self::Amber => {
                "bg-amber-500/12 border-amber-500/25 text-amber-600 dark:text-amber-400"
            }
            Self::Destructive => "bg-destructive/12 border-destructive/25 text-destructive",
            Self::Cyan => "bg-cyan-500/12 border-cyan-500/25 text-cyan-600 dark:text-cyan-400",
            Self::Violet => {
                "bg-violet-500/12 border-violet-500/25 text-violet-600 dark:text-violet-400"
            }
        }
    }

    pub fn pill_class(self) -> &'static str {
        match self {
            Self::Primary => "bg-blue-500/12 text-blue-600 dark:text-blue-400 border-blue-500/20",
            Self::Neutral => "bg-muted text-muted-foreground border-border/60",
            Self::Emerald => {
                "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border-emerald-500/25"
            }
            Self::Amber => {
                "bg-amber-500/12 text-amber-700 dark:text-amber-300 border-amber-500/25"
            }
            Self::Destructive => "bg-destructive/12 text-destructive border-destructive/25",
            Self::Cyan => "bg-cyan-500/12 text-cyan-700 dark:text-cyan-300 border-cyan-500/25",
            Self::Violet => {
                "bg-violet-500/12 text-violet-700 dark:text-violet-300 border-violet-500/25"
            }
        }
    }
}

/// Unified `52px` frosted sticky header for `/settings` and all settings sub-pages.
///
/// Matches Design System §8A (`pt-safe-top lg:pt-0`, `MobileMenuAvatarTrigger` on
/// root hub or `ArrowLeftIcon` back button on sub-pages, plus `PublishQueueIndicator`).
#[component]
pub fn SettingsPageHeader(
    title: String,
    #[props(default)] subtitle: Option<String>,
    #[props(default)] icon: Option<Element>,
    /// When `Some`, renders an SVG back link instead of the mobile drawer trigger.
    #[props(default)] back_to: Option<NavigationTarget>,
    #[props(default)] right: Option<Element>,
) -> Element {
    rsx! {
        header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
            div { class: "h-[52px] px-4 flex items-center justify-between gap-3 max-w-5xl mx-auto",
                div { class: "flex items-center gap-2.5 min-w-0",
                    if let Some(target) = back_to {
                        Link {
                            to: target,
                            aria_label: "Back to Settings",
                            class: "p-1.5 -ml-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0",
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                    } else {
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                    }
                    if let Some(icon_el) = icon {
                        div { class: "shrink-0 flex items-center justify-center", {icon_el} }
                    }
                    div { class: "min-w-0",
                        h1 { class: "text-base font-bold tracking-tight text-foreground truncate",
                            "{title}"
                        }
                        if let Some(ref sub) = subtitle {
                            p { class: "text-[11px] text-muted-foreground truncate hidden sm:block",
                                "{sub}"
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-2 shrink-0",
                    if let Some(right_el) = right {
                        {right_el}
                    }
                    div { class: "lg:hidden",
                        PublishQueueIndicator {}
                    }
                }
            }
        }
    }
}

/// Elevated semantic card grouping related settings controls.
#[component]
pub fn SettingsSectionCard(
    title: String,
    #[props(default)] description: Option<String>,
    #[props(default)] protocol_tag: Option<String>,
    #[props(default)] icon: Option<Element>,
    #[props(default)] tone: SettingsTone,
    #[props(default)] header_action: Option<Element>,
    #[props(default = false)] danger: bool,
    children: Element,
) -> Element {
    let card_border = if danger {
        "border-destructive/35 bg-destructive/[0.03]"
    } else {
        "border-border/70 bg-card"
    };
    let effective_tone = if danger {
        SettingsTone::Destructive
    } else {
        tone
    };
    let title_class = if danger {
        "text-base font-semibold text-destructive"
    } else {
        "text-base font-semibold text-foreground"
    };
    rsx! {
        section { class: "rounded-2xl border {card_border} p-5 sm:p-6 shadow-xs space-y-4",
            div { class: "flex items-start justify-between gap-3 flex-wrap",
                div { class: "flex items-start gap-3 min-w-0 flex-1",
                    if let Some(icon_el) = icon {
                        div { class: "w-10 h-10 rounded-xl border flex items-center justify-center shrink-0 {effective_tone.icon_box_class()}",
                            {icon_el}
                        }
                    }
                    div { class: "min-w-0 flex-1",
                        div { class: "flex flex-wrap items-center gap-2",
                            h2 { class: "{title_class}", "{title}" }
                            if let Some(ref tag) = protocol_tag {
                                span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium",
                                    "{tag}"
                                }
                            }
                        }
                        if let Some(ref desc) = description {
                            p { class: "text-xs text-muted-foreground mt-1 leading-relaxed",
                                "{desc}"
                            }
                        }
                    }
                }
                if let Some(action) = header_action {
                    div { class: "shrink-0", {action} }
                }
            }
            {children}
        }
    }
}

/// Interactive navigation row inside a settings card or category hub.
#[component]
pub fn SettingsNavRow(
    #[props(into)] to: NavigationTarget,
    title: String,
    #[props(default)] subtitle: Option<String>,
    #[props(default)] icon: Option<Element>,
    #[props(default)] tone: SettingsTone,
    #[props(default)] badge: Option<String>,
    #[props(default)] badge_tone: SettingsTone,
) -> Element {
    rsx! {
        Link {
            to,
            class: "flex items-center justify-between gap-3 p-3.5 rounded-xl bg-muted/35 hover:bg-accent/70 border border-border/60 hover:border-border transition group",
            div { class: "flex items-center gap-3 min-w-0 flex-1",
                if let Some(icon_el) = icon {
                    div { class: "w-9 h-9 rounded-xl border flex items-center justify-center shrink-0 {tone.icon_box_class()}",
                        {icon_el}
                    }
                }
                div { class: "min-w-0 flex-1",
                    div { class: "text-sm font-medium text-foreground group-hover:text-blue-500 transition truncate",
                        "{title}"
                    }
                    if let Some(ref sub) = subtitle {
                        div { class: "text-xs text-muted-foreground truncate mt-0.5",
                            "{sub}"
                        }
                    }
                }
            }
            div { class: "flex items-center gap-2 shrink-0",
                if let Some(ref text) = badge {
                    SettingsStatusPill { label: text.clone(), tone: badge_tone }
                }
                ChevronRightAltIcon { class: "w-4 h-4 text-muted-foreground group-hover:text-foreground transition".to_string() }
            }
        }
    }
}

/// Accessible switch toggle row built strictly on semantic theme tokens.
#[component]
pub fn SettingsToggleRow(
    title: String,
    #[props(default)] description: Option<String>,
    checked: bool,
    #[props(default = false)] disabled: bool,
    #[props(default)] badge: Option<String>,
    on_change: EventHandler<bool>,
) -> Element {
    let row_opacity = if disabled { "opacity-60 cursor-not-allowed" } else { "cursor-pointer" };
    rsx! {
        label { class: "flex items-center justify-between gap-4 p-3.5 rounded-xl bg-muted/35 border border-border/60 transition {row_opacity}",
            div { class: "min-w-0 flex-1",
                div { class: "flex items-center gap-2 flex-wrap",
                    span { class: "text-sm font-medium text-foreground", "{title}" }
                    if let Some(ref b) = badge {
                        span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium",
                            "{b}"
                        }
                    }
                }
                if let Some(ref desc) = description {
                    p { class: "text-xs text-muted-foreground mt-0.5 leading-relaxed",
                        "{desc}"
                    }
                }
            }
            div { class: "relative inline-flex items-center shrink-0",
                input {
                    r#type: "checkbox",
                    class: "sr-only peer",
                    aria_label: "{title}",
                    checked,
                    disabled,
                    onchange: move |evt| {
                        if !disabled {
                            on_change.call(evt.checked());
                        }
                    },
                }
                div { class: "w-11 h-6 bg-muted border border-border peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500/50 rounded-full peer peer-checked:after:translate-x-5 after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border/70 after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500 peer-checked:border-blue-500" }
            }
        }
    }
}

/// Option descriptor for [`SettingsSegmentedRow`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentedChoice {
    pub value: String,
    pub label: String,
}

impl SegmentedChoice {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

/// Clean segmented control row for 2–4 mutually-exclusive preferences.
#[component]
pub fn SettingsSegmentedRow(
    title: String,
    #[props(default)] description: Option<String>,
    options: Vec<SegmentedChoice>,
    selected: String,
    #[props(default = false)] disabled: bool,
    on_select: EventHandler<String>,
) -> Element {
    rsx! {
        div { class: "space-y-2.5",
            div {
                div { class: "text-sm font-medium text-foreground", "{title}" }
                if let Some(ref desc) = description {
                    p { class: "text-xs text-muted-foreground mt-0.5 leading-relaxed",
                        "{desc}"
                    }
                }
            }
            div { class: "inline-flex flex-wrap w-full sm:w-auto p-1 rounded-xl bg-muted/60 border border-border/60 gap-1",
                for opt in options {
                    {
                        let is_selected = opt.value == selected;
                        let val = opt.value.clone();
                        let btn_class = if is_selected {
                            "flex-1 sm:flex-initial px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-2xs text-xs font-semibold transition cursor-pointer"
                        } else {
                            "flex-1 sm:flex-initial px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition cursor-pointer"
                        };
                        rsx! {
                            button {
                                key: "{opt.value}",
                                r#type: "button",
                                disabled,
                                class: "{btn_class}",
                                onclick: move |_| on_select.call(val.clone()),
                                "{opt.label}"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Compact semantic status pill (`Synced`, `Active`, `Off`, `Play Store`, etc.).
#[component]
pub fn SettingsStatusPill(
    label: String,
    #[props(default)] tone: SettingsTone,
) -> Element {
    rsx! {
        span { class: "inline-flex items-center px-2.5 py-0.5 rounded-full border text-[11px] font-semibold whitespace-nowrap {tone.pill_class()}",
            "{label}"
        }
    }
}

/// Numeric count pill for navigation tiles (blocked users, muted words, relays).
#[component]
pub fn SettingsCountBadge(count: usize) -> Element {
    rsx! {
        span { class: "inline-flex items-center justify-center min-w-[1.5rem] px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-semibold tabular-nums",
            "{count}"
        }
    }
}
