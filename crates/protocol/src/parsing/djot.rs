//! Djot rendering pipeline for NIP-54 Wiki articles (powered by `jotdown`).
//!
//! Implements the two NIP-54 Djot extensions natively on the pull-parser event stream:
//! 1. **Unresolved reference links as wikilinks**: `[cryptocurrency][]` and
//!    `[lightning network][Lightning Network]` emit `SpanLinkType::Unresolved`, which
//!    we transform into `<a href="/wiki/<slug>" class="wikilink" data-target="<slug>">`
//!    (using NIP-54 `normalize_wiki_dtag` and optional `?prefer=<npub>`).
//! 2. **NIP-21 `nostr:` links**: `[Satoshi](nostr:npub1...)` and reference definitions
//!    `[Satoshi]: nostr:npub1...` rewrite to safe in-app `/<bech32>` paths with
//!    `data-nostr-uri="nostr:<bech32>"` for live profile hydration.
//!
//! Also resolves legacy `[[wikilink]]`, `[[book::...]]`, `[[citation::...]]`, and inline
//! `nostr:` mentions inside running prose outside code blocks/spans, extracts Table of
//! Contents headings (`Vec<ArticleHeading>`) and images (`Vec<ArticleImage>`), applies
//! optional NIP-84 highlights, and sanitizes strictly once via `ammonia`.
use crate::sort::CompactSortExt;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

use jotdown::{
    AttributeKind, Attributes, Container, Event, LinkType, Parser, SpanLinkType, html,
};
use regex::Regex;

use crate::article_meta::strip_leading_matching_title;
use crate::nips::nip54::{normalize_wiki_dtag, split_wikilinks_segments, wiki_href};
use crate::nkbips::nkbip03::{ResolvedCitation, has_citations, split_citations_segments};
use crate::nkbips::nkbip08::split_book_wikilinks_segments;
use crate::parsing::markdown::{
    ArticleHeading, ArticleHighlightSpan, ArticleImage, RenderedArticle,
    apply_highlights_to_plain_text, escape_html_text, format_inline_nostr_label,
    is_safe_highlight_id, normalize_nostr_entity, sanitize_code_lang, sanitize_html_with_options,
    slugify_heading,
};
use crate::validation::is_valid_http_url;

static DJOT_NOSTR_INLINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(nostr:(?:npub1|nprofile1|note1|nevent1|naddr1)[a-zA-Z0-9]+|\b(?:npub1|nprofile1|note1|nevent1|naddr1)[a-zA-Z0-9]{16,})",
    )
    .expect("djot nostr inline regex")
});

/// Options controlling structured Djot document rendering.
#[derive(Clone, Debug)]
pub struct DjotRenderOptions<'a> {
    /// Optional title tag; strips a duplicate leading `# Title` when matching.
    pub title: Option<&'a str>,
    /// Optional NIP-84 highlights to wrap in `<mark>` spans inside prose text.
    pub highlights: &'a [ArticleHighlightSpan],
    /// Whether `<img>` elements are permitted in sanitized output.
    pub allow_images: bool,
    /// Enable NIP-54 wikilink resolution (`[term][]` + legacy `[[term]]`).
    pub enable_wikilinks: bool,
    /// Enable NKBIP-08 `book::` macro rendering.
    pub enable_book_links: bool,
    /// Optional author npub for `?prefer=<npub>` wikilink tie-breaking.
    pub preferred_author_npub: Option<&'a str>,
    /// Optional pre-resolved NKBIP-03 citation map.
    pub resolved_citations: Option<&'a HashMap<String, ResolvedCitation>>,
}

impl Default for DjotRenderOptions<'_> {
    fn default() -> Self {
        Self {
            title: None,
            highlights: &[],
            allow_images: true,
            enable_wikilinks: true,
            enable_book_links: true,
            preferred_author_npub: None,
            resolved_citations: None,
        }
    }
}

/// Extract NIP-54 Djot unresolved-reference wikilink targets from a Djot document
/// (in addition to legacy `[[...]]` links handled by `nip54::extract_wikilinks`).
pub fn extract_djot_wikilink_targets(source: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for event in Parser::new(source) {
        if let Event::Start(Container::Link(dst, LinkType::Span(SpanLinkType::Unresolved)), _) =
            event
        {
            let slug = normalize_wiki_dtag(&dst);
            if !slug.is_empty() && seen.insert(slug.clone()) {
                targets.push(slug);
            }
        }
    }
    targets
}

