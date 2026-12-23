//! Unified 3-Format Document Content Component (`Djot`, `AsciiDoc`, `Markdown`)
//!
//! Kept at `components/publication/asciidoc_content.rs` (sanctioned in
//! `tests/source_hygiene.rs:INNER_HTML_SANCTIONED`). Renders Djot, AsciiDoc,
//! and Markdown documents via the single-pass sanitized [`render_document`]
//! pipeline and mounts [`markdown_enhancements`] for Mermaid diagrams, copyable
//! code blocks, inline `@mention` hydration, `MediaLightbox` image clicks,
//! heading-anchor scrolling, and SPA link navigation (`nav.push`).
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;
use nostr::nips::nip19::{FromBech32, Nip19};

use crate::components::icons::{AlertTriangleIcon, SpinnerIcon};
use crate::components::markdown_enhancements::{
    enhance_markdown_dom, hydrate_inline_mentions, interaction_listener_script,
    scroll_to_heading_id, ArticleDomInteraction,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::citation_store::fetch_citations_by_identifiers;
use crate::stores::media::{open_lightbox, LightboxImage};
use crate::stores::profiles;
use crate::utils::asciidoc::{
    content_has_citations, content_to_plain_text, extract_citation_identifiers,
    render_content_auto_with_options, render_document, ContentFormat, DocumentRenderOptions,
};
use crate::utils::markdown::{ArticleHeading, ArticleHighlightSpan};
use crate::utils::nip54::extract_wikilinks;
use crate::utils::nips_registry::registry::SpecType;
use crate::utils::nips_registry::spec_links::rewrite_spec_link_html;
use crate::utils::nkbip03::ResolvedCitation;

static ADOC_CONTENT_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Citation metadata exposed to parent components
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CitationMetadata {
    /// Total number of citations in the content
    pub count: usize,
    /// Whether the content has any citations
    pub has_citations: bool,
    /// List of citation identifiers found
    pub identifiers: Vec<String>,
}

fn pubkey_hex_from_nostr_uri(uri: &str) -> Option<String> {
    let stripped = uri
        .strip_prefix("nostr:")
        .or_else(|| uri.strip_prefix("NOSTR:"))
        .or_else(|| uri.strip_prefix("Nostr:"))
        .unwrap_or(uri);
    match Nip19::from_bech32(stripped).ok()? {
        Nip19::Pubkey(pk) => Some(pk.to_hex()),
        Nip19::Profile(p) => Some(p.public_key.to_hex()),
        _ => None,
    }
}

/// Unified Djot / AsciiDoc / Markdown content renderer component.
#[component]
pub fn AsciiDocContent(
    /// The source content to render (Djot, AsciiDoc, or Markdown)
    content: String,
    /// Optional explicit format override (otherwise smart 3-way detected)
    #[props(default = None)]
    format: Option<ContentFormat>,
    /// Optional Nostr event kind hint (`30818`, `30041`, `30817`, etc.)
    #[props(default = None)]
    event_kind: Option<u16>,
    /// Optional NKBIP-06 `m` MIME tag value (e.g. `"text/vnd.djot"`, `"text/asciidoc"`)
    #[props(default = None)]
    mime_type: Option<String>,
    /// Optional event `created_at` unix seconds (used for NIP-54 era tie-breaking)
    #[props(default = None)]
    created_at: Option<u64>,
    /// Optional spec family for cross-spec link rewriting (used on `/nips/:id`)
    #[props(default = None)]
    spec_source: Option<SpecType>,
    /// Optional document title tag (strips duplicate leading heading)
    #[props(default = None)]
    title: Option<String>,
    /// Enable wikilink parsing and rendering
    #[props(default = true)]
    enable_wikilinks: bool,
    /// Enable `book::` macro parsing
    #[props(default = false)]
    enable_book_links: bool,
    /// Enable NKBIP-03 citation support
    #[props(default = true)]
    enable_citations: bool,
    /// Optional NIP-84 highlights to render inline inside prose
    #[props(default)]
    highlights: Vec<ArticleHighlightSpan>,
    /// Custom CSS classes applied to the prose container
    #[props(default = String::new())]
    class: String,
    /// Optional additional prose classes (`nb-font-editorial`, `nb-dropcap`, etc.)
    #[props(default = None)]
    prose_class: Option<String>,
    /// Optional inline CSS variables (`--article-size: ...; --article-leading: ...`)
    #[props(default = None)]
    prose_style: Option<String>,
    /// Optional explicit DOM ID for selection/scroll-spy anchors
    #[props(default = None)]
    container_id: Option<String>,
    /// Callback when citation metadata is available
    #[props(default = None)]
    on_citations_loaded: Option<EventHandler<CitationMetadata>>,
    /// Callback invoked whenever the parsed heading list updates (for Table of Contents)
    #[props(default = None)]
    on_headings_ready: Option<EventHandler<Vec<ArticleHeading>>>,
    /// Callback invoked when the reader clicks an inline `<mark data-hl-id>` highlight
    #[props(default = None)]
    on_highlight_click: Option<EventHandler<String>>,
    /// Preferred author npub for `?prefer=<npub>` wikilink tie-breaking
    #[props(default = None)]
    author_npub: Option<String>,
    /// Optional author pubkey hex for Blossom failover inside image lightbox
    #[props(default = None)]
    author_pubkey: Option<String>,
) -> Element {
    let nav = use_navigator();
    let root_id = use_hook(|| {
        container_id.clone().unwrap_or_else(|| {
            format!(
                "nb-adoc-content-{}",
                ADOC_CONTENT_ID_SEQ.fetch_add(1, Ordering::Relaxed)
            )
        })
    });

    let mut resolved_citations: Signal<HashMap<String, ResolvedCitation>> =
        use_signal(HashMap::new);
    let mut citations_loading = use_signal(|| false);
    let mut citations_error = use_signal(|| false);
    let fetch_generation = use_stale_guard();
    let mut last_notified_metadata: Signal<Option<CitationMetadata>> = use_signal(|| None);

    let content_for_effect = content.clone();
    use_effect(use_reactive!(|(content_for_effect, enable_citations)| {
        let current_generation = fetch_generation.bump();
        if !enable_citations
            || content_for_effect.is_empty()
            || !content_has_citations(&content_for_effect)
        {
            citations_loading.set(false);
            citations_error.set(false);
            resolved_citations.set(HashMap::new());
            return;
        }
        let unique_identifiers: Vec<String> = extract_citation_identifiers(&content_for_effect)
            .into_iter()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if unique_identifiers.is_empty() {
            citations_loading.set(false);
            citations_error.set(false);
            resolved_citations.set(HashMap::new());
            return;
        }
        citations_loading.set(true);
        citations_error.set(false);
        spawn(async move {
            let result = fetch_citations_by_identifiers(&unique_identifiers).await;
            if fetch_generation.current() != current_generation {
                return;
            }
            match result {
                Ok(cached) => {
                    let resolved: HashMap<String, ResolvedCitation> = cached
                        .into_iter()
                        .map(|(id, cached_cit)| {
                            let resolved =
                                ResolvedCitation::from_citation(id.clone(), &cached_cit.citation);
                            (id, resolved)
                        })
                        .collect();
                    resolved_citations.set(resolved);
                    citations_error.set(false);
                }
                Err(e) => {
                    crate::utils::log_fetch_error("citations for document", e);
                    resolved_citations.set(HashMap::new());
                    citations_error.set(true);
                }
            }
            citations_loading.set(false);
        });
    }));

    // Memoize document rendering so unrelated parent state never re-runs the parser + ammonia.
    let rendered = use_memo(use_reactive!(
        |(
            content,
            format,
            event_kind,
            mime_type,
            created_at,
            spec_source,
            title,
            enable_wikilinks,
            enable_book_links,
            enable_citations,
            highlights,
            author_npub,
        )| {
            let resolved_map = resolved_citations.read();
            let mut doc = render_document(
                &content,
                &DocumentRenderOptions {
                    format,
                    event_kind,
                    mime_type: mime_type.as_deref(),
                    created_at,
                    title: title.as_deref(),
                    enable_wikilinks,
                    enable_book_links,
                    enable_citations,
                    resolved_citations: enable_citations.then_some(&*resolved_map),
                    preferred_author_npub: author_npub.as_deref(),
                    highlights: &highlights,
                    allow_images: true,
                },
            );
            if let Some(source) = spec_source {
                doc.article.html = rewrite_spec_link_html(&doc.article.html, source);
            }
            doc
        }
    ));

    // Notify parent of extracted headings (for Table of Contents).
    let headings_cb = on_headings_ready;
    use_effect(move || {
        let headings = rendered.read().article.headings.clone();
        if let Some(cb) = headings_cb {
            cb.call(headings);
        }
    });

    // Notify parent of citation metadata.
    use_effect(move || {
        let doc = rendered.read();
        let metadata = if enable_citations {
            Some(CitationMetadata {
                count: doc.citations.len(),
                has_citations: doc.has_citations,
                identifiers: doc.citation_identifiers.clone(),
            })
        } else {
            None
        };
        if let (Some(handler), Some(meta)) = (&on_citations_loaded, &metadata) {
            if last_notified_metadata.peek().as_ref() != Some(meta) {
                last_notified_metadata.set(Some(meta.clone()));
                handler.call(meta.clone());
            }
        } else if metadata.is_none() {
            last_notified_metadata.set(None);
        }
    });

    // Hydrate inline `nostr:` profile mentions reactively.
    let root_id_mentions = root_id.clone();
    use_effect(move || {
        let uris = rendered.read().article.inline_uris.clone();
        if uris.is_empty() {
            return;
        }
        let mut resolved_labels: Vec<(String, String)> = Vec::new();
        for uri in uris {
            if let Some(pk_hex) = pubkey_hex_from_nostr_uri(&uri) {
                if let Some(profile) = profiles::get_cached_profile_tracked(&pk_hex) {
                    let best_name = profile
                        .display_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            profile
                                .name
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        });
                    if let Some(name) = best_name {
                        resolved_labels.push((uri, format!("@{name}")));
                    }
                } else {
                    profiles::queue_profile_request(pk_hex);
                }
            }
        }
        if !resolved_labels.is_empty() {
            let rid = root_id_mentions.clone();
            spawn(async move {
                crate::platform::timer::sleep_ms(30).await;
                hydrate_inline_mentions(&rid, &resolved_labels);
            });
        }
    });

    // Enhance rendered DOM (Mermaid diagrams + copyable code blocks).
    let root_id_enhance = root_id.clone();
    use_effect(move || {
        let _html_len = rendered.read().article.html.len();
        let rid = root_id_enhance.clone();
        spawn(async move {
            crate::platform::timer::sleep_ms(60).await;
            enhance_markdown_dom(&rid);
        });
    });

    // Delegated click handler: MediaLightbox, inline highlights, heading anchors, and SPA links.
    let root_id_clicks = root_id.clone();
    let author_pk_clicks = author_pubkey.clone();
    let hl_click_cb = on_highlight_click;
    use_effect(move || {
        let _html_len = rendered.read().article.html.len();
        let rid = root_id_clicks.clone();
        let author_pk = author_pk_clicks.clone();
        spawn(async move {
            crate::platform::timer::sleep_ms(40).await;
            let mut eval = document::eval(&interaction_listener_script(&rid));
            while let Ok(interaction) = eval.recv::<ArticleDomInteraction>().await {
                match interaction {
                    ArticleDomInteraction::ImageClick(idx) => {
                        let imgs: Vec<LightboxImage> = rendered
                            .peek()
                            .article
                            .images
                            .iter()
                            .map(|img| {
                                let mut lb = LightboxImage::simple(
                                    img.src.clone(),
                                    img.title
                                        .clone()
                                        .or_else(|| (!img.alt.is_empty()).then(|| img.alt.clone())),
                                );
                                lb.author_pubkey = author_pk.clone();
                                lb
                            })
                            .collect();
                        if !imgs.is_empty() {
                            open_lightbox(imgs, idx);
                        }
                    }
                    ArticleDomInteraction::HighlightClick(hl_id) => {
                        if let Some(cb) = hl_click_cb {
                            cb.call(hl_id);
                        }
                    }
                    ArticleDomInteraction::HeadingAnchor(heading_id) => {
                        scroll_to_heading_id(&heading_id);
                    }
                    ArticleDomInteraction::InternalLink(href) => {
                        let _ = nav.push(href);
                    }
                }
            }
        });
    });

    let doc = rendered.read();
    let extra_prose = prose_class.as_deref().unwrap_or("nb-font-editorial");
    let combined_prose_class =
        format!("asciidoc-content nb-article-prose {extra_prose} {class}");
    let style_attr = prose_style.clone().unwrap_or_default();

    rsx! {
        div { id: "{root_id}",
            div {
                class: "{combined_prose_class}",
                style: "{style_attr}",
                dangerous_inner_html: "{doc.article.html}",
            }
            if *citations_loading.read() {
                div {
                    class: "text-xs text-muted-foreground mt-3 flex items-center gap-1.5",
                    role: "status",
                    aria_live: "polite",
                    SpinnerIcon { class: "w-3.5 h-3.5 animate-spin text-primary".to_string() }
                    span { "Loading citations…" }
                }
            }
            if *citations_error.read() {
                div {
                    class: "text-xs text-muted-foreground mt-3 flex items-center gap-1.5",
                    role: "alert",
                    AlertTriangleIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                    span { "Some citations could not be loaded from relays" }
                }
            }
            if !doc.footnotes_html.is_empty() {
                div {
                    class: "citation-footnotes-container",
                    dangerous_inner_html: "{doc.footnotes_html}",
                }
            }
            if !doc.endnotes_html.is_empty() {
                div {
                    class: "citation-endnotes-container mt-8 pt-4 border-t border-border",
                    dangerous_inner_html: "{doc.endnotes_html}",
                }
            }
        }
    }
}

