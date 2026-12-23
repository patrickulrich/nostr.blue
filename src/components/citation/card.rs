//! Citation Card Component (NKBIP-03 Kinds 30–33)
//!
//! Clean `rounded-2xl` cards using `crates/icons` SVGs (zero raw emojis), canonical
//! `nevent1…` identifiers, `WotAuthorCue`, `NoteFollowReportBanner`, and `ContentMenu`.
use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::icons::{
    BookOpenIcon, ExternalLinkIcon, GlobeIcon, Link2Icon, SparklesIcon,
};
use crate::components::{NoteFollowReportBanner, WotAuthorCue};
use crate::stores::citation_store::CachedCitation;
use crate::utils::nkbip03::{Citation, CitationType};
use dioxus::prelude::*;
use url::Url;

/// Visual styling metadata for NKBIP-03 citation kinds.
pub struct CitationStyle {
    pub label: &'static str,
    pub bg_class: &'static str,
    pub text_class: &'static str,
}

impl CitationStyle {
    pub fn badge_class(&self) -> String {
        format!("{} {}", self.bg_class, self.text_class)
    }
}

pub fn get_citation_style(citation_type: &CitationType) -> CitationStyle {
    match citation_type {
        CitationType::Internal => CitationStyle {
            label: "Nostr",
            bg_class: "bg-indigo-500/15",
            text_class: "text-indigo-700 dark:text-indigo-300",
        },
        CitationType::ExternalWeb => CitationStyle {
            label: "Web",
            bg_class: "bg-blue-500/15",
            text_class: "text-blue-700 dark:text-blue-300",
        },
        CitationType::Hardcopy => CitationStyle {
            label: "Book",
            bg_class: "bg-amber-500/15",
            text_class: "text-amber-700 dark:text-amber-300",
        },
        CitationType::Prompt => CitationStyle {
            label: "AI",
            bg_class: "bg-violet-500/15",
            text_class: "text-violet-700 dark:text-violet-300",
        },
    }
}

/// SVG icon corresponding to a NKBIP-03 citation type.
#[component]
pub fn CitationTypeIcon(
    citation_type: CitationType,
    #[props(default = "w-3.5 h-3.5".to_string())] class: String,
) -> Element {
    match citation_type {
        CitationType::Internal => rsx! { Link2Icon { class } },
        CitationType::ExternalWeb => rsx! { GlobeIcon { class } },
        CitationType::Hardcopy => rsx! { BookOpenIcon { class } },
        CitationType::Prompt => rsx! { SparklesIcon { class } },
    }
}

/// Citation type pill badge with SVG icon.
#[component]
pub fn CitationTypeBadge(citation_type: CitationType) -> Element {
    let style = get_citation_style(&citation_type);
    let badge_class = style.badge_class();
    rsx! {
        span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 text-xs font-medium rounded-full {badge_class}",
            CitationTypeIcon { citation_type, class: "w-3 h-3".to_string() }
            span { "{style.label}" }
        }
    }
}

