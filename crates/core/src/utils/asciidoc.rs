//! Unified 3-format Document Rendering Utilities (`Djot`, `AsciiDoc`, `Markdown`)
//!
//! Renders NIP-54 wiki pages, NKBIP-01 publication sections, and protocol
//! specifications into the unified [`RenderedArticle`] contract with:
//! - Smart NKBIP-06 `m`-tag & kind-aware 3-way format selection (`Djot | AsciiDoc | Markdown`)
//! - Sentinel code/literal/passthrough block protection (zero corruption inside `<pre><code>`)
//! - Strict pass ordering: sentinels -> NKBIP-03 citations -> NKBIP-08 `book::` ->
//!   NIP-54 wikilinks -> NIP-21 `nostr:` mentions -> block/inline markup -> single `ammonia` pass
//! - Unified `Vec<ArticleHeading>`, `Vec<ArticleImage>`, `inline_uris`, word count, and read time
use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use super::djot::{
    djot_prose_for_citation_scan, djot_to_plain_text, render_djot_document, DjotRenderOptions,
};
use super::markdown::{
    render_article_document, sanitize_html, ArticleHeading, ArticleHighlightSpan, ArticleImage,
    ArticleRenderOptions, RenderedArticle,
};
use crate::utils::nip54::render_wikilinks_to_html;
use crate::utils::nkbip03::{
    extract_citations, generate_endnotes_html_with_data, generate_footnotes_html_with_data,
    has_citations, render_citations_with_data, CitationReference, ResolvedCitation,
};
use crate::utils::nkbip08::render_book_wikilinks;
use crate::utils::{html_escape, slugify};

/// 2026-03-17 00:00:00 UTC — date official NIP-54 switched to Djot.
const NIP54_DJOT_EPOCH: u64 = 1_773_705_600;
/// 2024-08-31 20:59:11 UTC — pre-AsciiDoc Markdown wiki era threshold.
const NIP54_ASCIIDOC_EPOCH: u64 = 1_725_137_951;

/// Detected or explicitly selected document markup format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentFormat {
    Djot,
    AsciiDoc,
    Markdown,
}

impl ContentFormat {
    /// Standard NKBIP-06 `m` tag value for this format.
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Djot => "text/vnd.djot",
            Self::AsciiDoc => "text/asciidoc",
            Self::Markdown => "text/markdown",
        }
    }

    /// Preferred file extension for exports.
    pub const fn file_extension(self) -> &'static str {
        match self {
            Self::Djot => "dj",
            Self::AsciiDoc => "adoc",
            Self::Markdown => "md",
        }
    }

    /// Human-readable label for badges and editor toggles.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Djot => "Djot",
            Self::AsciiDoc => "AsciiDoc",
            Self::Markdown => "Markdown",
        }
    }

    /// Parse a NKBIP-06 `m` tag MIME string into a format if explicit.
    pub fn from_mime(mime: &str) -> Option<Self> {
        let lower = mime.trim().to_ascii_lowercase();
        let base = lower.split(';').next().unwrap_or("").trim();
        match base {
            "text/vnd.djot" | "text/djot" => Some(Self::Djot),
            "text/asciidoc" | "text/x-asciidoc" => Some(Self::AsciiDoc),
            "text/markdown" | "text/x-markdown" => Some(Self::Markdown),
            _ => None,
        }
    }
}

/// Smart 3-way format selector consulting NKBIP-06 `m` tag first, then kind-aware
/// defaults and syntax heuristics.
pub fn detect_content_format_for_event(
    content: &str,
    kind: Option<u16>,
    mime_m: Option<&str>,
    created_at: Option<u64>,
) -> ContentFormat {
    // 1. Explicit NKBIP-06 `m` tag always wins when specific.
    if let Some(m) = mime_m
        && let Some(fmt) = ContentFormat::from_mime(m)
    {
        return fmt;
    }

    let (asciidoc_score, djot_score, markdown_score) = score_content_syntax(content);

    match kind {
        // Kind 30041 (NKBIP-01 Publications): default AsciiDoc (never misclassify 0 == 0 tie).
        Some(30041) => {
            if markdown_score > asciidoc_score + 2 && markdown_score > djot_score {
                ContentFormat::Markdown
            } else if djot_score > asciidoc_score + 2 {
                ContentFormat::Djot
            } else {
                ContentFormat::AsciiDoc
            }
        }
        // Kind 30817 (Custom NIPs) & 30023 (NIP-23 Articles): default Markdown unless strong AsciiDoc.
        Some(30817) | Some(30023) => {
            if asciidoc_score > markdown_score && asciidoc_score >= 3 {
                ContentFormat::AsciiDoc
            } else {
                ContentFormat::Markdown
            }
        }
        // Kind 30818 (NIP-54 Wiki): AsciiDoc vs Djot vs pre-Aug-2024 Markdown.
        Some(30818) => {
            if asciidoc_score > djot_score && asciidoc_score > markdown_score {
                return ContentFormat::AsciiDoc;
            }
            if djot_score > asciidoc_score && djot_score >= markdown_score && djot_score > 0 {
                return ContentFormat::Djot;
            }
            if let Some(ts) = created_at {
                if ts >= NIP54_DJOT_EPOCH && asciidoc_score == 0 {
                    return ContentFormat::Djot;
                }
                if ts < NIP54_ASCIIDOC_EPOCH && markdown_score >= asciidoc_score {
                    return ContentFormat::Markdown;
                }
            }
            if markdown_score > asciidoc_score && markdown_score > djot_score {
                ContentFormat::Markdown
            } else if asciidoc_score > 0 {
                ContentFormat::AsciiDoc
            } else {
                ContentFormat::Djot
            }
        }
        // Generic auto-detection when kind is unspecified.
        _ => {
            if asciidoc_score > markdown_score && asciidoc_score >= djot_score {
                ContentFormat::AsciiDoc
            } else if djot_score > markdown_score && djot_score > asciidoc_score {
                ContentFormat::Djot
            } else {
                ContentFormat::Markdown
            }
        }
    }
}

/// Heuristic syntax detector for bare content strings without event metadata.
pub fn detect_content_format(content: &str) -> ContentFormat {
    detect_content_format_for_event(content, None, None, None)
}

static DJOT_REF_WIKILINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[[^\]\n]+\]\[[^\]\n]*\]").expect("djot ref wikilink regex")
});

fn score_content_syntax(content: &str) -> (i32, i32, i32) {
    let mut asciidoc = 0i32;
    let mut djot = 0i32;
    let mut markdown = 0i32;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#')
            && trimmed
                .chars()
                .nth(1)
                .is_some_and(|c| c == ' ' || c == '#')
        {
            markdown += 2;
            djot += 2;
        }
        if trimmed.starts_with('=')
            && trimmed
                .chars()
                .nth(1)
                .is_some_and(|c| c == ' ' || c == '=')
        {
            asciidoc += 4;
        }
        if trimmed == "----" || trimmed == "|===" || trimmed == "====" || trimmed == "****" {
            asciidoc += 3;
        }
        if trimmed.starts_with("[source") {
            asciidoc += 4;
        }
        if trimmed.starts_with(':')
            && trimmed.len() > 2
            && trimmed[1..].contains(':')
            && !trimmed.starts_with(": ")
        {
            asciidoc += 1;
        }
    }

    // Strong AsciiDoc signals
    if content.contains("link:wikilink:") || content.contains("image::") {
        asciidoc += 4;
    }
    if content.contains("link:http") {
        asciidoc += 3;
    }
    if content.contains("[[") && content.contains("]]") {
        asciidoc += 2;
    }
    if content.contains("NOTE:") || content.contains("TIP:") || content.contains("WARNING:") {
        asciidoc += 1;
    }

    // Strong Djot-specific signals
    if DJOT_REF_WIKILINK_RE.is_match(content) {
        djot += 4;
    }
    if content.contains("{=")
        || content.contains("{+")
        || content.contains("{-")
        || content.contains("$`")
    {
        djot += 4;
    }

    // Strong Markdown-specific signals (note: Djot uses *strong*, not **bold**)
    if content.contains("**") {
        markdown += 3;
    }
    if content.contains("](") {
        markdown += 2;
    }
    if content.contains("![") {
        markdown += 2;
    }
    if content.contains("```") {
        markdown += 2;
        djot += 1;
    }

    (asciidoc, djot, markdown)
}

