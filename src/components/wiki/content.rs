//! Wiki Content Component — renders NIP-54 wiki pages (`kind 30818`) across
//! Djot, AsciiDoc, and Markdown with Formatted / Source / Raw JSON toggle,
//! wikilinks, book links, NKBIP-03 citations, NIP-84 highlights, and unified ToC.
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BookmarkIcon, CheckIcon, CopyIcon, ExternalLinkIcon,
    Repeat2Icon,
};
use crate::components::viewers::article_viewer::toc_rail::ArticleTocList;
use crate::components::{AsciiDocContent, CitationMetadata};
use crate::routes::Route;
use crate::stores::wiki_store::CachedWikiPage;
use crate::utils::asciidoc::copy_formatted_content;
use crate::utils::markdown::{ArticleHeading, ArticleHighlightSpan};
use crate::utils::parsing::asciidoc::detect_content_format_for_event;
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;

/// Display mode for wiki article body (`Formatted | Source | Raw`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WikiViewMode {
    #[default]
    Formatted,
    Source,
    RawJson,
}

/// Wiki page content renderer.
#[component]
pub fn WikiPageContent(
    page: CachedWikiPage,
    #[props(default = true)] show_header: bool,
    #[props(default)] container_id: Option<String>,
    #[props(default)] prose_class: Option<String>,
    #[props(default)] prose_style: Option<String>,
    #[props(default)] highlights: Vec<ArticleHighlightSpan>,
    #[props(default)] on_headings_ready: Option<EventHandler<Vec<ArticleHeading>>>,
    #[props(default)] on_highlight_click: Option<EventHandler<String>>,
) -> Element {
    let mut view_mode = use_signal(|| WikiViewMode::Formatted);
    let mut copied = use_signal(|| false);
    let mut citation_count = use_signal(|| 0usize);

    let format = detect_content_format_for_event(
        &page.event.content,
        Some(30818),
        page.article.mime_type.as_ref().map(|m| m.standard.as_str()),
        Some(page.event.created_at.as_secs()),
    );
    let author_npub = page.event.pubkey.to_bech32().ok();
    let current_mode = *view_mode.read();

    let handle_copy = {
        let content = page.event.content.clone();
        move |_| {
            let content = content.clone();
            spawn(async move {
                match copy_formatted_content(&content).await {
                    Ok(_) => {
                        copied.set(true);
                        spawn(async move {
                            crate::platform::timer::sleep_ms(2000).await;
                            copied.set(false);
                        });
                    }
                    Err(e) => log::error!("Failed to copy: {:?}", e),
                }
            });
        }
    };

    let raw_json = if current_mode == WikiViewMode::RawJson {
        serde_json::to_string_pretty(&page.event).unwrap_or_else(|_| "{}".to_string())
    } else {
        String::new()
    };

    rsx! {
        article { class: "wiki-page",
            if show_header {
                header { class: "mb-6 pb-5 border-b border-border/70 space-y-3",
                    div { class: "flex items-start justify-between gap-4 flex-wrap",
                        div { class: "min-w-0 flex-1 space-y-1.5",
                            div { class: "flex items-center gap-2 flex-wrap",
                                span { class: "px-2 py-0.5 rounded-full text-xs font-mono bg-muted/70 text-muted-foreground",
                                    "{page.article.identifier}"
                                }
                                span { class: "px-2 py-0.5 rounded-full text-xs font-medium bg-primary/10 text-primary",
                                    "{format.label()}"
                                }
                                if *citation_count.read() > 0 {
                                    {
                                        let count = *citation_count.read();
                                        let suffix = if count == 1 { "" } else { "s" };
                                        rsx! {
                                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 text-xs bg-violet-500/12 text-violet-700 dark:text-violet-300 rounded-full",
                                                BookmarkIcon { class: "w-3 h-3".to_string() }
                                                "{count} citation{suffix}"
                                            }
                                        }
                                    }
                                }
                            }
                            h1 { class: "nb-font-editorial text-2xl sm:text-3xl font-bold tracking-tight text-foreground leading-tight",
                                "{page.article.title}"
                            }
                        }
                        div { class: "flex items-center gap-1.5 shrink-0",
                            // Formatted | Source | Raw toggle
                            div { class: "inline-flex items-center rounded-full bg-muted/60 p-0.5 border border-border/60 text-xs",
                                for (mode, label) in [
                                    (WikiViewMode::Formatted, "Formatted"),
                                    (WikiViewMode::Source, "Source"),
                                    (WikiViewMode::RawJson, "Raw"),
                                ] {
                                    button {
                                        key: "{label}",
                                        r#type: "button",
                                        class: if current_mode == mode {
                                            "px-2.5 py-1 rounded-full bg-background text-foreground font-medium shadow-xs transition cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                        },
                                        onclick: move |_| view_mode.set(mode),
                                        "{label}"
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                title: "Copy source text",
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 text-xs font-medium border border-border/70 rounded-full hover:bg-accent transition cursor-pointer",
                                onclick: handle_copy,
                                if *copied.read() {
                                    CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                    span { "Copied" }
                                } else {
                                    CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { class: "hidden sm:inline", "Copy" }
                                }
                            }
                        }
                    }
                    if let Some(ref summary) = page.article.summary {
                        p { class: "text-base text-muted-foreground leading-relaxed", "{summary}" }
                    }
                    if !page.article.topics.is_empty() {
                        div { class: "flex flex-wrap gap-1.5 pt-0.5",
                            for topic in page.article.topics.iter() {
                                span {
                                    key: "topic-{topic}",
                                    class: "px-2.5 py-0.5 rounded-full text-xs font-medium bg-blue-500/10 text-blue-700 dark:text-blue-300",
                                    "#{topic}"
                                }
                            }
                        }
                    }
                }
            }

            match current_mode {
                WikiViewMode::Formatted => rsx! {
                    AsciiDocContent {
                        content: page.event.content.clone(),
                        format: Some(format),
                        event_kind: Some(30818),
                        mime_type: page.article.mime_type.as_ref().map(|m| m.standard.clone()),
                        created_at: Some(page.event.created_at.as_secs()),
                        title: Some(page.article.title.clone()),
                        enable_wikilinks: true,
                        enable_book_links: true,
                        enable_citations: true,
                        highlights: highlights.clone(),
                        prose_class: prose_class.clone().or_else(|| Some("nb-font-editorial".to_string())),
                        prose_style: prose_style.clone(),
                        container_id: container_id.clone(),
                        author_npub: author_npub.clone(),
                        author_pubkey: Some(page.event.pubkey.to_hex()),
                        on_headings_ready,
                        on_highlight_click,
                        on_citations_loaded: move |metadata: CitationMetadata| {
                            citation_count.set(metadata.count);
                        },
                    }
                },
                WikiViewMode::Source => rsx! {
                    div { class: "rounded-2xl bg-muted/40 border border-border/70 p-4 overflow-x-auto",
                        div { class: "text-xs font-mono text-muted-foreground mb-2",
                            "{format.label()} source ({format.mime_type()})"
                        }
                        pre { class: "text-xs sm:text-sm font-mono whitespace-pre-wrap break-words text-foreground leading-relaxed",
                            "{page.event.content}"
                        }
                    }
                },
                WikiViewMode::RawJson => rsx! {
                    div { class: "rounded-2xl bg-muted/40 border border-border/70 p-4 overflow-x-auto",
                        div { class: "text-xs font-mono text-muted-foreground mb-2",
                            "Raw Nostr Event (kind 30818)"
                        }
                        pre { class: "text-xs font-mono whitespace-pre-wrap break-words text-foreground leading-relaxed",
                            "{raw_json}"
                        }
                    }
                },
            }

            if page.article.fork_source.is_some() || page.article.defer_to.is_some() {
                div { class: "mt-8 pt-5 border-t border-border/70 space-y-2",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Lineage"
                    }
                    ul { class: "space-y-1.5 text-sm",
                        if let Some(ref fork) = page.article.fork_source {
                            li { class: "flex items-center gap-2 text-muted-foreground flex-wrap",
                                Repeat2Icon { class: "w-4 h-4 shrink-0".to_string() }
                                span { "Forked from:" }
                                {render_coordinate_link(fork)}
                            }
                        }
                        if let Some(ref defer) = page.article.defer_to {
                            li { class: "flex items-center gap-2 text-amber-700 dark:text-amber-300 flex-wrap",
                                ArrowLeftIcon { class: "w-4 h-4 rotate-180 shrink-0".to_string() }
                                span { "Defers to:" }
                                {render_coordinate_link(defer)}
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_coordinate_link(coord: &str) -> Element {
    let parts: Vec<&str> = coord.splitn(3, ':').collect();
    if parts.len() == 3
        && let Ok(pk) = nostr::key::PublicKey::from_hex(parts[1])
        && let Ok(npub) = pk.to_bech32()
    {
        let slug = parts[2].to_string();
        return rsx! {
            Link {
                to: Route::WikiDetail {
                    npub,
                    identifier: slug.clone(),
                },
                class: "font-mono text-xs text-primary hover:underline",
                "{slug}"
            }
        };
    }
    let fallback = coord.splitn(3, ':').nth(2).unwrap_or(coord);
    rsx! {
        span { class: "font-mono text-xs text-foreground", "{fallback}" }
    }
}

/// Wiki page outline (table of contents) backed by `ArticleTocList` + `scroll_to_heading_id`
/// so Djot, AsciiDoc, and Markdown headings all scroll reliably across `user-content-` IDs.
#[component]
pub fn WikiOutline(
    #[props(default)] headings: Vec<ArticleHeading>,
    #[props(default)] active_heading: Option<String>,
    #[props(default = String::new())] class: String,
) -> Element {
    if headings.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "wiki-outline {class}",
            h4 { class: "text-[11px] font-semibold text-muted-foreground uppercase tracking-wider mb-2.5",
                "On this page"
            }
            ArticleTocList {
                headings,
                active_heading,
            }
        }
    }
}

/// Wikilinks found in the page (routes to `/wiki/:slug?prefer=<author_npub>`).
#[component]
pub fn WikiForwardLinks(
    links: Vec<String>,
    #[props(default = None)] author_npub: Option<String>,
    #[props(default = String::new())] class: String,
) -> Element {
    if links.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "wiki-forward-links {class}",
            h4 { class: "text-xs font-semibold text-muted-foreground uppercase tracking-wider mb-3",
                "Links to ({links.len()})"
            }
            div { class: "flex flex-wrap gap-2",
                for link in links.iter() {
                    Link {
                        key: "{link}",
                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-medium bg-muted/70 text-foreground rounded-full hover:bg-accent hover:text-primary transition-colors",
                        to: Route::WikiSlug {
                            slug: link.clone(),
                            prefer: author_npub.clone(),
                        },
                        ExternalLinkIcon { class: "w-3 h-3 text-muted-foreground".to_string() }
                        "{link}"
                    }
                }
            }
        }
    }
}

/// Empty wiki page placeholder.
#[component]
pub fn WikiPageNotFound(
    identifier: String,
    #[props(default = false)] can_create: bool,
    #[props(default = None)] on_create: Option<EventHandler<String>>,
) -> Element {
    rsx! {
        div { class: "flex flex-col items-center justify-center py-16 px-4 text-center space-y-4",
            div { class: "nb-orb-surface w-14 h-14 rounded-2xl flex items-center justify-center text-muted-foreground",
                AlertTriangleIcon { class: "w-7 h-7".to_string() }
            }
            div { class: "space-y-1 max-w-md",
                h2 { class: "text-lg font-semibold text-foreground", "Wiki Page Not Found" }
                p { class: "text-sm text-muted-foreground",
                    "No wiki article was found for \""
                    span { class: "font-mono text-foreground", "{identifier}" }
                    "\" yet."
                }
            }
            if can_create {
                if let Some(handler) = on_create {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-full text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| handler.call(identifier.clone()),
                        "Create \"{identifier}\""
                    }
                }
            }
        }
    }
}

/// Loading skeleton for wiki page.
#[component]
pub fn WikiPageSkeleton() -> Element {
    rsx! {
        article { class: "wiki-page animate-pulse space-y-4",
            header { class: "pb-5 border-b border-border/60 space-y-2.5",
                div { class: "flex gap-2",
                    div { class: "h-5 w-24 bg-muted rounded-full" }
                    div { class: "h-5 w-14 bg-muted rounded-full" }
                }
                div { class: "h-8 bg-muted rounded-lg w-2/3" }
                div { class: "h-4 bg-muted rounded w-1/2" }
            }
            div { class: "space-y-3 pt-2",
                for i in 0..8 {
                    div { key: "wpsk-{i}", class: "h-4 bg-muted rounded w-full" }
                }
                div { class: "h-4 bg-muted rounded w-3/4" }
            }
        }
    }
}