/// Citation card for grid/list display.
#[component]
pub fn CitationCard(
    citation: CachedCitation,
    #[props(default = None)] on_click: Option<EventHandler<CachedCitation>>,
) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(citation.event.clone());
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let base = citation.citation.base();
    let citation_type = citation.citation.citation_type();
    let title = base.title.clone();
    let author = base.author.clone();
    let content_preview = base.content.clone();
    let accessed_on = base.accessed_on.clone();
    let nevent = citation.identifier();
    let event_id = citation.event.id.to_hex();
    let author_pubkey = citation.event.pubkey.to_hex();
    let preview = if content_preview.chars().count() > 140 {
        let truncated: String = content_preview.chars().take(140).collect();
        format!("{}…", truncated.trim())
    } else {
        content_preview
    };
    let type_specific_info = match &citation.citation {
        Citation::ExternalWeb(c) => Some(("URL", c.url.clone())),
        Citation::Hardcopy(c) => c
            .doi
            .clone()
            .map(|d| ("DOI", d))
            .or_else(|| c.published_by.clone().map(|p| ("Publisher", p))),
        Citation::Prompt(c) => Some((
            "Model",
            match &c.version {
                Some(v) if !v.is_empty() => format!("{} ({})", c.llm, v),
                _ => c.llm.clone(),
            },
        )),
        Citation::Internal(c) => Some(("Ref", c.coordinate.clone())),
    };
    let citation_for_click = citation.clone();
    let citation_for_key = citation.clone();
    let is_clickable = on_click.is_some();
    let cursor_class = if is_clickable { "cursor-pointer" } else { "" };
    let tabindex_val = if is_clickable { "0" } else { "-1" };
    let role_val = if is_clickable { "button" } else { "" };

    rsx! {
        div {
            class: "group relative bg-card rounded-2xl border border-border/60 shadow-xs overflow-hidden hover:border-primary/40 hover:shadow-md transition-all {cursor_class}",
            tabindex: "{tabindex_val}",
            role: "{role_val}",
            onclick: move |_| {
                if let Some(handler) = on_click {
                    handler.call(citation_for_click.clone());
                }
            },
            onkeydown: move |evt: KeyboardEvent| {
                let is_activation_key = match evt.key() {
                    Key::Enter => true,
                    Key::Character(ref ch) if ch == " " => true,
                    _ => false,
                };
                if on_click.is_some() && is_activation_key {
                    evt.prevent_default();
                    if let Some(handler) = on_click {
                        handler.call(citation_for_key.clone());
                    }
                }
            },
            div {
                class: "absolute top-2.5 right-2.5 z-20 opacity-0 group-hover:opacity-100 focus-within:opacity-100 transition-opacity",
                onclick: move |e| e.stop_propagation(),
                ContentMenu {
                    content_type: ContentMenuType::Citation,
                    author_pubkey: author_pubkey.clone(),
                    naddr: nevent.clone(),
                    event_id: Some(event_id.clone()),
                    title: Some(title.clone()),
                }
            }
            div { class: "p-4 space-y-2.5",
                NoteFollowReportBanner { event_id: event_id.clone() }
                div { class: "flex items-center justify-between gap-2 pr-8",
                    div { class: "flex items-center gap-1.5",
                        CitationTypeBadge { citation_type: citation_type.clone() }
                        WotAuthorCue { author_pubkey: author_pubkey.clone() }
                    }
                    if let Some(ref date) = accessed_on {
                        span { class: "text-[11px] text-muted-foreground tabular-nums",
                            "{date}"
                        }
                    }
                }
                h3 { class: "nb-font-editorial text-base font-bold line-clamp-2 group-hover:text-primary transition-colors leading-snug",
                    if title.is_empty() { "Untitled Citation" } else { "{title}" }
                }
                if !author.is_empty() {
                    p { class: "text-xs text-muted-foreground", "by {author}" }
                }
                if !preview.is_empty() {
                    p { class: "text-xs sm:text-sm text-muted-foreground/85 line-clamp-3 italic leading-relaxed",
                        "“{preview}”"
                    }
                }
                if let Some((label, value)) = type_specific_info {
                    div { class: "flex items-center gap-1.5 text-xs text-muted-foreground pt-2.5 border-t border-border/60",
                        span { class: "font-medium shrink-0", "{label}:" }
                        span { class: "truncate font-mono text-[11px]", "{value}" }
                    }
                }
            }
        }
    }
}