/// Options for the unified 3-format [`render_document`] renderer.
#[derive(Clone, Debug)]
pub struct DocumentRenderOptions<'a> {
    /// Explicit format override; when `None`, auto-detected via `detect_content_format_for_event`.
    pub format: Option<ContentFormat>,
    /// Event kind hint (e.g. `Some(30818)`, `Some(30041)`, `Some(30817)`).
    pub event_kind: Option<u16>,
    /// Explicit NKBIP-06 `m` MIME tag value (e.g. `"text/vnd.djot"`, `"text/asciidoc"`).
    pub mime_type: Option<&'a str>,
    /// Event `created_at` unix seconds (used for NIP-54 era tie-breaking).
    pub created_at: Option<u64>,
    /// Optional document title tag (strips duplicate leading heading).
    pub title: Option<&'a str>,
    /// Enable NIP-54 wikilink resolution.
    pub enable_wikilinks: bool,
    /// Enable NKBIP-08 `book::` macro resolution.
    pub enable_book_links: bool,
    /// Enable NKBIP-03 citation extraction and rendering.
    pub enable_citations: bool,
    /// Optional pre-resolved citation map.
    pub resolved_citations: Option<&'a HashMap<String, ResolvedCitation>>,
    /// Preferred author npub for `?prefer=<npub>` wikilink tie-breaking.
    pub preferred_author_npub: Option<&'a str>,
    /// Optional NIP-84 highlights to render inline inside prose.
    pub highlights: &'a [ArticleHighlightSpan],
    /// Whether `<img>` elements are allowed in sanitized HTML.
    pub allow_images: bool,
}

impl Default for DocumentRenderOptions<'_> {
    fn default() -> Self {
        Self {
            format: None,
            event_kind: None,
            mime_type: None,
            created_at: None,
            title: None,
            enable_wikilinks: true,
            enable_book_links: false,
            enable_citations: true,
            resolved_citations: None,
            preferred_author_npub: None,
            highlights: &[],
            allow_images: true,
        }
    }
}

/// Unified render result shared across Djot, AsciiDoc, and Markdown documents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedDocument {
    pub article: RenderedArticle,
    pub format: ContentFormat,
    pub citation_identifiers: Vec<String>,
    pub citations: Vec<CitationReference>,
    pub has_citations: bool,
    pub footnotes_html: String,
    pub endnotes_html: String,
}

/// Render Djot, AsciiDoc, or Markdown into a unified, single-pass-sanitized [`RenderedDocument`].
pub fn render_document(content: &str, opts: &DocumentRenderOptions<'_>) -> RenderedDocument {
    let format = opts.format.unwrap_or_else(|| {
        detect_content_format_for_event(content, opts.event_kind, opts.mime_type, opts.created_at)
    });

    let empty_citations = HashMap::new();
    let resolved_map = opts.resolved_citations.unwrap_or(&empty_citations);
    // Strip code regions before extracting citations so code examples do not leak into footnotes/endnotes.
    let citation_scan_source: std::borrow::Cow<'_, str> = match format {
        ContentFormat::Markdown => {
            let (masked, _, _) = extract_markdown_code_regions(content);
            std::borrow::Cow::Owned(masked)
        }
        ContentFormat::AsciiDoc => {
            let mut stripped = content.replace("\r\n", "\n");
            stripped = BLOCK_COMMENT_REGEX.replace_all(&stripped, "").into_owned();
            stripped = CODE_BLOCK_REGEX.replace_all(&stripped, "").into_owned();
            stripped = BARE_LISTING_REGEX.replace_all(&stripped, "").into_owned();
            stripped = LITERAL_BLOCK_REGEX.replace_all(&stripped, "").into_owned();
            stripped = PASSTHROUGH_BLOCK_REGEX.replace_all(&stripped, "").into_owned();
            stripped = MONO_REGEX.replace_all(&stripped, "").into_owned();
            std::borrow::Cow::Owned(stripped)
        }
        ContentFormat::Djot => std::borrow::Cow::Owned(djot_prose_for_citation_scan(content)),
    };
    let has_cit = opts.enable_citations && has_citations(&citation_scan_source);
    let citation_refs = if has_cit {
        extract_citations(&citation_scan_source)
    } else {
        Vec::new()
    };
    let citation_identifiers: Vec<String> = citation_refs
        .iter()
        .map(|c| c.identifier.clone())
        .collect();

    let article = match format {
        ContentFormat::Djot => render_djot_document(
            content,
            &DjotRenderOptions {
                title: opts.title,
                highlights: opts.highlights,
                allow_images: opts.allow_images,
                enable_wikilinks: opts.enable_wikilinks,
                enable_book_links: opts.enable_book_links,
                preferred_author_npub: opts.preferred_author_npub,
                resolved_citations: opts.enable_citations.then_some(resolved_map),
            },
        ),
        ContentFormat::Markdown => {
            // Protect fenced code blocks AND inline backtick spans before running NKBIP/NIP-54 macros.
            let (protected, blocks, prefix) = extract_markdown_code_regions(content);
            let mut pre = protected;
            if has_cit {
                pre = render_citations_with_data(&pre, resolved_map);
            }
            if opts.enable_book_links {
                pre = render_book_wikilinks(&pre);
            }
            if opts.enable_wikilinks {
                pre = render_wikilinks_to_html(&pre, opts.preferred_author_npub);
            }
            let max_out = content
                .len()
                .saturating_mul(16)
                .clamp(256 * 1024, 16 * 1024 * 1024);
            let restored = restore_sentinels_linear(&pre, &prefix, &blocks, max_out);
            render_article_document(
                &restored,
                &ArticleRenderOptions {
                    title: opts.title,
                    highlights: opts.highlights,
                    allow_images: opts.allow_images,
                },
            )
        }
        ContentFormat::AsciiDoc => render_asciidoc_article(content, opts, resolved_map, has_cit),
    };

    let (footnotes_html, endnotes_html) = if has_cit {
        (
            sanitize_html(&generate_footnotes_html_with_data(
                &citation_refs,
                resolved_map,
            )),
            sanitize_html(&generate_endnotes_html_with_data(
                &citation_refs,
                resolved_map,
            )),
        )
    } else {
        (String::new(), String::new())
    };

    RenderedDocument {
        article,
        format,
        citation_identifiers,
        citations: citation_refs,
        has_citations: has_cit,
        footnotes_html,
        endnotes_html,
    }
}

static SENTINEL_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

const MAX_ADOC_ATTRS: usize = 256;
const MAX_ADOC_ATTR_VAL_BYTES: usize = 4_096;