/// Extract prose-only text from a Djot document with fenced code blocks, inline
/// verbatim spans, raw HTML, math, images, and links stripped so citation scanning
/// never leaks code examples into footnotes/endnotes.
pub fn djot_prose_for_citation_scan(source: &str) -> String {
    let raw_events = coalesce_str_events(Parser::new(source));
    let mut out = String::with_capacity(source.len());
    let mut skip_depth = 0usize;
    for ev in raw_events {
        match ev {
            Event::Start(
                Container::CodeBlock { .. }
                | Container::Verbatim
                | Container::RawBlock { .. }
                | Container::RawInline { .. }
                | Container::Math { .. }
                | Container::Image(..)
                | Container::Link(..),
                _,
            ) => {
                skip_depth += 1;
            }
            Event::End(
                Container::CodeBlock { .. }
                | Container::Verbatim
                | Container::RawBlock { .. }
                | Container::RawInline { .. }
                | Container::Math { .. }
                | Container::Image(..)
                | Container::Link(..),
            ) => {
                skip_depth = skip_depth.saturating_sub(1);
                out.push(' ');
            }
            Event::Str(text) if skip_depth == 0 => {
                out.push_str(&text);
            }
            Event::Softbreak | Event::Hardbreak | Event::Blankline if skip_depth == 0 => {
                out.push('\n');
            }
            _ => {}
        }
    }
    out
}