/// Compact citation card for picker & inline lists.
#[component]
pub fn CitationCardCompact(
    citation: CachedCitation,
    #[props(default = None)] on_click: Option<EventHandler<CachedCitation>>,
) -> Element {
    let citation_type = citation.citation.citation_type();
    let short_display = citation.citation.short_display();
    let secondary_info = match &citation.citation {
        Citation::ExternalWeb(c) => Url::parse(&c.url)
            .or_else(|_| Url::parse(&format!("https://{}", c.url)))
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_string())),
        Citation::Hardcopy(c) => c.published_by.clone(),
        Citation::Prompt(c) => Some(match &c.version {
            Some(v) if !v.is_empty() => format!("{} ({})", c.llm, v),
            _ => c.llm.clone(),
        }),
        Citation::Internal(_) => Some("Nostr event".to_string()),
    };
    let citation_for_click = citation.clone();
    let citation_for_key = citation.clone();
    let is_clickable = on_click.is_some();
    let cursor_class = if is_clickable { "cursor-pointer" } else { "" };
    let tabindex_val = if is_clickable { "0" } else { "-1" };
    let role_val = if is_clickable { "button" } else { "" };
    let style = get_citation_style(&citation_type);

    rsx! {
        div {
            class: "flex items-center gap-3 p-3 rounded-xl border border-border/60 bg-card hover:bg-accent/50 transition {cursor_class}",
            tabindex: "{tabindex_val}",
            role: "{role_val}",
            onclick: move |_| {
                if let Some(handler) = on_click {
                    handler.call(citation_for_click.clone());
                }
            },
            onkeydown: move |evt: KeyboardEvent| {
                let is_activation_key = match evt.key() {
                    Key::Enter => true,
                    Key::Character(ref ch) if ch == " " => true,
                    _ => false,
                };
                if on_click.is_some() && is_activation_key {
                    evt.prevent_default();
                    if let Some(handler) = on_click {
                        handler.call(citation_for_key.clone());
                    }
                }
            },
            div { class: "shrink-0 w-8 h-8 rounded-full flex items-center justify-center {style.badge_class()}",
                CitationTypeIcon { citation_type, class: "w-4 h-4".to_string() }
            }
            div { class: "flex-1 min-w-0",
                p { class: "text-sm font-medium text-foreground truncate", "{short_display}" }
                if let Some(ref info) = secondary_info {
                    p { class: "text-xs text-muted-foreground truncate", "{info}" }
                }
            }
            if !is_clickable {
                span { class: "p-1 text-muted-foreground",
                    ExternalLinkIcon { class: "w-4 h-4".to_string() }
                }
            }
        }
    }
}

/// Mini citation badge for inline display.
#[component]
pub fn CitationBadge(
    citation: CachedCitation,
    #[props(default = None)] on_click: Option<EventHandler<CachedCitation>>,
) -> Element {
    let citation_type = citation.citation.citation_type();
    let short_display = citation.citation.short_display();
    let citation_for_click = citation.clone();
    let citation_for_key = citation.clone();
    let is_clickable = on_click.is_some();
    let cursor_class = if is_clickable { "cursor-pointer" } else { "" };
    let tabindex_val = if is_clickable { "0" } else { "-1" };
    let role_val = if is_clickable { "button" } else { "" };
    rsx! {
        span {
            class: "inline-flex items-center gap-1.5 px-2.5 py-1 text-xs rounded-full border border-border hover:bg-accent transition {cursor_class}",
            tabindex: "{tabindex_val}",
            role: "{role_val}",
            onclick: move |_| {
                if let Some(handler) = on_click {
                    handler.call(citation_for_click.clone());
                }
            },
            onkeydown: move |evt: KeyboardEvent| {
                let is_activation_key = match evt.key() {
                    Key::Enter => true,
                    Key::Character(ref ch) if ch == " " => true,
                    _ => false,
                };
                if on_click.is_some() && is_activation_key {
                    evt.prevent_default();
                    if let Some(handler) = on_click {
                        handler.call(citation_for_key.clone());
                    }
                }
            },
            CitationTypeIcon { citation_type, class: "w-3 h-3".to_string() }
            span { class: "truncate max-w-[150px]", "{short_display}" }
        }
    }
}

/// Skeleton loader for citation cards.
#[component]
pub fn CitationCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card rounded-2xl border border-border/60 overflow-hidden animate-pulse",
            div { class: "p-4 space-y-3",
                div { class: "flex items-center justify-between",
                    div { class: "h-5 w-16 bg-muted rounded-full" }
                    div { class: "h-3.5 w-20 bg-muted rounded" }
                }
                div { class: "h-5 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-1/3" }
                div { class: "space-y-1.5 pt-1",
                    div { class: "h-3 bg-muted rounded w-full" }
                    div { class: "h-3 bg-muted rounded w-2/3" }
                }
                div { class: "flex items-center gap-2 pt-3 border-t border-border/60",
                    div { class: "h-3 w-8 bg-muted rounded" }
                    div { class: "h-3 w-32 bg-muted rounded" }
                }
            }
        }
    }
}

/// Skeleton loader for compact cards.
#[component]
pub fn CitationCardCompactSkeleton() -> Element {
    rsx! {
        div { class: "flex items-center gap-3 p-3 rounded-xl border border-border/60 animate-pulse",
            div { class: "w-8 h-8 rounded-full bg-muted" }
            div { class: "flex-1 space-y-1",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
            }
            div { class: "w-4 h-4 bg-muted rounded" }
        }
    }
}