/// Produce a per-render sentinel prefix guaranteed not to appear anywhere in `content`
/// so attacker-controlled input can never forge or amplify placeholder tokens.
fn unique_sentinel_prefix(content: &str, kind: &str) -> String {
    loop {
        let n = SENTINEL_NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = format!("\u{1F}NB_{kind}_{n:x}_");
        if !content.contains(&candidate) {
            return candidate;
        }
    }
}

/// Extract Markdown fenced code blocks (` ``` ` / ` ~~~ `, matching fence char & length,
/// including empty fences) AND inline backtick code spans into unique sentinels so macro
/// regexes never corrupt code snippets inside Markdown specs or articles.
fn extract_markdown_code_regions(content: &str) -> (String, Vec<String>, String) {
    let prefix = unique_sentinel_prefix(content, "MDFENCE");
    let mut blocks = Vec::new();
    let mut after_fences = String::with_capacity(content.len());
    let mut active_fence: Option<(char, usize, String)> = None;

    for segment in content.split_inclusive('\n') {
        let line_no_nl = segment.strip_suffix('\n').unwrap_or(segment);
        let line_trimmed_cr = line_no_nl.strip_suffix('\r').unwrap_or(line_no_nl);
        let trimmed_start = line_trimmed_cr.trim_start_matches(' ');
        let leading_spaces = line_trimmed_cr.len() - trimmed_start.len();

        if let Some((fence_char, fence_len, ref mut buf)) = active_fence {
            buf.push_str(segment);
            if leading_spaces <= 3 {
                let run_len = trimmed_start
                    .chars()
                    .take_while(|&c| c == fence_char)
                    .count();
                if run_len >= fence_len
                    && trimmed_start[run_len..].trim().is_empty()
                {
                    let captured = std::mem::take(buf);
                    active_fence = None;
                    let idx = blocks.len();
                    blocks.push(captured);
                    after_fences.push_str(&format!("{prefix}{idx}\u{1F}"));
                }
            }
            continue;
        }

        if leading_spaces <= 3
            && let Some(first_ch) = trimmed_start.chars().next()
            && (first_ch == '`' || first_ch == '~')
        {
            let run_len = trimmed_start
                .chars()
                .take_while(|&c| c == first_ch)
                .count();
            let info = &trimmed_start[run_len..];
            // CommonMark: backtick fence info strings cannot contain backticks.
            if run_len >= 3 && (first_ch != '`' || !info.contains('`')) {
                active_fence = Some((first_ch, run_len, segment.to_string()));
                continue;
            }
        }
        after_fences.push_str(segment);
    }
    if let Some((_, _, buf)) = active_fence {
        let idx = blocks.len();
        blocks.push(buf);
        after_fences.push_str(&format!("{prefix}{idx}\u{1F}"));
    }

    // Also mask inline backtick code spans (`...`, ``...``) outside fenced blocks.
    let mut out = String::with_capacity(after_fences.len());
    let bytes = after_fences.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == b'`' {
            let start = pos;
            while pos < bytes.len() && bytes[pos] == b'`' {
                pos += 1;
            }
            let tick_len = pos - start;
            // Find matching closing run of exact length `tick_len` on the same paragraph (no `\n\n`).
            let mut scan = pos;
            let mut found_end = None;
            while scan < bytes.len() {
                if bytes[scan] == b'\n' && bytes.get(scan + 1) == Some(&b'\n') {
                    break;
                }
                if bytes[scan] == b'`' {
                    let close_start = scan;
                    while scan < bytes.len() && bytes[scan] == b'`' {
                        scan += 1;
                    }
                    if scan - close_start == tick_len {
                        found_end = Some(scan);
                        break;
                    }
                } else {
                    scan += 1;
                }
            }
            if let Some(end) = found_end {
                let idx = blocks.len();
                blocks.push(after_fences[start..end].to_string());
                out.push_str(&format!("{prefix}{idx}\u{1F}"));
                pos = end;
            } else {
                out.push_str(&after_fences[start..pos]);
            }
        } else {
            let next_tick = after_fences[pos..]
                .find('`')
                .map(|rel| pos + rel)
                .unwrap_or(bytes.len());
            out.push_str(&after_fences[pos..next_tick]);
            pos = next_tick;
        }
    }

    (out, blocks, prefix)
}

/// Single-pass bounded sentinel restoration (handles up to 4 levels of nested sentinels
/// without quadratic `.replace()` scans or attacker-driven amplification).
fn restore_sentinels_linear(
    text: &str,
    prefix: &str,
    blocks: &[String],
    max_output_bytes: usize,
) -> String {
    if blocks.is_empty() || !text.contains(prefix) {
        return text.to_string();
    }
    let mut current = text.to_string();
    for _depth in 0..4 {
        if !current.contains(prefix) {
            break;
        }
        let mut out = String::with_capacity(current.len().min(max_output_bytes));
        let mut rest = current.as_str();
        let mut replaced_any = false;
        while let Some(pos) = rest.find(prefix) {
            let before = &rest[..pos];
            if out.len().saturating_add(before.len()) > max_output_bytes {
                break;
            }
            out.push_str(before);
            let after_prefix = &rest[pos + prefix.len()..];
            if let Some(end_marker) = after_prefix.find('\u{1F}')
                && let Ok(idx) = after_prefix[..end_marker].parse::<usize>()
                && let Some(chunk) = blocks.get(idx)
            {
                if out.len().saturating_add(chunk.len()) <= max_output_bytes {
                    out.push_str(chunk);
                }
                rest = &after_prefix[end_marker + 1..];
                replaced_any = true;
                continue;
            }
            // Literal prefix without valid terminator (should not happen).
            out.push_str(prefix);
            rest = after_prefix;
        }
        if out.len().saturating_add(rest.len()) <= max_output_bytes {
            out.push_str(rest);
        }
        current = out;
        if !replaced_any {
            break;
        }
    }
    current
}

/// Single-pass bounded AsciiDoc `{attr}` expansion that never re-scans substituted
/// values (immune to recursive/chained Billion-Laughs attribute amplification).
fn expand_asciidoc_attrs(
    input: &str,
    attrs: &HashMap<String, String>,
    max_output_bytes: usize,
) -> String {
    if attrs.is_empty() || !input.contains('{') {
        return input.to_string();
    }
    static ATTR_REF_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{([A-Za-z0-9_-]+)\}").expect("Invalid attr ref regex"));
    let mut out = String::with_capacity(input.len().min(max_output_bytes));
    let mut last = 0usize;
    for caps in ATTR_REF_RE.captures_iter(input) {
        let Some(m) = caps.get(0) else { continue };
        let key = caps.get(1).map(|k| k.as_str()).unwrap_or("");
        let plain = &input[last..m.start()];
        if out.len().saturating_add(plain.len()) > max_output_bytes {
            return out;
        }
        out.push_str(plain);
        let replacement = attrs
            .get(key)
            .filter(|v| !v.is_empty())
            .map(String::as_str)
            .unwrap_or(m.as_str());
        if out.len().saturating_add(replacement.len()) > max_output_bytes {
            return out;
        }
        out.push_str(replacement);
        last = m.end();
    }
    let tail = &input[last..];
    if out.len().saturating_add(tail.len()) <= max_output_bytes {
        out.push_str(tail);
    }
    out
}

// ---------------------------------------------------------------------------
// AsciiDoc Structured Parser Pipeline (Sentinel-Protected)
// ---------------------------------------------------------------------------

