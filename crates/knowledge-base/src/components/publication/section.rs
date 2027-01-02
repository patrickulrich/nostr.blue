//! Publication Section Component (NKBIP-01 Kind 30041, nested Kind 30040, and mixed leaves)
//!
//! - Renders leaf sections (`30041`, `30818`, `30817`, `30023`) through the unified
//!   `AsciiDocContent` pipeline with Reader Kit typography, inline highlights, and `on_headings_ready`.
//! - Uses batched parallel `publication_store::fetch_sections_batch` + `use_stale_guard()` for
//!   nested `30040` sub-indexes and surfaces fetch errors cleanly with a Retry CTA.
//! - Replaces `FileVideoIcon` with `FileTextIcon` and backs `SectionOutline` with `ArticleTocList`.
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BookOpenIcon, ChevronDownIcon, ClockIcon, FileTextIcon,
    RefreshIcon,
};
use crate::components::viewers::article_viewer::toc_rail::ArticleTocList;
use crate::components::{AsciiDocContent, CitationMetadata};
use crate::hooks::use_stale_guard;
use crate::stores::publication_store::{self, AutoUpdate, PublicationSection};
use crate::utils::parsing::markdown::{ArticleHeading, ArticleHighlightSpan};
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;

/// Publication section content renderer.
#[component]
pub fn PublicationSectionContent(
    section: PublicationSection,
    #[props(default = AutoUpdate::No)] auto_update: AutoUpdate,
    #[props(default = true)] enable_book_links: bool,
    #[props(default = true)] show_header: bool,
    #[props(default)] prose_class: Option<String>,
    #[props(default)] prose_style: Option<String>,
    #[props(default)] container_id: Option<String>,
    #[props(default)] highlights: Vec<ArticleHighlightSpan>,
    #[props(default = None)] on_citations_loaded: Option<EventHandler<CitationMetadata>>,
    #[props(default = None)] on_headings_ready: Option<EventHandler<Vec<ArticleHeading>>>,
    #[props(default = None)] on_child_select: Option<EventHandler<String>>,
    #[props(default = None)] on_children_loaded: Option<EventHandler<Vec<PublicationSection>>>,
) -> Element {
    if section.is_index && !section.child_addresses.is_empty() {
        rsx! {
            NestedIndexContent {
                section,
                auto_update,
                show_header,
                on_child_select,
                on_children_loaded,
            }
        }
    } else {
        let author_npub = section.event.pubkey.to_bech32().ok();
        rsx! {
            article { class: "publication-section",
                if show_header {
                    header { class: "mb-6 pb-4 border-b border-border/70 space-y-2",
                        h1 { class: "nb-font-editorial text-2xl sm:text-3xl font-bold tracking-tight text-foreground leading-tight",
                            "{section.title}"
                        }
                        if let Some(ref sum) = section.summary {
                            p { class: "text-sm sm:text-base text-muted-foreground leading-relaxed",
                                "{sum}"
                            }
                        }
                    }
                }
                AsciiDocContent {
                    content: section.content.clone(),
                    event_kind: Some(section.kind),
                    mime_type: section.mime_type.as_ref().map(|m| m.standard.clone()),
                    created_at: Some(section.event.created_at.as_secs()),
                    title: Some(section.title.clone()),
                    enable_wikilinks: true,
                    enable_book_links,
                    enable_citations: true,
                    highlights,
                    prose_class: prose_class.or_else(|| Some("nb-font-editorial".to_string())),
                    prose_style,
                    container_id,
                    on_citations_loaded,
                    on_headings_ready,
                    author_npub,
                }
            }
        }
    }
}