/// Render LaTeX to phrasing-content-safe MathML HTML (`<span>`) so display math
/// emitted inside `<p>` paragraphs never injects a `<div>` that prematurely closes `<p>`.
fn render_djot_mathml_html(tex: &str, display: bool) -> String {
    let ast = crate::parsing::latex::parse_latex_to_mathml(tex, display);
    let mathml = crate::parsing::latex::serialize_mathml_node(&ast);
    if display {
        format!(r#"<span class="nb-math-block">{mathml}</span>"#)
    } else {
        format!(r#"<span class="nb-math-inline">{mathml}</span>"#)
    }
}

/// Extract plain text from a Djot document for cards, previews, and search snippets.
pub fn djot_to_plain_text(source: &str) -> String {
    let mut out = String::new();
    let mut in_code_block = false;
    for event in Parser::new(source) {
        match event {
            Event::Start(Container::CodeBlock { .. }, _) => in_code_block = true,
            Event::End(Container::CodeBlock { .. }) => {
                in_code_block = false;
                out.push(' ');
            }
            Event::Str(text) if !in_code_block => out.push_str(&text),
            Event::Softbreak | Event::Hardbreak | Event::Blankline if !in_code_block => {
                out.push(' ');
            }
            Event::NonBreakingSpace if !in_code_block => out.push(' '),
            Event::LeftSingleQuote | Event::RightSingleQuote => out.push('\''),
            Event::LeftDoubleQuote | Event::RightDoubleQuote => out.push('"'),
            Event::Ellipsis => out.push('…'),
            Event::EnDash => out.push('–'),
            Event::EmDash => out.push('—'),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Merge adjacent `Event::Str` chunks emitted by `jotdown` across punctuation
/// boundaries in O(N) amortized time using a single reusable `String` buffer so
/// `[[book::...]]`, `[[citation::...]]`, `[[wikilink]]`, and NIP-84 highlight
/// quotes match reliably (`W2-P1-24`).
fn coalesce_str_events<'s>(iter: impl Iterator<Item = Event<'s>>) -> Vec<Event<'s>> {
    let mut merged: Vec<Event<'s>> = Vec::new();
    let mut pending_single: Option<Cow<'s, str>> = None;
    let mut pending_buf = String::new();

    let flush = |merged: &mut Vec<Event<'s>>,
                 pending_single: &mut Option<Cow<'s, str>>,
                 pending_buf: &mut String| {
        if !pending_buf.is_empty() {
            merged.push(Event::Str(Cow::Owned(std::mem::take(pending_buf))));
        } else if let Some(single) = pending_single.take() {
            merged.push(Event::Str(single));
        }
    };

    for ev in iter {
        // Djot parses `:word:` (such as `:bible:` in `book::bible:genesis` or `:end:` in
        // `citation::end::nevent1...`) as `Event::Symbol`. Since HTML rendering outputs
        // `:{sym}:` verbatim anyway, folding it back into `Event::Str` keeps NKBIP macros intact.
        match ev {
            Event::Str(next) => {
                if !pending_buf.is_empty() {
                    pending_buf.push_str(&next);
                } else if let Some(prev) = pending_single.take() {
                    pending_buf.reserve(prev.len() + next.len());
                    pending_buf.push_str(&prev);
                    pending_buf.push_str(&next);
                } else {
                    pending_single = Some(next);
                }
            }
            Event::Symbol(sym) => {
                if !pending_buf.is_empty() {
                    pending_buf.push(':');
                    pending_buf.push_str(&sym);
                    pending_buf.push(':');
                } else if let Some(prev) = pending_single.take() {
                    pending_buf.reserve(prev.len() + sym.len() + 2);
                    pending_buf.push_str(&prev);
                    pending_buf.push(':');
                    pending_buf.push_str(&sym);
                    pending_buf.push(':');
                } else {
                    pending_buf.reserve(sym.len() + 2);
                    pending_buf.push(':');
                    pending_buf.push_str(&sym);
                    pending_buf.push(':');
                }
            }
            other => {
                flush(&mut merged, &mut pending_single, &mut pending_buf);
                merged.push(other);
            }
        }
    }
    flush(&mut merged, &mut pending_single, &mut pending_buf);
    merged
}

/// Render a Djot document into the unified `RenderedArticle` contract.
///
/// Security invariant: `ammonia` sanitization is ALWAYS the strictly final step.
pub fn render_djot_document(source: &str, opts: &DjotRenderOptions<'_>) -> RenderedArticle {
    let trimmed_source = match opts.title {
        Some(title) => strip_leading_matching_title(source, title),
        None => source,
    };

    let raw_events: Vec<Event<'_>> = coalesce_str_events(Parser::new(trimmed_source));

    let mut sorted_highlights: Vec<&ArticleHighlightSpan> = opts
        .highlights
        .iter()
        .filter(|h| h.quote.trim().len() >= 4 && is_safe_highlight_id(&h.id))
        .collect();
    sorted_highlights.sort_compact_by_key(|h| std::cmp::Reverse(h.quote.len()));

    let mut headings: Vec<ArticleHeading> = Vec::new();
    let mut slug_counts: HashMap<String, usize> = HashMap::new();
    let mut images: Vec<ArticleImage> = Vec::new();
    let mut inline_uris: Vec<String> = Vec::new();
    let mut seen_inline_uris: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut word_count: usize = 0;

    let mut out: Vec<Event<'_>> = Vec::with_capacity(raw_events.len() + 32);
    let mut link_depth: usize = 0;
    let mut code_depth: usize = 0;
    let mut image_depth: usize = 0;
    let mut skipped_image_depth: usize = 0;
    let mut pending_heading: Option<(u16, String)> = None;
    let mut footnote_counter: usize = 0;
    let mut endnote_counter: usize = 0;
    let mut i = 0usize;

    while i < raw_events.len() {
        if skipped_image_depth > 0 {
            match &raw_events[i] {
                Event::Start(Container::Image(..), _) => {
                    image_depth += 1;
                    skipped_image_depth += 1;
                }
                Event::End(Container::Image(..)) => {
                    image_depth = image_depth.saturating_sub(1);
                    skipped_image_depth -= 1;
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        match &raw_events[i] {
            // Strip jotdown's auto-generated outer `<section id="...">` wrapper so the
            // heading element itself owns the deduplicated `id="user-content-<slug>"`
            // expected by `ArticleTocList` and `scroll_tracker_script`.
            Event::Start(Container::Section { .. }, _) | Event::End(Container::Section { .. }) => {
                i += 1;
                continue;
            }

            // Headings: collect plain text for TOC slug, then let inner events flow through
            // the main loop so links/wikilinks/code inside headings keep depths balanced!
            Event::Start(Container::Heading { level, .. }, attrs) => {
                let lvl = (*level).clamp(1, 6) as u8;
                let mut end_idx = i + 1;
                let mut heading_text = String::new();
                while end_idx < raw_events.len() {
                    match &raw_events[end_idx] {
                        Event::End(Container::Heading { .. }) => break,
                        Event::Str(t) => heading_text.push_str(t),
                        Event::Softbreak | Event::Hardbreak | Event::NonBreakingSpace => {
                            heading_text.push(' ');
                        }
                        _ => {}
                    }
                    end_idx += 1;
                }
                let clean_text = heading_text.split_whitespace().collect::<Vec<_>>().join(" ");
                let base_slug = slugify_heading(&clean_text);
                let count = slug_counts.entry(base_slug.clone()).or_insert(0);
                *count += 1;
                let unique_slug = if *count == 1 {
                    base_slug
                } else {
                    format!("{base_slug}-{count}")
                };

                if lvl <= 4 && !clean_text.is_empty() {
                    headings.push(ArticleHeading {
                        level: lvl,
                        text: clean_text,
                        id: format!("user-content-{unique_slug}"),
                    });
                }

                let mut h_attrs = attrs.clone();
                // Remove any duplicate Id attr so our deduplicated slug wins.
                h_attrs.retain(|(k, _)| !matches!(k, AttributeKind::Id));
                pending_heading = Some((*level, unique_slug.clone()));
                out.push(Event::Start(
                    Container::Heading {
                        level: *level,
                        has_section: false,
                        id: Cow::from(unique_slug),
                    },
                    h_attrs,
                ));
                i += 1;
                continue;
            }
            Event::End(Container::Heading { level, .. }) => {
                let (lvl, unique_slug) = pending_heading
                    .take()
                    .unwrap_or_else(|| (*level, String::new()));
                if !unique_slug.is_empty() {
                    out.push(Event::Start(
                        Container::RawInline {
                            format: Cow::Borrowed("html"),
                        },
                        Attributes::new(),
                    ));
                    out.push(Event::Str(Cow::from(format!(
                        r##"<a href="#user-content-{unique_slug}" class="heading-anchor" aria-label="Link to section">#</a>"##
                    ))));
                    out.push(Event::End(Container::RawInline {
                        format: Cow::Borrowed("html"),
                    }));
                }
                out.push(Event::End(Container::Heading {
                    level: lvl,
                    has_section: false,
                    id: Cow::from(unique_slug),
                }));
                i += 1;
                continue;
            }

            // Code blocks: convert `mermaid` to `<div class="mermaid">` and wrap fenced code
            // in `<div class="article-code-block" data-lang="...">` for copy-button hydration.
            Event::Start(Container::CodeBlock { language }, _) => {
                let lang_clean = sanitize_code_lang(language);
                let mut end_idx = i + 1;
                let mut body = String::new();
                while end_idx < raw_events.len() {
                    match &raw_events[end_idx] {
                        Event::End(Container::CodeBlock { .. }) => break,
                        Event::Str(t) => body.push_str(t),
                        _ => {}
                    }
                    end_idx += 1;
                }
                let html_block = if lang_clean.as_deref() == Some("mermaid") {
                    format!(r#"<div class="mermaid">{}</div>"#, escape_html_text(&body))
                } else if let Some(ref lang) = lang_clean {
                    format!(
                        r#"<div class="article-code-block" data-lang="{lang}"><pre><code class="language-{lang}">{}</code></pre></div>"#,
                        escape_html_text(&body)
                    )
                } else {
                    format!(
                        r#"<div class="article-code-block"><pre><code>{}</code></pre></div>"#,
                        escape_html_text(&body)
                    )
                };
                out.push(Event::Start(
                    Container::RawBlock {
                        format: Cow::Borrowed("html"),
                    },
                    Attributes::new(),
                ));
                out.push(Event::Str(Cow::from(html_block)));
                out.push(Event::End(Container::RawBlock {
                    format: Cow::Borrowed("html"),
                }));
                i = (end_idx + 1).min(raw_events.len());
                continue;
            }

            // Inline verbatim: pass through without prose macro/entity rewriting.
            Event::Start(Container::Verbatim, _) => {
                code_depth += 1;
                out.push(raw_events[i].clone());
            }
            Event::End(Container::Verbatim) => {
                code_depth = code_depth.saturating_sub(1);
                out.push(raw_events[i].clone());
            }

            // Djot native math (`$`...`` / `$$`...``): render directly to presentation MathML
            // (sanitized strictly by `ammonia` as the final step). Inside an allowed image's
            // alt text (`image_depth > 0`), preserve plain TeX text instead of injecting raw HTML.
            Event::Start(Container::Math { display }, _) => {
                let is_display = *display;
                let mut end_idx = i + 1;
                let mut tex = String::new();
                while end_idx < raw_events.len() {
                    match &raw_events[end_idx] {
                        Event::End(Container::Math { .. }) => break,
                        Event::Str(t) => tex.push_str(t),
                        Event::Softbreak | Event::Hardbreak => tex.push('\n'),
                        Event::NonBreakingSpace => tex.push(' '),
                        _ => {}
                    }
                    end_idx += 1;
                }
                if image_depth == 0 {
                    let math_html = render_djot_mathml_html(&tex, is_display);
                    let container = Container::RawInline {
                        format: Cow::Borrowed("html"),
                    };
                    out.push(Event::Start(container.clone(), Attributes::new()));
                    out.push(Event::Str(Cow::from(math_html)));
                    out.push(Event::End(container));
                } else {
                    out.push(Event::Str(Cow::from(tex)));
                }
                i = (end_idx + 1).min(raw_events.len());
                continue;
            }

            // NIP-54 Djot unresolved reference link -> wikilink!
            Event::Start(Container::Link(dst, LinkType::Span(SpanLinkType::Unresolved)), attrs) => {
                link_depth += 1;
                if opts.enable_wikilinks {
                    let slug = normalize_wiki_dtag(dst);
                    if !slug.is_empty() {
                        let href = wiki_href(&slug, opts.preferred_author_npub);
                        let mut new_attrs = attrs.clone();
                        new_attrs.push((AttributeKind::Class, "wikilink".into()));
                        new_attrs.push((
                            AttributeKind::Pair {
                                key: Cow::Borrowed("data-target"),
                            },
                            slug.into(),
                        ));
                        out.push(Event::Start(
                            Container::Link(
                                Cow::from(href),
                                LinkType::Span(SpanLinkType::Inline),
                            ),
                            new_attrs,
                        ));
                    } else {
                        out.push(raw_events[i].clone());
                    }
                } else {
                    out.push(raw_events[i].clone());
                }
            }

            // Resolved links: rewrite NIP-21 `nostr:` to in-app `/<bech32>` and add
            // `target="_blank"` to external `http(s)://` links.
            Event::Start(Container::Link(dst, link_type), attrs) => {
                link_depth += 1;
                let dst_str = dst.as_ref();
                if let Some((uri, bech32)) = normalize_nostr_entity(dst_str)
                    && dst_str.to_ascii_lowercase().starts_with("nostr:")
                {
                    if seen_inline_uris.insert(uri.clone()) {
                        inline_uris.push(uri.clone());
                    }
                    let mut new_attrs = attrs.clone();
                    new_attrs.push((AttributeKind::Class, "nostr-inline-mention".into()));
                    new_attrs.push((
                        AttributeKind::Pair {
                            key: Cow::Borrowed("data-nostr-uri"),
                        },
                        uri.into(),
                    ));
                    out.push(Event::Start(
                        Container::Link(Cow::from(format!("/{bech32}")), *link_type),
                        new_attrs,
                    ));
                } else if dst_str.starts_with("https://") || dst_str.starts_with("http://") {
                    let mut new_attrs = attrs.clone();
                    new_attrs.push((
                        AttributeKind::Pair {
                            key: Cow::Borrowed("target"),
                        },
                        "_blank".into(),
                    ));
                    out.push(Event::Start(
                        Container::Link(dst.clone(), *link_type),
                        new_attrs,
                    ));
                } else {
                    out.push(raw_events[i].clone());
                }
            }
            Event::End(Container::Link(_, _)) => {
                link_depth = link_depth.saturating_sub(1);
                out.push(raw_events[i].clone());
            }

            // Images: honor `allow_images` and validate http(s) scheme before
            // recording in `images` or emitting `<img>` (suppressing child alt events too).
            Event::Start(Container::Image(src, link_type), attrs) => {
                image_depth += 1;
                if !opts.allow_images || !is_valid_http_url(src.as_ref()) {
                    skipped_image_depth += 1;
                    i += 1;
                    continue;
                }
                let mut end_idx = i + 1;
                let mut nested_img = 0usize;
                let mut alt_text = String::new();
                while end_idx < raw_events.len() {
                    match &raw_events[end_idx] {
                        Event::Start(Container::Image(..), _) => nested_img += 1,
                        Event::End(Container::Image(..)) => {
                            if nested_img == 0 {
                                break;
                            }
                            nested_img -= 1;
                        }
                        Event::Str(t) => alt_text.push_str(t),
                        Event::Softbreak | Event::Hardbreak => alt_text.push(' '),
                        _ => {}
                    }
                    end_idx += 1;
                }
                let img_idx = images.len();
                let title = attrs
                    .get_value("title")
                    .map(|v| v.to_string())
                    .filter(|s| !s.is_empty());
                images.push(ArticleImage {
                    src: src.to_string(),
                    alt: alt_text.trim().to_string(),
                    title,
                });
                let mut new_attrs = attrs.clone();
                new_attrs.push((
                    AttributeKind::Pair {
                        key: Cow::Borrowed("loading"),
                    },
                    "lazy".into(),
                ));
                new_attrs.push((
                    AttributeKind::Pair {
                        key: Cow::Borrowed("data-article-img"),
                    },
                    img_idx.to_string().into(),
                ));
                out.push(Event::Start(
                    Container::Image(src.clone(), *link_type),
                    new_attrs,
                ));
            }
            Event::End(Container::Image(..)) => {
                image_depth = image_depth.saturating_sub(1);
                if skipped_image_depth > 0 {
                    skipped_image_depth -= 1;
                } else {
                    out.push(raw_events[i].clone());
                }
            }

            // Tables: wrap with scrollable `.article-table-wrap`.
            Event::Start(Container::Table, _) => {
                out.push(Event::Start(
                    Container::RawBlock {
                        format: Cow::Borrowed("html"),
                    },
                    Attributes::new(),
                ));
                out.push(Event::Str(Cow::Borrowed(r#"<div class="article-table-wrap">"#)));
                out.push(Event::End(Container::RawBlock {
                    format: Cow::Borrowed("html"),
                }));
                out.push(raw_events[i].clone());
            }
            Event::End(Container::Table) => {
                out.push(raw_events[i].clone());
                out.push(Event::Start(
                    Container::RawBlock {
                        format: Cow::Borrowed("html"),
                    },
                    Attributes::new(),
                ));
                out.push(Event::Str(Cow::Borrowed("</div>")));
                out.push(Event::End(Container::RawBlock {
                    format: Cow::Borrowed("html"),
                }));
            }

            // Prose text outside code/links/images: resolve NKBIP-03 citations, NKBIP-08
            // book:: macros, legacy [[wikilinks]], inline nostr: URIs, and NIP-84 highlights.
            Event::Str(text) if code_depth == 0 && image_depth == 0 => {
                word_count += text.split_whitespace().count();
                if link_depth == 0 {
                    if let Some(inline_html) = transform_prose_text(
                        text,
                        opts,
                        &sorted_highlights,
                        &mut inline_uris,
                        &mut seen_inline_uris,
                        &mut footnote_counter,
                        &mut endnote_counter,
                    ) {
                        out.push(Event::Start(
                            Container::RawInline {
                                format: Cow::Borrowed("html"),
                            },
                            Attributes::new(),
                        ));
                        out.push(Event::Str(Cow::from(inline_html)));
                        out.push(Event::End(Container::RawInline {
                            format: Cow::Borrowed("html"),
                        }));
                    } else {
                        out.push(raw_events[i].clone());
                    }
                } else {
                    out.push(raw_events[i].clone());
                }
            }

            other => out.push(other.clone()),
        }
        i += 1;
    }

    let raw_html = html::render_to_string(out.into_iter());
    let sanitized_html = sanitize_html_with_options(&raw_html, opts.allow_images);
    let read_time_minutes = (word_count / 200).max(1);

    RenderedArticle {
        html: sanitized_html,
        headings,
        images,
        block_embeds: Vec::new(),
        inline_uris,
        word_count,
        read_time_minutes,
    }
}

/// Transform a Djot prose text slice if it contains legacy macros (`[[citation::...]]`,
/// `[[book::...]]`, `[[wikilink]]`, `link:wikilink:...`), inline `nostr:` mentions, or
/// matching NIP-84 highlight spans. Returns `None` on the common fast path (plain text).
///
/// Runs all inline macros over raw unescaped plain segments in a single segmented pass so
/// characters like `&` and `'` are never double-escaped, document-level citation counters
/// stay continuous across paragraphs, and NIP-84 highlights still apply alongside macros.
fn transform_prose_text(
    text: &str,
    opts: &DjotRenderOptions<'_>,
    highlights: &[&ArticleHighlightSpan],
    inline_uris: &mut Vec<String>,
    seen_inline_uris: &mut std::collections::HashSet<String>,
    footnote_counter: &mut usize,
    endnote_counter: &mut usize,
) -> Option<String> {
    let has_cit = opts.resolved_citations.is_some() && has_citations(text);
    let has_book = opts.enable_book_links && text.contains("book::");
    let has_legacy_wiki =
        opts.enable_wikilinks && (text.contains("[[") || text.contains("link:wikilink:"));
    let has_nostr = DJOT_NOSTR_INLINE_RE.is_match(text);
    let initial_math_spans = if text.contains('$') {
        crate::parsing::latex::extract_math_spans(text)
    } else {
        Vec::new()
    };
    let has_math = !initial_math_spans.is_empty();

    if !has_cit && !has_book && !has_legacy_wiki && !has_nostr && !has_math {
        return apply_highlights_to_plain_text(text, highlights);
    }

    let had_prior_transforms = has_cit || has_book || has_legacy_wiki || has_nostr;

    // Segments: `(is_rendered_html, slice)` — macros ONLY scan `is_rendered_html == false`
    // plain slices and emit `is_rendered_html == true` HTML fragments once.
    let mut segments: Vec<(bool, Cow<'_, str>)> = vec![(false, Cow::Borrowed(text))];

    if has_cit
        && let Some(resolved) = opts.resolved_citations
    {
        let mut next = Vec::with_capacity(segments.len() + 4);
        for (is_html, seg) in segments {
            if is_html {
                next.push((true, seg));
            } else if let Cow::Borrowed(plain) = seg {
                split_citations_segments(
                    plain,
                    resolved,
                    footnote_counter,
                    endnote_counter,
                    &mut next,
                );
            }
        }
        segments = next;
    }

    if has_book {
        let mut next = Vec::with_capacity(segments.len() + 4);
        for (is_html, seg) in segments {
            if is_html {
                next.push((true, seg));
            } else if let Cow::Borrowed(plain) = seg {
                split_book_wikilinks_segments(plain, &mut next);
            }
        }
        segments = next;
    }

    if has_legacy_wiki {
        let mut next = Vec::with_capacity(segments.len() + 4);
        for (is_html, seg) in segments {
            if is_html {
                next.push((true, seg));
            } else if let Cow::Borrowed(plain) = seg {
                split_wikilinks_segments(plain, opts.preferred_author_npub, &mut next);
            }
        }
        segments = next;
    }

    if has_nostr {
        let mut next = Vec::with_capacity(segments.len() + 4);
        for (is_html, seg) in segments {
            if is_html {
                next.push((true, seg));
            } else if let Cow::Borrowed(plain) = seg {
                split_inline_nostr_segments(plain, inline_uris, seen_inline_uris, &mut next);
            }
        }
        segments = next;
    }

    if has_math {
        let mut next = Vec::with_capacity(segments.len() + 4);
        if !had_prior_transforms {
            // Reuse `initial_math_spans` directly without scanning a second time (`W2-P1-24`).
            let mut cursor = 0usize;
            for span in initial_math_spans {
                if span.start > cursor {
                    next.push((false, Cow::Borrowed(&text[cursor..span.start])));
                }
                let rendered = render_djot_mathml_html(&span.tex, span.display);
                next.push((true, Cow::Owned(rendered)));
                cursor = span.end;
            }
            if cursor < text.len() {
                next.push((false, Cow::Borrowed(&text[cursor..])));
            }
        } else {
            for (is_html, seg) in segments {
                if is_html {
                    next.push((true, seg));
                } else {
                    let mut cursor = 0usize;
                    let spans = crate::parsing::latex::extract_math_spans(&seg);
                    if spans.is_empty() {
                        next.push((false, seg));
                    } else {
                        for span in spans {
                            if span.start > cursor {
                                next.push((
                                    false,
                                    Cow::Owned(seg[cursor..span.start].to_string()),
                                ));
                            }
                            let rendered = render_djot_mathml_html(&span.tex, span.display);
                            next.push((true, Cow::Owned(rendered)));
                            cursor = span.end;
                        }
                        if cursor < seg.len() {
                            next.push((false, Cow::Owned(seg[cursor..].to_string())));
                        }
                    }
                }
            }
        }
        segments = next;
    }

    // Escape remaining plain segments ONCE (applying NIP-84 highlights where matched).
    let mut out = String::with_capacity(text.len() + 32);
    for (is_html, seg) in segments {
        if is_html {
            out.push_str(&seg);
        } else if !highlights.is_empty()
            && let Some(hl) = apply_highlights_to_plain_text(&seg, highlights)
        {
            out.push_str(&hl);
        } else {
            out.push_str(&escape_html_text(&seg));
        }
    }
    Some(out)
}

fn split_inline_nostr_segments<'a>(
    text: &'a str,
    inline_uris: &mut Vec<String>,
    seen_inline_uris: &mut std::collections::HashSet<String>,
    out: &mut Vec<(bool, Cow<'a, str>)>,
) {
    let mut last = 0usize;
    for caps in DJOT_NOSTR_INLINE_RE.captures_iter(text) {
        let Some(m) = caps.get(0) else {
            continue;
        };
        let raw = m.as_str();
        if let Some((uri, bech32)) = normalize_nostr_entity(raw) {
            if seen_inline_uris.insert(uri.clone()) {
                inline_uris.push(uri.clone());
            }
            let label = format_inline_nostr_label(&bech32);
            if m.start() > last {
                out.push((false, Cow::Borrowed(&text[last..m.start()])));
            }
            out.push((
                true,
                Cow::Owned(format!(
                    r#"<a href="/{bech32}" class="nostr-inline-mention" data-nostr-uri="{uri}">{}</a>"#,
                    escape_html_text(&label),
                )),
            ));
            last = m.end();
        }
    }
    if last < text.len() {
        out.push((false, Cow::Borrowed(&text[last..])));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_djot_nip54_unresolved_wikilinks_and_nip21() {
        let src = concat!(
            "# Bitcoin Overview\n\n",
            "Bitcoin is a [cryptocurrency][] invented by [Satoshi Nakamoto][].\n\n",
            "See also [lightning network][Lightning Network] and [Japanese Article][日本語 記事].\n\n",
            "[Satoshi Nakamoto]: nostr:npub1satoshi000000000000000000000000000000000000000000000000\n",
        );
        let doc = render_djot_document(src, &DjotRenderOptions::default());
        assert_eq!(doc.headings.len(), 1);
        assert_eq!(doc.headings[0].text, "Bitcoin Overview");
        assert_eq!(doc.headings[0].id, "user-content-bitcoin-overview");

        assert!(doc.html.contains(r#"href="/wiki/cryptocurrency""#), "{}", doc.html);
        assert!(doc.html.contains(r#"class="wikilink""#), "{}", doc.html);
        assert!(doc.html.contains(r#"data-target="lightning-network""#), "{}", doc.html);
        assert!(doc.html.contains(r#"href="/wiki/lightning-network""#), "{}", doc.html);
        assert!(doc.html.contains("日本語-記事") || doc.html.contains("%E6%97%A5%E6%9C%AC%E8%AA%9E"), "{}", doc.html);
        assert!(
            doc.html.contains(r#"href="/npub1satoshi000000000000000000000000000000000000000000000000""#),
            "{}",
            doc.html
        );
        assert_eq!(doc.inline_uris.len(), 1);
    }

    #[test]
    fn test_djot_legacy_macros_and_footnotes_and_xss() {
        let src = concat!(
            "Compare [[NIP-54]], [[book::bible:genesis 2:4-9 | kjv]], and footnote[^1].\n\n",
            "[^1]: Footnote body.\n\n",
            "```=html\n<script>alert(1)</script>\n```\n",
        );
        let doc = render_djot_document(src, &DjotRenderOptions::default());
        assert!(doc.html.contains(r#"href="/wiki/nip-54""#), "{}", doc.html);
        assert!(doc.html.contains(r#"href="/publications/search?query="#), "{}", doc.html);
        assert!(doc.html.contains(r##"href="#user-content-fn1""##), "{}", doc.html);
        assert!(doc.html.contains(r#"id="user-content-fn1""#), "{}", doc.html);
        assert!(!doc.html.to_ascii_lowercase().contains("<script"), "{}", doc.html);
    }

    #[test]
    fn test_extract_djot_wikilink_targets() {
        let targets = extract_djot_wikilink_targets(
            "Read [NKBIP-01][] and [the network][Lightning Network] and [Known][].\n\n[Known]: https://example.com\n",
        );
        assert_eq!(targets, vec!["nkbip-01", "lightning-network"]);
    }

    #[test]
    fn test_djot_no_double_escape_continuous_citations_highlights_and_safe_images() {
        let resolved = HashMap::new();
        let hl = vec![ArticleHighlightSpan {
            id: "hl1".to_string(),
            quote: "highlighted phrase".to_string(),
            color_id: "yellow".to_string(),
        }];
        let src = concat!(
            "# About [Bitcoin][]\n\n",
            "Read [[Q&A|Q & A]] and [[citation::foot::nevent1abc1234567890]] with a highlighted phrase.\n\n",
            "Second paragraph [[citation::foot::nevent1def1234567890]] and ![evil](javascript:alert(1)) and ![ok](https://example.com/ok.png).\n",
        );
        let opts = DjotRenderOptions {
            highlights: &hl,
            resolved_citations: Some(&resolved),
            ..Default::default()
        };
        let doc = render_djot_document(src, &opts);

        // No double-escaped `&amp;amp;` in wikilink display or `amp` in slug.
        assert!(doc.html.contains(r#"data-target="qa""#), "{}", doc.html);
        assert!(!doc.html.contains("q-amp-a"), "{}", doc.html);
        assert!(doc.html.contains(">Q &amp; A</a>"), "{}", doc.html);
        assert!(!doc.html.contains("&amp;amp;"), "{}", doc.html);

        // Continuous document-level footnote counters across paragraphs (1 then 2).
        assert!(doc.html.contains("fnref1"), "{}", doc.html);
        assert!(doc.html.contains("fnref2"), "{}", doc.html);

        // Highlights still apply alongside macros.
        assert!(doc.html.contains("<mark"), "{}", doc.html);
        assert!(doc.html.contains("highlighted phrase"), "{}", doc.html);

        // Wikilink inside heading resolved cleanly.
        assert!(doc.html.contains(r#"href="/wiki/bitcoin""#), "{}", doc.html);

        // Unsafe image scheme excluded from `images` and sanitized HTML.
        assert_eq!(doc.images.len(), 1);
        assert_eq!(doc.images[0].src, "https://example.com/ok.png");
        assert!(!doc.html.contains("javascript:"), "{}", doc.html);
    }

    #[test]
    fn test_djot_rejected_image_drops_child_events_and_honors_allow_images_false() {
        let evil_src = "Before ![*evil* [link](https://phish.example)](javascript:alert(1)) After.";
        let doc = render_djot_document(evil_src, &DjotRenderOptions::default());
        assert!(doc.images.is_empty(), "rejected image must not populate images");
        assert!(doc.inline_uris.is_empty());
        assert!(!doc.html.contains("evil"), "alt text leaked: {}", doc.html);
        assert!(
            !doc.html.contains("phish.example"),
            "nested link leaked: {}",
            doc.html
        );
        assert!(doc.html.contains("Before") && doc.html.contains("After."));

        let disallowed_doc = render_djot_document(
            "Hello ![ok](https://example.com/ok.png) world",
            &DjotRenderOptions {
                allow_images: false,
                ..Default::default()
            },
        );
        assert!(
            disallowed_doc.images.is_empty(),
            "allow_images=false must leave RenderedArticle.images empty"
        );
        assert!(!disallowed_doc.html.contains("<img"), "{}", disallowed_doc.html);
        assert!(!disallowed_doc.html.contains("ok"), "{}", disallowed_doc.html);
        assert!(disallowed_doc.html.contains("Hello") && disallowed_doc.html.contains("world"));
    }

    #[test]
    fn test_djot_renders_math_containers_and_latex_dollars_safely() {
        let src = "Price is $10 and $20. Inline $`a^2 + b^2 = c^2` and standard $\\frac{1}{2}$.";
        let doc = render_djot_document(src, &DjotRenderOptions::default());
        assert!(doc.html.contains("Price is $10 and $20"), "{}", doc.html);
        assert!(doc.html.contains("<math display=\"inline\">"), "{}", doc.html);
        assert!(doc.html.contains("<msup>"), "{}", doc.html);
        assert!(doc.html.contains("<mfrac>"), "{}", doc.html);
    }

    #[test]
    fn test_djot_display_math_in_paragraph_uses_span_and_math_in_image_alt_stays_plain() {
        let src = "Before $$`x^2 + 1` and $$y^2$$ after.\n\n![Graph of $`x^2`](https://example.com/g.png)";
        let doc = render_djot_document(src, &DjotRenderOptions::default());
        assert!(
            !doc.html.contains("<div class=\"nb-math-block\">"),
            "display math inside <p> must not emit <div>: {}",
            doc.html
        );
        assert!(
            doc.html.contains("<span class=\"nb-math-block\">"),
            "display math must use phrasing <span class=\"nb-math-block\">: {}",
            doc.html
        );
        assert!(
            doc.html.contains(r#"alt="Graph of x^2""#),
            "math inside image alt must stay plain text: {}",
            doc.html
        );
    }

    #[test]
    fn test_djot_prose_for_citation_scan_strips_code_and_verbatim() {
        let src = concat!(
            "Real [[citation::foot::nevent1real1234567890]] here.\n\n",
            "Inline `[[citation::foot::nevent1inlinecode1234]]` ignored.\n\n",
            "```djot\n",
            "[[citation::end::nevent1fencedcode1234]]\n",
            "```\n",
        );
        let prose = djot_prose_for_citation_scan(src);
        assert!(prose.contains("nevent1real1234567890"), "{prose}");
        assert!(!prose.contains("nevent1inlinecode1234"), "{prose}");
        assert!(!prose.contains("nevent1fencedcode1234"), "{prose}");
    }

    #[test]
    fn w2_p1_24_djot_coalesce_str_events_scales_linearly() {
        let events = coalesce_str_events(
            (0..10_000).map(|_| Event::Str(Cow::Borrowed("!"))),
        );
        assert_eq!(events.len(), 1);
        match &events[0] {
            Event::Str(s) => assert_eq!(s.len(), 10_000),
            other => panic!("expected coalesced Str, got {other:?}"),
        }
    }
}