static HEADING_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(={1,6})\s+(.+?)(?:\s+=+)?$").expect("Invalid heading regex")
});
static DOC_ATTR_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^:([A-Za-z0-9_-]+):\s*(.*)$").expect("Invalid doc attr regex")
});
static COMMENT_LINE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^//(?:[^/\n].*)?$").expect("Invalid comment line regex")
});
static BLOCK_COMMENT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^/{4,}\s*\n.*?\n/{4,}\s*$").expect("Invalid block comment regex")
});
static CODE_BLOCK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)\[source(?:,([^\]]*))?\]\s*\n----[ \t]*\n(.*?)\n----[ \t]*$")
        .expect("Invalid code block regex")
});
static BARE_LISTING_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^----[ \t]*\n(.*?)\n----[ \t]*$").expect("Invalid bare listing regex")
});
static LITERAL_BLOCK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^\.\.\.\.[ \t]*\n(.*?)\n\.\.\.\.[ \t]*$").expect("Invalid literal regex")
});
static PASSTHROUGH_BLOCK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^\+\+\+\+[ \t]*\n(.*?)\n\+\+\+\+[ \t]*$").expect("Invalid passthrough regex")
});
static BLOCK_ADMONITION_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^\[(NOTE|TIP|WARNING|CAUTION|IMPORTANT)\][ \t]*\n====[ \t]*\n(.*?)\n====[ \t]*$")
        .expect("Invalid block admonition regex")
});
static DELIMITED_QUOTE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^____[ \t]*\n(.*?)\n____[ \t]*$").expect("Invalid delimited quote regex")
});
static SIDEBAR_BLOCK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^\*\*\*\*[ \t]*\n(.*?)\n\*\*\*\*[ \t]*$").expect("Invalid sidebar regex")
});
static EXAMPLE_BLOCK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^====[ \t]*\n(.*?)\n====[ \t]*$").expect("Invalid example block regex")
});
static ADMONITION_INLINE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(NOTE|TIP|WARNING|CAUTION|IMPORTANT):\s+(.+)$")
        .expect("Invalid admonition regex")
});
static TABLE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^(?:\[[^\]]+\]\s*\n)?\|===[ \t]*\n(.*?)\n\|===[ \t]*$")
        .expect("Invalid table regex")
});
static DESC_LIST_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^([^\s:=][^:\n]*?)::\s+(.+)$").expect("Invalid description list regex")
});
static UNORDERED_LIST_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(\*+|-)\s+(.+)$").expect("Invalid unordered list regex"));
static ORDERED_LIST_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(\.+|\d+\.)\s+(.+)$").expect("Invalid ordered list regex"));
static BLOCKQUOTE_LINE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^>\s*(.*)$").expect("Invalid blockquote regex"));
static HR_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(?:'{3,}|-{3,})$").expect("Invalid hr regex"));
static IMAGE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"image::?([^\s\[]+)\[([^\]]*)\]").expect("Invalid image regex"));
static LINK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:link:)?(https?://[^\s\[]+)\[([^\]]*)\]").expect("Invalid link regex")
});
static FOOTNOTE_INLINE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"footnote(?::[A-Za-z0-9_-]+)?\[([^\]]+)\]").expect("Invalid inline footnote regex")
});
static BOLD_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*?([^*\n]+?)\*\*?").expect("Invalid bold regex"));
static ITALIC_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^a-zA-Z0-9])_([^_\n]+?)_(?:[^a-zA-Z0-9]|$)").expect("Invalid italic regex")
});
static MONO_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`([^`\n]+?)`|\+([^+\n]+?)\+").expect("Invalid mono regex"));
static SUP_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\^([^\^\s\n]+)\^").expect("Invalid sup regex"));
static SUB_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"~([^~\s\n]+)~").expect("Invalid sub regex"));
static LINE_BREAK_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+\+\s*$").expect("Invalid line break regex"));
static NOSTR_URI_IN_PROSE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(nostr:(?:npub1|nprofile1|note1|nevent1|naddr1)[a-zA-Z0-9]+|\b(?:npub1|nprofile1|note1|nevent1|naddr1)[a-zA-Z0-9]{16,})",
    )
    .expect("Invalid nostr inline regex")
});

fn render_asciidoc_article(
    content: &str,
    opts: &DocumentRenderOptions<'_>,
    resolved_citations: &HashMap<String, ResolvedCitation>,
    has_cit: bool,
) -> RenderedArticle {
    let sentinel_prefix = unique_sentinel_prefix(content, "ADOC");
    let mut sentinels: Vec<String> = Vec::new();
    let mut headings: Vec<ArticleHeading> = Vec::new();
    let mut slug_counts: HashMap<String, usize> = HashMap::new();
    let mut images: Vec<ArticleImage> = Vec::new();
    let mut inline_uris: Vec<String> = Vec::new();
    let mut inline_footnotes: Vec<String> = Vec::new();

    // Normalize line endings and strip block/line comments & document attributes.
    let mut work = content.replace("\r\n", "\n");
    work = BLOCK_COMMENT_REGEX.replace_all(&work, "").into_owned();

    // Step 1: Extract code, bare listing, literal, and passthrough blocks into sentinels
    // BEFORE running any macro, heading, list, or inline formatting regex!
    work = CODE_BLOCK_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let lang_raw = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            let lang = lang_raw
                .split(',')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let code = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let escaped = html_escape(code);
            let block = if lang == "mermaid" {
                format!(r#"<div class="mermaid">{escaped}</div>"#)
            } else if !lang.is_empty()
                && lang
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
            {
                format!(
                    r#"<div class="article-code-block" data-lang="{lang}"><pre><code class="language-{lang}">{escaped}</code></pre></div>"#
                )
            } else {
                format!(r#"<div class="article-code-block"><pre><code>{escaped}</code></pre></div>"#)
            };
            push_sentinel(&mut sentinels, &sentinel_prefix, block)
        })
        .into_owned();

    work = BARE_LISTING_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let code = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let block = format!(
                r#"<div class="article-code-block"><pre><code>{}</code></pre></div>"#,
                html_escape(code)
            );
            push_sentinel(&mut sentinels, &sentinel_prefix, block)
        })
        .into_owned();

    work = LITERAL_BLOCK_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let text = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let block = format!(r#"<pre>{}</pre>"#, html_escape(text));
            push_sentinel(&mut sentinels, &sentinel_prefix, block)
        })
        .into_owned();

    work = PASSTHROUGH_BLOCK_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let text = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            push_sentinel(&mut sentinels, &sentinel_prefix, text.to_string())
        })
        .into_owned();

    // Strip AsciiDoc comments and `:attr:` lines (outside code blocks!).
    work = COMMENT_LINE_REGEX.replace_all(&work, "").into_owned();
    let mut attrs: HashMap<String, String> = HashMap::new();
    work = DOC_ATTR_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let k = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
            let v = caps
                .get(2)
                .map(|m| m.as_str().trim())
                .unwrap_or("")
                .to_string();
            if !k.is_empty() && attrs.len() < MAX_ADOC_ATTRS && v.len() <= MAX_ADOC_ATTR_VAL_BYTES {
                attrs.insert(k, v);
            }
            String::new()
        })
        .into_owned();
    let max_attr_bytes = work
        .len()
        .saturating_mul(4)
        .clamp(64 * 1024, 4 * 1024 * 1024);
    work = expand_asciidoc_attrs(&work, &attrs, max_attr_bytes);

    // Protect inline `code` spans before running macros/bold/italic so backticks stay verbatim.
    work = MONO_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let text = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str())
                .unwrap_or("");
            let span = format!("<code>{}</code>", html_escape(text));
            push_sentinel(&mut sentinels, &sentinel_prefix, span)
        })
        .into_owned();

    // Compute approximate prose word count before HTML tags are injected.
    let word_count = work
        .split_whitespace()
        .filter(|w| !w.starts_with(&sentinel_prefix) && !w.starts_with("http"))
        .count();

    // Step 2: NKBIP-03 citations
    if has_cit {
        work = render_citations_with_data(&work, resolved_citations);
    }

    // Step 3: NKBIP-08 book:: macros
    if opts.enable_book_links {
        work = render_book_wikilinks(&work);
    }

    // Step 4: NIP-54 wikilinks ([[term]], [[w:term]], link:wikilink:term[label])
    if opts.enable_wikilinks {
        work = render_wikilinks_to_html(&work, opts.preferred_author_npub);
    }

    // Step 5: Inline AsciiDoc images & external links (protect emitted HTML via sentinels so
    // underscore italic regex NEVER corrupts URLs or HTML attributes!)
    work = IMAGE_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let url = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            let raw_attrs = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            // AsciiDoc `image::url[Alt text, 600]` -> strip optional width/height params from alt.
            let mut parts = raw_attrs.split(',');
            let alt = parts.next().unwrap_or("").trim().trim_matches('"');
            if !nostrblue_protocol::validation::is_valid_http_url(url) {
                return html_escape(alt);
            }
            let width = parts
                .next()
                .map(str::trim)
                .filter(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_digit()));
            let idx = images.len();
            images.push(ArticleImage {
                src: url.to_string(),
                alt: alt.to_string(),
                title: None,
            });
            let width_attr = width.map(|w| format!(r#" width="{w}""#)).unwrap_or_default();
            let img_html = format!(
                r#"<figure class="article-figure"><img src="{}" alt="{}" loading="lazy" data-article-img="{idx}"{width_attr}></figure>"#,
                html_escape(url),
                html_escape(alt),
            );
            push_sentinel(&mut sentinels, &sentinel_prefix, img_html)
        })
        .into_owned();

    work = LINK_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let url = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            let text_raw = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            let display = if text_raw.is_empty() { url } else { text_raw };
            if !nostrblue_protocol::validation::is_valid_http_url(url) {
                return html_escape(display);
            }
            let link_html = format!(
                r#"<a href="{}" target="_blank">{}</a>"#,
                html_escape(url),
                html_escape(display),
            );
            push_sentinel(&mut sentinels, &sentinel_prefix, link_html)
        })
        .into_owned();

    // Step 6: Inline NIP-21 `nostr:` mentions outside already-emitted HTML tags
    work = replace_nostr_mentions_outside_html(&work, &mut inline_uris, &mut sentinels, &sentinel_prefix);

    // Step 7: AsciiDoc inline footnotes `footnote:[text]`
    work = FOOTNOTE_INLINE_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let body = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            inline_footnotes.push(body.to_string());
            let n = inline_footnotes.len();
            let sup = format!(
                r##"<sup id="adoc-fnref{n}" class="footnote-reference"><a href="#adoc-fn{n}">{n}</a></sup>"##
            );
            push_sentinel(&mut sentinels, &sentinel_prefix, sup)
        })
        .into_owned();

    // Step 8: AsciiDoc structural blocks (admonitions, delimited quotes/sidebars/examples,
    // tables, blockquotes, headings, rules, lists, description lists)
    work = BLOCK_ADMONITION_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let kind = caps.get(1).map(|m| m.as_str()).unwrap_or("NOTE");
            let body = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            let cls = kind.to_lowercase();
            format!(
                r#"<div class="admonition admonition-{cls}"><span class="admonition-label">{kind}</span><p>{body}</p></div>"#
            )
        })
        .into_owned();

    work = ADMONITION_INLINE_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let kind = caps.get(1).map(|m| m.as_str()).unwrap_or("NOTE");
            let text = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let cls = kind.to_lowercase();
            format!(
                r#"<div class="admonition admonition-{cls}"><span class="admonition-label">{kind}</span> {text}</div>"#
            )
        })
        .into_owned();

    work = DELIMITED_QUOTE_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let body = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            format!("<blockquote><p>{body}</p></blockquote>")
        })
        .into_owned();

    work = SIDEBAR_BLOCK_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let body = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            format!(r#"<div class="admonition admonition-note"><p>{body}</p></div>"#)
        })
        .into_owned();

    work = EXAMPLE_BLOCK_REGEX
        .replace_all(&work, |caps: &regex::Captures| {
            let body = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            format!(r#"<div class="admonition admonition-tip"><p>{body}</p></div>"#)
        })
        .into_owned();

    work = render_tables(&work);
    work = render_blockquotes(&work);
    work = render_headings_collect(&work, opts.title, &mut headings, &mut slug_counts);
    work = HR_REGEX.replace_all(&work, "<hr>").into_owned();
    work = render_description_lists(&work);
    work = render_lists(&work);

    // Step 9: Inline emphasis (outside HTML tags & sentinels!)
    work = apply_inline_formatting_outside_html(&work);
    work = LINE_BREAK_REGEX.replace_all(&work, "<br>\n").into_owned();

    // Step 10: Paragraphs (recognizing all block HTML elements + sentinels)
    work = render_paragraphs(&work, &sentinel_prefix);

    // Restore sentinels in a bounded linear pass (handles nested sentinels cleanly)
    let max_out = content
        .len()
        .saturating_mul(16)
        .clamp(256 * 1024, 16 * 1024 * 1024);
    work = restore_sentinels_linear(&work, &sentinel_prefix, &sentinels, max_out);

    // Append AsciiDoc inline footnotes section if any `footnote:[...]` were present
    if !inline_footnotes.is_empty() {
        work.push_str(
            r#"<section class="footnotes" aria-label="Footnotes"><hr class="citation-divider"><ol class="citation-list">"#,
        );
        for (i, body) in inline_footnotes.iter().enumerate() {
            let n = i + 1;
            work.push_str(&format!(
                r##"<li id="adoc-fn{n}" class="citation-entry">{} <a href="#adoc-fnref{n}" class="footnote-backref" aria-label="Back to content">↩</a></li>"##,
                html_escape(body),
            ));
        }
        work.push_str("</ol></section>");
    }

    // Step 11: Strictly single final `ammonia` sanitization pass!
    let sanitized = if opts.allow_images {
        sanitize_html(&work)
    } else {
        super::markdown::sanitize_html_no_images(&work)
    };

    let read_time_minutes = (word_count / 200).max(1);
    RenderedArticle {
        html: sanitized,
        headings,
        images,
        block_embeds: Vec::new(),
        inline_uris,
        word_count,
        read_time_minutes,
    }
}

fn push_sentinel(sentinels: &mut Vec<String>, prefix: &str, html: String) -> String {
    let idx = sentinels.len();
    sentinels.push(html);
    format!("{prefix}{idx}\u{1F}")
}

fn replace_nostr_mentions_outside_html(
    input: &str,
    inline_uris: &mut Vec<String>,
    sentinels: &mut Vec<String>,
    sentinel_prefix: &str,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(lt) = rest.find('<') {
        let plain = &rest[..lt];
        out.push_str(&replace_nostr_in_plain(
            plain,
            inline_uris,
            sentinels,
            sentinel_prefix,
        ));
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
        out.push_str(&replace_nostr_in_plain(
            rest,
            inline_uris,
            sentinels,
            sentinel_prefix,
        ));
    }
    out
}

fn replace_nostr_in_plain(
    plain: &str,
    inline_uris: &mut Vec<String>,
    sentinels: &mut Vec<String>,
    sentinel_prefix: &str,
) -> String {
    NOSTR_URI_IN_PROSE_REGEX
        .replace_all(plain, |caps: &regex::Captures| {
            let raw = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let stripped = raw
                .strip_prefix("nostr:")
                .or_else(|| raw.strip_prefix("NOSTR:"))
                .or_else(|| raw.strip_prefix("Nostr:"))
                .unwrap_or(raw);
            let cleaned =
                stripped.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"']);
            let trailing = &stripped[cleaned.len()..];
            if cleaned.len() >= 16 && cleaned.bytes().all(|b| b.is_ascii_alphanumeric()) {
                let uri = format!("nostr:{cleaned}");
                if !inline_uris.contains(&uri) {
                    inline_uris.push(uri.clone());
                }
                let lower = cleaned.to_ascii_lowercase();
                let short = if cleaned.len() > 16 {
                    format!("{}…{}", &cleaned[..10], &cleaned[cleaned.len() - 4..])
                } else {
                    cleaned.to_string()
                };
                let label = if lower.starts_with("npub1") || lower.starts_with("nprofile1") {
                    format!("@{short}")
                } else {
                    short
                };
                let anchor = format!(
                    r#"<a href="/{cleaned}" class="nostr-inline-mention" data-nostr-uri="{uri}">{}</a>"#,
                    html_escape(&label),
                );
                let token = push_sentinel(sentinels, sentinel_prefix, anchor);
                format!("{token}{trailing}")
            } else {
                raw.to_string()
            }
        })
        .into_owned()
}

fn render_headings_collect(
    content: &str,
    strip_title: Option<&str>,
    headings: &mut Vec<ArticleHeading>,
    slug_counts: &mut HashMap<String, usize>,
) -> String {
    let mut skipped_leading_title = false;
    let mut is_first_nonempty = true;
    let mut lines_out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            lines_out.push(String::new());
            continue;
        }
        if let Some(caps) = HEADING_REGEX.captures(line) {
            let level = caps.get(1).map(|m| m.as_str().len()).unwrap_or(1).clamp(1, 6) as u8;
            let text = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            if is_first_nonempty
                && !skipped_leading_title
                && level <= 2
                && let Some(t) = strip_title
                && text.eq_ignore_ascii_case(t.trim())
            {
                skipped_leading_title = true;
                is_first_nonempty = false;
                continue;
            }
            is_first_nonempty = false;
            let plain_text = strip_simple_html_tags(text);
            let base_slug = {
                let s = slugify(&plain_text);
                if s.is_empty() { "section".to_string() } else { s }
            };
            let count = slug_counts.entry(base_slug.clone()).or_insert(0);
            *count += 1;
            let unique_slug = if *count == 1 {
                base_slug
            } else {
                format!("{base_slug}-{count}")
            };
            if level <= 4 && !plain_text.is_empty() {
                headings.push(ArticleHeading {
                    level,
                    text: plain_text,
                    id: format!("user-content-{unique_slug}"),
                });
            }
            lines_out.push(format!(
                r##"<h{level} id="{unique_slug}">{text}<a href="#user-content-{unique_slug}" class="heading-anchor" aria-label="Link to section">#</a></h{level}>"##
            ));
        } else {
            is_first_nonempty = false;
            lines_out.push(line.to_string());
        }
    }
    lines_out.join("\n")
}

fn strip_simple_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn render_tables(content: &str) -> String {
    TABLE_REGEX
        .replace_all(content, |caps: &regex::Captures| {
            let table_content = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            render_table_content(table_content)
        })
        .to_string()
}

fn render_table_content(content: &str) -> String {
    let mut html = String::from(r#"<div class="article-table-wrap"><table>"#);
    let mut in_header = true;
    let mut current_row: Vec<String> = Vec::new();
    let flush_row = |html: &mut String, row: &mut Vec<String>, header: &mut bool| {
        if row.is_empty() {
            return;
        }
        let tag = if *header { "th" } else { "td" };
        if *header {
            html.push_str("<thead>");
        }
        html.push_str("<tr>");
        for cell in row.iter() {
            html.push_str(&format!("<{tag}>{cell}</{tag}>"));
        }
        html.push_str("</tr>");
        if *header {
            html.push_str("</thead><tbody>");
            *header = false;
        }
        row.clear();
    };

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush_row(&mut html, &mut current_row, &mut in_header);
            continue;
        }
        if trimmed.starts_with('|') {
            let cells: Vec<&str> = trimmed
                .trim_start_matches('|')
                .trim_end_matches('|')
                .split('|')
                .collect();
            if cells.len() > 1 {
                flush_row(&mut html, &mut current_row, &mut in_header);
                for cell in cells {
                    current_row.push(cell.trim().to_string());
                }
                flush_row(&mut html, &mut current_row, &mut in_header);
            } else {
                // Multi-line AsciiDoc row (one `| cell` per line separated by blank lines)
                current_row.push(cells[0].trim().to_string());
            }
        } else if let Some(last) = current_row.last_mut() {
            last.push(' ');
            last.push_str(trimmed);
        }
    }
    flush_row(&mut html, &mut current_row, &mut in_header);
    if !in_header {
        html.push_str("</tbody>");
    }
    html.push_str("</table></div>");
    html
}

fn render_blockquotes(content: &str) -> String {
    let mut result = Vec::new();
    let mut in_blockquote = false;
    let mut quote_lines: Vec<String> = Vec::new();
    for line in content.lines() {
        if let Some(caps) = BLOCKQUOTE_LINE_REGEX.captures(line) {
            in_blockquote = true;
            quote_lines.push(caps.get(1).map(|m| m.as_str()).unwrap_or("").to_string());
        } else {
            if in_blockquote {
                result.push(format!(
                    "<blockquote>{}</blockquote>",
                    quote_lines.join("<br>")
                ));
                quote_lines.clear();
                in_blockquote = false;
            }
            result.push(line.to_string());
        }
    }
    if in_blockquote && !quote_lines.is_empty() {
        result.push(format!(
            "<blockquote>{}</blockquote>",
            quote_lines.join("<br>")
        ));
    }
    result.join("\n")
}

fn render_description_lists(content: &str) -> String {
    let mut result = Vec::new();
    let mut in_dl = false;
    for line in content.lines() {
        if let Some(caps) = DESC_LIST_REGEX.captures(line) {
            let term = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            let def = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            // Avoid matching URLs (`https://...`) or NKBIP macros (`book::...`)
            if !term.contains("://") && !term.starts_with('<') && !term.contains("book") {
                if !in_dl {
                    result.push("<dl>".to_string());
                    in_dl = true;
                }
                result.push(format!("<dt>{term}</dt><dd>{def}</dd>"));
                continue;
            }
        }
        if in_dl {
            result.push("</dl>".to_string());
            in_dl = false;
        }
        result.push(line.to_string());
    }
    if in_dl {
        result.push("</dl>".to_string());
    }
    result.join("\n")
}