/// Compact AsciiDoc/Djot/Markdown content renderer with collapsing support
#[allow(dead_code)]
#[component]
pub fn AsciiDocContentCollapsible(
    content: String,
    #[props(default = true)]
    enable_wikilinks: bool,
    #[props(default = 24.0)]
    max_height: f64,
    #[props(default = String::new())]
    class: String,
) -> Element {
    let mut is_expanded = use_signal(|| false);
    let is_long_content = content.chars().count() > 800;
    let rendered = render_content_auto_with_options(&content, enable_wikilinks);
    if is_long_content {
        rsx! {
            div { class: "relative {class}",
                div {
                    class: "asciidoc-content nb-article-prose nb-font-editorial overflow-hidden",
                    style: if *is_expanded.read() { String::new() } else { format!("max-height: {}rem;", max_height) },
                    dangerous_inner_html: "{rendered}",
                }
                if !*is_expanded.read() {
                    div { class: "absolute bottom-0 left-0 right-0 h-12 bg-gradient-to-t from-background via-background/95 to-transparent flex items-end justify-center pb-1",
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-sm font-medium text-primary border border-border rounded-full bg-background hover:bg-accent transition-colors",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                is_expanded.set(true);
                            },
                            "Show More"
                        }
                    }
                }
            }
        }
    } else {
        rsx! {
            div {
                class: "asciidoc-content nb-article-prose nb-font-editorial {class}",
                dangerous_inner_html: "{rendered}",
            }
        }
    }
}

