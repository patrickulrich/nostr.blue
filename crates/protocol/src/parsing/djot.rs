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
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

use jotdown::{
    AttributeKind, Attributes, Container, Event, LinkType, Parser, SpanLinkType, html,
};
use regex::Regex;

use crate::article_meta::strip_leading_matching_title;
use crate::nips::nip54::{
    normalize_wiki_dtag, render_wikilinks_to_html, wiki_href,
};
use crate::nkbips::nkbip03::{
    ResolvedCitation, has_citations, render_citations_with_data,
};
use crate::nkbips::nkbip08::render_book_wikilinks;
use crate::parsing::markdown::{
    ArticleHeading, ArticleHighlightSpan, ArticleImage, RenderedArticle,
    apply_highlights_to_plain_text, escape_html_text, format_inline_nostr_label,
    is_safe_highlight_id, normalize_nostr_entity, sanitize_code_lang, sanitize_html_with_options,
    slugify_heading,
};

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
/// boundaries so `[[book::...]]`, `[[citation::...]]`, `[[wikilink]]`, and
/// NIP-84 highlight quotes match reliably.
fn coalesce_str_events<'s>(iter: impl Iterator<Item = Event<'s>>) -> Vec<Event<'s>> {
    let mut merged: Vec<Event<'s>> = Vec::new();
    for ev in iter {
        // Djot parses `:word:` (such as `:bible:` in `book::bible:genesis` or `:end:` in
        // `citation::end::nevent1...`) as `Event::Symbol`. Since HTML rendering outputs
        // `:{sym}:` verbatim anyway, folding it back into `Event::Str` keeps NKBIP macros intact.
        let normalized = match ev {
            Event::Symbol(sym) => Event::Str(Cow::Owned(format!(":{sym}:"))),
            other => other,
        };
        match (merged.last_mut(), normalized) {
            (Some(Event::Str(prev)), Event::Str(next)) => {
                let mut combined = String::with_capacity(prev.len() + next.len());
                combined.push_str(prev);
                combined.push_str(&next);
                *prev = Cow::Owned(combined);
            }
            (_, other) => merged.push(other),
        }
    }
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
    sorted_highlights.sort_by_key(|h| std::cmp::Reverse(h.quote.len()));

    let mut headings: Vec<ArticleHeading> = Vec::new();
    let mut slug_counts: HashMap<String, usize> = HashMap::new();
    let mut images: Vec<ArticleImage> = Vec::new();
    let mut inline_uris: Vec<String> = Vec::new();
    let mut word_count: usize = 0;

    let mut out: Vec<Event<'_>> = Vec::with_capacity(raw_events.len() + 32);
    let mut link_depth: usize = 0;
    let mut code_depth: usize = 0;
    let mut image_depth: usize = 0;
    let mut i = 0usize;

    while i < raw_events.len() {
        match &raw_events[i] {
            // Strip jotdown's auto-generated outer `<section id="...">` wrapper so the
            // heading element itself owns the deduplicated `id="user-content-<slug>"`
            // expected by `ArticleTocList` and `scroll_tracker_script`.
            Event::Start(Container::Section { .. }, _) | Event::End(Container::Section { .. }) => {
                i += 1;
                continue;
            }

            // Headings: collect plain text, assign deduplicated slug, record TOC entry,
            // and inject a copy/scroll heading anchor link.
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
                out.push(Event::Start(
                    Container::Heading {
                        level: *level,
                        has_section: false,
                        id: Cow::from(unique_slug.clone()),
                    },
                    h_attrs,
                ));
                // Process inner heading events verbatim (preserving inline formatting).
                for inner in &raw_events[i + 1..end_idx] {
                    if let Event::Str(t) = inner {
                        word_count += t.split_whitespace().count();
                    }
                    out.push(inner.clone());
                }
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
                out.push(Event::End(Container::Heading {
                    level: *level,
                    has_section: false,
                    id: Cow::from(unique_slug),
                }));
                i = (end_idx + 1).min(raw_events.len());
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

            // Inline verbatim / math: pass through without prose macro/entity rewriting.
            Event::Start(Container::Verbatim, _) | Event::Start(Container::Math { .. }, _) => {
                code_depth += 1;
                out.push(raw_events[i].clone());
            }
            Event::End(Container::Verbatim) | Event::End(Container::Math { .. }) => {
                code_depth = code_depth.saturating_sub(1);
                out.push(raw_events[i].clone());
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
                    if !inline_uris.contains(&uri) {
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

            // Images: record in `images` for MediaLightbox + attach `data-article-img`.
            Event::Start(Container::Image(src, link_type), attrs) => {
                image_depth += 1;
                let mut end_idx = i + 1;
                let mut alt_text = String::new();
                while end_idx < raw_events.len() {
                    match &raw_events[end_idx] {
                        Event::End(Container::Image(..)) => break,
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
                out.push(raw_events[i].clone());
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
fn transform_prose_text(
    text: &str,
    opts: &DjotRenderOptions<'_>,
    highlights: &[&ArticleHighlightSpan],
    inline_uris: &mut Vec<String>,
) -> Option<String> {
    let has_cit = opts.resolved_citations.is_some() && has_citations(text);
    let has_book = opts.enable_book_links && text.contains("book::");
    let has_legacy_wiki =
        opts.enable_wikilinks && (text.contains("[[") || text.contains("link:wikilink:"));
    let has_nostr = DJOT_NOSTR_INLINE_RE.is_match(text);

    if !has_cit && !has_book && !has_legacy_wiki && !has_nostr {
        return apply_highlights_to_plain_text(text, highlights);
    }

    // Build safe HTML fragment strictly in macro precedence order:
    // 1. Escape raw HTML chars first ONLY on untouched plain segments; because the macro
    //    helpers emit trusted HTML and escape their own labels, we run them on a copy
    //    where `<` / `>` / `&` outside macros are safe (ammonia also runs strictly last!).
    let mut s = escape_html_text(text);
    if has_cit
        && let Some(resolved) = opts.resolved_citations
    {
        s = render_citations_with_data(&s, resolved);
    }
    if has_book {
        s = render_book_wikilinks(&s);
    }
    if has_legacy_wiki {
        s = render_wikilinks_to_html(&s, opts.preferred_author_npub);
    }
    if has_nostr {
        s = replace_inline_nostr_outside_tags(&s, inline_uris);
    }
    Some(s)
}

/// Replace bare/prefixed `nostr:` mentions in text segments outside already-emitted `<...>` HTML tags.
fn replace_inline_nostr_outside_tags(html_frag: &str, inline_uris: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(html_frag.len());
    let mut rest = html_frag;
    while let Some(lt) = rest.find('<') {
        let plain = &rest[..lt];
        out.push_str(&replace_inline_nostr_plain(plain, inline_uris));
        let after_lt = &rest[lt..];
        if let Some(gt) = after_lt.find('>') {
            out.push_str(&after_lt[..=gt]);
            rest = &after_lt[gt + 1..];
        } else {
            out.push_str(after_lt);
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        out.push_str(&replace_inline_nostr_plain(rest, inline_uris));
    }
    out
}

fn replace_inline_nostr_plain(text: &str, inline_uris: &mut Vec<String>) -> String {
    DJOT_NOSTR_INLINE_RE
        .replace_all(text, |caps: &regex::Captures| {
            let raw = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            if let Some((uri, bech32)) = normalize_nostr_entity(raw) {
                if !inline_uris.contains(&uri) {
                    inline_uris.push(uri.clone());
                }
                let label = format_inline_nostr_label(&bech32);
                format!(
                    r#"<a href="/{bech32}" class="nostr-inline-mention" data-nostr-uri="{uri}">{}</a>"#,
                    escape_html_text(&label),
                )
            } else {
                raw.to_string()
            }
        })
        .into_owned()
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
}