fn render_lists(content: &str) -> String {
    let step1 = render_nested_list(content, &UNORDERED_LIST_REGEX, "ul");
    render_nested_list(&step1, &ORDERED_LIST_REGEX, "ol")
}

fn render_nested_list(content: &str, re: &Regex, tag: &str) -> String {
    let mut result = Vec::new();
    let mut depth: usize = 0;
    for line in content.lines() {
        if let Some(caps) = re.captures(line) {
            let marker = caps.get(1).map(|m| m.as_str()).unwrap_or("*");
            let text = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let target_depth = if marker == "-" || marker.ends_with('.') && marker.len() > 1 && marker.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                1
            } else {
                marker.len().clamp(1, 5)
            };
            while depth < target_depth {
                result.push(format!("<{tag}>"));
                depth += 1;
            }
            while depth > target_depth {
                result.push(format!("</{tag}>"));
                depth -= 1;
            }
            result.push(format!("<li>{text}</li>"));
        } else {
            while depth > 0 {
                result.push(format!("</{tag}>"));
                depth -= 1;
            }
            result.push(line.to_string());
        }
    }
    while depth > 0 {
        result.push(format!("</{tag}>"));
        depth -= 1;
    }
    result.join("\n")
}

/// Apply bold/italic/sup/sub ONLY to text segments outside `<...>` HTML tags and `@@NB_ADOC_...@@` sentinels.
fn apply_inline_formatting_outside_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(lt) = rest.find('<') {
        let plain = &rest[..lt];
        out.push_str(&format_inline_plain(plain));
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
        out.push_str(&format_inline_plain(rest));
    }
    out
}