/// Preview component for content (summary/excerpt view)
#[allow(dead_code)]
#[component]
pub fn AsciiDocPreview(
    content: String,
    #[props(default = 200)]
    max_chars: usize,
    #[props(default = String::new())]
    class: String,
) -> Element {
    let plain = content_to_plain_text(&content);
    let preview = if plain.chars().count() > max_chars {
        let truncated: String = plain.chars().take(max_chars).collect();
        format!("{}…", truncated.trim_end())
    } else {
        plain
    };
    rsx! {
        p { class: "text-muted-foreground text-sm line-clamp-3 {class}", "{preview}" }
    }
}

/// Extract wikilinks from content for display as topic pills
#[component]
pub fn WikilinksList(
    content: String,
    #[props(default = String::new())]
    class: String,
    #[props(default = None)]
    author_npub: Option<String>,
) -> Element {
    let links = extract_wikilinks(&content);
    let djot_targets = crate::utils::parsing::djot::extract_djot_wikilink_targets(&content);
    if links.is_empty() && djot_targets.is_empty() {
        return rsx! {};
    }
    let mut items: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for link in links {
        if seen.insert(link.target.clone()) {
            let display = link.display_text().to_string();
            items.push((link.target, display));
        }
    }
    for target in djot_targets {
        if seen.insert(target.clone()) {
            items.push((target.clone(), target));
        }
    }
    rsx! {
        div { class: "flex flex-wrap gap-2 {class}",
            for (idx, (target, display_text)) in items.into_iter().enumerate() {
                Link {
                    key: "{target}-{idx}",
                    class: "inline-flex items-center px-2.5 py-1 text-xs bg-accent rounded-full hover:bg-accent/80 transition-colors",
                    to: Route::WikiSlug {
                        slug: target,
                        prefer: author_npub.clone(),
                    },
                    "{display_text}"
                }
            }
        }
    }
}