/// Displays a nested `kind 30040` sub-index with batched child loading + explicit Retry on error.
#[component]
fn NestedIndexContent(
    section: PublicationSection,
    auto_update: AutoUpdate,
    show_header: bool,
    on_child_select: Option<EventHandler<String>>,
    on_children_loaded: Option<EventHandler<Vec<PublicationSection>>>,
) -> Element {
    let mut child_sections = use_signal(Vec::<PublicationSection>::new);
    let mut loading = use_signal(|| true);
    let mut fetch_error = use_signal(|| None::<String>);
    let mut retry_attempts = use_signal(|| 0u32);
    let guard = use_stale_guard();

    let child_addresses = section.child_addresses.clone();
    let parent_seen_on_base = section.seen_on.clone();
    let parent_author_base = section.event.pubkey.to_hex();
    let addresses_key: String = child_addresses
        .iter()
        .map(|a| a.address.as_str())
        .collect::<Vec<_>>()
        .join("|");

    let retry_val = *retry_attempts.read();
    use_effect(use_reactive(
        (&addresses_key, &retry_val),
        move |(_, _)| {
            let token = guard.bump();
            let addresses = child_addresses.clone();
            let parent_seen_on = parent_seen_on_base.clone();
            let parent_author = parent_author_base.clone();
            loading.set(true);
            fetch_error.set(None);
            spawn(async move {
                match publication_store::fetch_sections_batch_with_fallback(
                    &addresses,
                    auto_update,
                    &parent_seen_on,
                    Some(&parent_author),
                )
                .await
                {
                    Ok(loaded) => {
                        if guard.is_stale(token) {
                            return;
                        }
                        if !loaded.is_empty()
                            && let Some(cb) = on_children_loaded
                        {
                            cb.call(loaded.clone());
                        }
                        child_sections.set(loaded);
                        loading.set(false);
                    }
                    Err(e) => {
                        if guard.is_stale(token) {
                            return;
                        }
                        fetch_error.set(Some(e));
                        loading.set(false);
                    }
                }
            });
        },
    ));

    rsx! {
        article { class: "publication-section",
            if show_header {
                header { class: "mb-6 pb-4 border-b border-border/70",
                    h1 { class: "nb-font-editorial text-2xl sm:text-3xl font-bold tracking-tight text-foreground",
                        "{section.title}"
                    }
                    p { class: "text-sm text-muted-foreground mt-1.5",
                        "{section.child_addresses.len()} chapters"
                    }
                }
            }
            if *loading.read() {
                div { class: "space-y-3",
                    for _ in 0..5 {
                        div { class: "h-16 bg-muted/50 rounded-2xl animate-pulse" }
                    }
                }
            } else if let Some(ref err) = *fetch_error.read() {
                div { class: "rounded-2xl bg-destructive/10 border border-destructive/25 p-6 text-center space-y-3",
                    div { class: "flex items-center justify-center gap-2 text-destructive font-semibold text-sm",
                        AlertTriangleIcon { class: "w-4.5 h-4.5".to_string() }
                        span { "Failed to load chapters" }
                    }
                    p { class: "text-xs text-muted-foreground max-w-md mx-auto", "{err}" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-4 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-medium hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| {
                            let cur = *retry_attempts.peek();
                            retry_attempts.set(cur.wrapping_add(1));
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Retry"
                    }
                }
            } else if child_sections.read().is_empty() {
                div { class: "text-center py-10 text-muted-foreground space-y-2 rounded-2xl border border-dashed border-border",
                    BookOpenIcon { class: "w-10 h-10 mx-auto opacity-50".to_string() }
                    p { class: "text-sm", "No chapters could be resolved from connected relays." }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-muted hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            let cur = *retry_attempts.peek();
                            retry_attempts.set(cur.wrapping_add(1));
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Try again"
                    }
                }
            } else {
                div { class: "space-y-2.5",
                    for (idx, child) in child_sections.read().iter().enumerate() {
                        ChildSectionCard {
                            key: "{child.a_tag}",
                            section: child.clone(),
                            index: idx,
                            on_select: on_child_select,
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ChildSectionCard(
    section: PublicationSection,
    index: usize,
    on_select: Option<EventHandler<String>>,
) -> Element {
    let a_tag = section.a_tag.clone();
    let has_content = !section.content.is_empty();
    let is_nested = section.is_index;
    let child_count = section.child_addresses.len();
    rsx! {
        button {
            r#type: "button",
            class: "w-full flex items-center gap-3.5 p-4 rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 hover:bg-accent/40 transition text-left group cursor-pointer",
            onclick: move |_| {
                if let Some(handler) = &on_select {
                    handler.call(a_tag.clone());
                }
            },
            div { class: "w-8 h-8 rounded-full bg-primary/10 text-primary flex items-center justify-center text-xs font-semibold shrink-0 tabular-nums",
                "{index + 1}"
            }
            div { class: "flex-1 min-w-0",
                h3 { class: "font-semibold text-sm text-foreground group-hover:text-primary transition truncate",
                    "{section.title}"
                }
                if is_nested && child_count > 0 {
                    p { class: "text-xs text-muted-foreground mt-0.5", "{child_count} sections" }
                } else if has_content {
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "{estimate_word_count(&section.content)} words · {estimate_reading_time(&section.content)} min read"
                    }
                }
            }
            ChevronDownIcon { class: "w-4.5 h-4.5 -rotate-90 text-muted-foreground group-hover:text-foreground transition shrink-0".to_string() }
        }
    }
}

/// Previous / Next section bar.
#[component]
pub fn SectionNavigation(
    prev_section: Option<(String, String)>,
    next_section: Option<(String, String)>,
    on_navigate: EventHandler<String>,
) -> Element {
    rsx! {
        nav { class: "flex items-center justify-between gap-4 py-6 mt-8 border-t border-border/70",
            if let Some((addr, title)) = prev_section {
                button {
                    r#type: "button",
                    class: "flex items-center gap-2.5 text-sm text-muted-foreground hover:text-foreground transition max-w-[46%] cursor-pointer",
                    onclick: move |_| on_navigate.call(addr.clone()),
                    ArrowLeftIcon { class: "w-4 h-4 shrink-0".to_string() }
                    div { class: "text-left min-w-0",
                        span { class: "text-[11px] uppercase tracking-wider block text-muted-foreground/80", "Previous" }
                        span { class: "font-medium line-clamp-1 text-foreground", "{title}" }
                    }
                }
            } else {
                div {}
            }
            if let Some((addr, title)) = next_section {
                button {
                    r#type: "button",
                    class: "flex items-center gap-2.5 text-sm text-muted-foreground hover:text-foreground transition max-w-[46%] cursor-pointer",
                    onclick: move |_| on_navigate.call(addr.clone()),
                    div { class: "text-right min-w-0",
                        span { class: "text-[11px] uppercase tracking-wider block text-muted-foreground/80", "Next" }
                        span { class: "font-medium line-clamp-1 text-foreground", "{title}" }
                    }
                    ArrowLeftIcon { class: "w-4 h-4 rotate-180 shrink-0".to_string() }
                }
            } else {
                div {}
            }
        }
    }
}

/// Section loading skeleton.
#[component]
pub fn PublicationSectionSkeleton() -> Element {
    rsx! {
        article { class: "publication-section animate-pulse",
            header { class: "mb-6 pb-4 border-b border-border/70",
                div { class: "h-8 bg-muted rounded-lg w-2/3" }
            }
            div { class: "space-y-4",
                for _ in 0..5 {
                    div { class: "h-4 bg-muted rounded w-full" }
                }
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-4 bg-muted rounded w-5/6" }
            }
        }
    }
}

/// Section metadata strip (word count & reading time using `FileTextIcon`, never `FileVideoIcon`).
#[component]
pub fn SectionMetadata(section: PublicationSection) -> Element {
    rsx! {
        div { class: "flex flex-wrap items-center gap-4 text-xs text-muted-foreground",
            div { class: "flex items-center gap-1.5",
                FileTextIcon { class: "w-3.5 h-3.5".to_string() }
                span { {format!("{} words", estimate_word_count(&section.content))} }
            }
            div { class: "flex items-center gap-1.5",
                ClockIcon { class: "w-3.5 h-3.5".to_string() }
                span { {format!("{} min read", estimate_reading_time(&section.content))} }
            }
        }
    }
}

fn estimate_word_count(content: &str) -> usize {
    content.split_whitespace().count()
}

fn estimate_reading_time(content: &str) -> usize {
    std::cmp::max(1, estimate_word_count(content) / 200)
}

/// Section outline backed by unified `ArticleHeading`s + `ArticleTocList` + `scroll_to_heading_id`
/// (eliminating the legacy `user-content-` ID prefix mismatch).
#[component]
pub fn SectionOutline(
    headings: Vec<ArticleHeading>,
    #[props(default)] active_heading: Option<String>,
) -> Element {
    if headings.is_empty() {
        return rsx! {};
    }
    rsx! {
        nav { class: "section-outline",
            h4 { class: "text-[11px] font-semibold text-muted-foreground uppercase tracking-[0.14em] mb-2.5",
                "On this page"
            }
            ArticleTocList {
                headings,
                active_heading,
            }
        }
    }
}