fn format_inline_plain(text: &str) -> String {
    let mut s = BOLD_REGEX
        .replace_all(text, |caps: &regex::Captures| {
            let inner = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            format!("<strong>{inner}</strong>")
        })
        .into_owned();
    s = ITALIC_REGEX
        .replace_all(&s, |caps: &regex::Captures| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let inner = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            // Never split inside per-render sentinels (`\u{1F}NB_ADOC_...`).
            if full.contains("NB_ADOC_") || inner.contains("NB_ADOC_") || full.contains('\u{1F}') {
                return full.to_string();
            }
            let leading: String = if full.starts_with('_') {
                String::new()
            } else {
                full.chars().next().map(String::from).unwrap_or_default()
            };
            let trailing: String = if full.ends_with('_') {
                String::new()
            } else {
                full.chars().next_back().map(String::from).unwrap_or_default()
            };
            format!("{leading}<em>{inner}</em>{trailing}")
        })
        .into_owned();
    s = SUP_REGEX.replace_all(&s, "<sup>$1</sup>").into_owned();
    s = SUB_REGEX.replace_all(&s, "<sub>$1</sub>").into_owned();
    s
}

fn render_paragraphs(content: &str, sentinel_prefix: &str) -> String {
    let mut result = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        let is_block_sentinel = trimmed.starts_with(sentinel_prefix)
            && trimmed.ends_with('\u{1F}')
            && !trimmed.contains(' ');
        let is_block_element = is_block_sentinel
            || (trimmed.starts_with('<')
                && (trimmed.starts_with("<h")
                    || trimmed.starts_with("<p")
                    || trimmed.starts_with("<ul")
                    || trimmed.starts_with("<ol")
                    || trimmed.starts_with("<li")
                    || trimmed.starts_with("<dl")
                    || trimmed.starts_with("<dt")
                    || trimmed.starts_with("<dd")
                    || trimmed.starts_with("</")
                    || trimmed.starts_with("<table")
                    || trimmed.starts_with("<thead")
                    || trimmed.starts_with("<tbody")
                    || trimmed.starts_with("<tr")
                    || trimmed.starts_with("<th")
                    || trimmed.starts_with("<td")
                    || trimmed.starts_with("<pre")
                    || trimmed.starts_with("<blockquote")
                    || trimmed.starts_with("<div")
                    || trimmed.starts_with("<section")
                    || trimmed.starts_with("<figure")
                    || trimmed.starts_with("<figcaption")
                    || trimmed.starts_with("<img")
                    || trimmed.starts_with("<details")
                    || trimmed.starts_with("<hr")));
        if trimmed.is_empty() || is_block_element {
            if !paragraph.is_empty() {
                result.push(format!("<p>{}</p>", paragraph.join(" ")));
                paragraph.clear();
            }
            if !trimmed.is_empty() {
                result.push(trimmed.to_string());
            }
        } else {
            paragraph.push(trimmed);
        }
    }
    if !paragraph.is_empty() {
        result.push(format!("<p>{}</p>", paragraph.join(" ")));
    }
    result.join("\n")
}

// ---------------------------------------------------------------------------
// Backwards-Compatible Convenience Wrappers
// ---------------------------------------------------------------------------

/// Render content with automatic format detection and wikilink support.
pub fn render_content_auto(content: &str) -> String {
    render_content_auto_with_options(content, true)
}

/// Render content with automatic format detection and optional wikilink support.
pub fn render_content_auto_with_options(content: &str, enable_wikilinks: bool) -> String {
    render_content_auto_with_options_and_author(content, enable_wikilinks, None)
}

/// Render content with automatic format detection, wikilinks, and optional preferred author.
pub fn render_content_auto_with_options_and_author(
    content: &str,
    enable_wikilinks: bool,
    author_npub: Option<&str>,
) -> String {
    render_document(
        content,
        &DocumentRenderOptions {
            enable_wikilinks,
            preferred_author_npub: author_npub,
            enable_citations: false,
            ..Default::default()
        },
    )
    .article
    .html
}

/// Extract plain text from content with automatic format detection (for previews).
pub fn content_to_plain_text(content: &str) -> String {
    match detect_content_format(content) {
        ContentFormat::Djot => djot_to_plain_text(content),
        ContentFormat::Markdown => markdown_to_plain_text(content),
        ContentFormat::AsciiDoc => asciidoc_to_text(content),
    }
}

/// Extract plain text from Markdown (for previews).
pub fn markdown_to_plain_text(content: &str) -> String {
    static STRIPPINGS: LazyLock<Vec<(Regex, Option<&'static str>)>> = LazyLock::new(|| {
        [
            (r"(?s)```[^\n]*\n.*?```", Some(" ")),
            (r"`([^`]+)`", Some("$1")),
            (r"(?m)^#{1,6}\s+(.+)$", Some("$1 ")),
            (r"\*\*([^*]+)\*\*", Some("$1")),
            (r"__([^_]+)__", Some("$1")),
            (r"\*([^*\n]+)\*", Some("$1")),
            (r"(?:^|[^a-zA-Z0-9])_([^_\n]+)_(?:[^a-zA-Z0-9]|$)", Some(" $1 ")),
            (r"\[([^\]]+)\]\([^)]+\)", Some("$1")),
            (r"!\[([^\]]*)\]\([^)]+\)", Some("$1")),
            (r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]", None),
            (r"(?m)^>\s*(.*)$", Some("$1 ")),
            (r"(?m)^[\s]*[-*+]\s+(.+)$", Some("$1 ")),
            (r"(?m)^[\s]*\d+\.\s+(.+)$", Some("$1 ")),
            (r"(?m)^[-*_]{3,}$", Some(" ")),
        ]
        .into_iter()
        .map(|(pattern, replacement)| {
            (Regex::new(pattern).expect("markdown stripping regex"), replacement)
        })
        .collect()
    });
    let mut text = content.to_string();
    for (regex, replacement) in STRIPPINGS.iter() {
        text = match replacement {
            Some(replacement) => regex.replace_all(&text, *replacement).to_string(),
            None => regex
                .replace_all(&text, |caps: &regex::Captures| {
                    caps.get(2)
                        .or_else(|| caps.get(1))
                        .map_or("", |m| m.as_str())
                        .to_string()
                })
                .to_string(),
        };
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extract plain text from AsciiDoc (for previews).
pub fn asciidoc_to_text(content: &str) -> String {
    let mut text = content.to_string();
    text = CODE_BLOCK_REGEX.replace_all(&text, " ").to_string();
    text = BARE_LISTING_REGEX.replace_all(&text, " ").to_string();
    text = LITERAL_BLOCK_REGEX.replace_all(&text, " ").to_string();
    text = HEADING_REGEX.replace_all(&text, "$2 ").to_string();
    text = BOLD_REGEX.replace_all(&text, "$1").to_string();
    text = ITALIC_REGEX.replace_all(&text, "$1").to_string();
    text = MONO_REGEX.replace_all(&text, "$1$2").to_string();
    text = LINK_REGEX.replace_all(&text, "$2").to_string();
    text = IMAGE_REGEX.replace_all(&text, "$2").to_string();
    text = UNORDERED_LIST_REGEX.replace_all(&text, "$2 ").to_string();
    text = ORDERED_LIST_REGEX.replace_all(&text, "$2 ").to_string();
    text = BLOCKQUOTE_LINE_REGEX.replace_all(&text, "$1 ").to_string();
    text = ADMONITION_INLINE_REGEX.replace_all(&text, "$2 ").to_string();
    text = HR_REGEX.replace_all(&text, " ").to_string();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Copy `content` to the clipboard as rendered & styled HTML.
pub async fn copy_formatted_content(content: &str) -> Result<(), String> {
    crate::platform::clipboard::copy_to_clipboard(&render_content_styled(content)).await
}

/// Wrap rendered HTML in a styled container.
pub fn wrap_with_prose_styles(html: &str) -> String {
    format!(
        r#"<div class="nb-article-prose nb-font-editorial asciidoc-content">{}</div>"#,
        html,
    )
}

/// Render content with auto-detection and wrap with prose styles.
pub fn render_content_styled(content: &str) -> String {
    let html = render_content_auto(content);
    wrap_with_prose_styles(&html)
}

/// Check if content contains citation markup.
pub fn content_has_citations(content: &str) -> bool {
    has_citations(content)
}

/// Extract citation identifiers from content.
pub fn extract_citation_identifiers(content: &str) -> Vec<String> {
    extract_citations(content)
        .into_iter()
        .map(|c| c.identifier)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_smart_format_selection() {
        assert_eq!(
            detect_content_format_for_event("Hello world", Some(30041), None, None),
            ContentFormat::AsciiDoc
        );
        assert_eq!(
            detect_content_format_for_event("# Title", Some(30818), Some("text/vnd.djot"), None),
            ContentFormat::Djot
        );
        assert_eq!(
            detect_content_format_for_event("= Title\n\n== Section", Some(30817), None, None),
            ContentFormat::AsciiDoc
        );
        assert_eq!(
            detect_content_format_for_event("See [cryptocurrency][] and {=mark=}.", Some(30818), None, None),
            ContentFormat::Djot
        );
    }

    #[test]
    fn test_asciidoc_code_block_sentinel_protects_symbols_and_underscores() {
        let adoc = "= Doc\n\n[source,rust]\n----\nlet foo_bar_baz = *ptr;\n= not_a_heading\n----\n\nAfter *bold* and _italic_.";
        let doc = render_document(
            adoc,
            &DocumentRenderOptions {
                format: Some(ContentFormat::AsciiDoc),
                ..Default::default()
            },
        );
        assert_eq!(doc.article.headings.len(), 1);
        assert_eq!(doc.article.headings[0].text, "Doc");
        assert!(doc.article.html.contains("foo_bar_baz = *ptr;"));
        assert!(!doc.article.html.contains("<em>bar</em>"));
        assert!(doc.article.html.contains("<strong>bold</strong>"));
        assert!(doc.article.html.contains("<em>italic</em>"));
    }

    #[test]
    fn test_asciidoc_and_auto_pipeline_blocks_adversarial_xss() {
        let payload = concat!(
            "= Heading\n\n",
            "link:javascript:alert(1)[BadJS]\n\n",
            "link:data:text/html,<script>alert(1)</script>[BadData]\n\n",
            "image::javascript:alert(1)[Alt]\n\n",
            "link:https://example.com[Safe]\n\n",
            "<a href=\"javascript:alert(1)\">RawJS</a>",
            "<script>alert(1)</script>",
            "<img src=x onerror=alert(1)>",
            "<svg onload=alert(1)><script>alert(2)</script></svg>",
        );
        let rendered = render_content_auto_with_options(payload, true);
        let lower = rendered.to_ascii_lowercase();
        assert!(!lower.contains("<script"), "script tag leaked: {rendered}");
        assert!(
            !lower.contains("href=\"javascript:")
                && !lower.contains("src=\"javascript:")
                && !lower.contains("href=\"data:")
                && !lower.contains("src=\"data:"),
            "unsafe URI attribute leaked: {rendered}"
        );
        assert!(!lower.contains("onerror"), "onerror leaked: {rendered}");
        assert!(!lower.contains("<svg"), "svg leaked: {rendered}");
        assert!(
            rendered.contains("href=\"https://example.com\"")
                && rendered.contains("rel=\"noopener noreferrer\""),
            "safe link must retain rel=noopener noreferrer: {rendered}"
        );
    }

    #[test]
    fn test_asciidoc_billion_laughs_and_forged_sentinels_are_bounded() {
        // Recursive/chained attributes must expand in a single pass without exponential blowup.
        let bomb = concat!(
            ":a: {b}{b}{b}{b}{b}{b}{b}{b}\n",
            ":b: {c}{c}{c}{c}{c}{c}{c}{c}\n",
            ":c: {d}{d}{d}{d}{d}{d}{d}{d}\n",
            ":d: XXXXXXXX\n\n",
            "Result: {a} {a} {a} {a}\n\n",
            "----\nsecret_code_block\n----\n\n",
            "Forged literal: @@NB_ADOC_0@@ @@NB_MDFENCE_0@@\n",
        );
        let doc = render_document(
            bomb,
            &DocumentRenderOptions {
                format: Some(ContentFormat::AsciiDoc),
                ..Default::default()
            },
        );
        assert!(doc.article.html.len() < 4096, "output grew unexpectedly: {}", doc.article.html.len());
        // Forged sentinel strings in prose must NOT interpolate the code block.
        assert_eq!(doc.article.html.matches("secret_code_block").count(), 1);
        assert!(doc.article.html.contains("@@NB_ADOC_0@@"));
    }

    #[test]
    fn test_djot_citations_inside_code_blocks_and_verbatim_do_not_leak() {
        let djot = concat!(
            "Prose cites [[citation::foot::nevent1prose1234567890]].\n\n",
            "Inline code `[[citation::foot::nevent1inline123456789]]` stays literal.\n\n",
            "```djot\n",
            "[[citation::end::nevent1fenced123456789]]\n",
            "```\n",
        );
        let doc = render_document(
            djot,
            &DocumentRenderOptions {
                format: Some(ContentFormat::Djot),
                ..Default::default()
            },
        );
        assert_eq!(doc.citation_identifiers, vec!["nevent1prose1234567890"]);
        assert!(!doc.footnotes_html.contains("nevent1inline123456789"));
        assert!(!doc.endnotes_html.contains("nevent1fenced123456789"));
    }
}
