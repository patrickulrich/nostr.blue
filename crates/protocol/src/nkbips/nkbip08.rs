//! NKBIP-08 Book Wikilink Utilities
//!
//! Handles parsing, query-filter generation, and rendering of `book::` wikilink macros
//! for internal publication references (kind 30040 books/chapters and kind 30041 sections).
//!
//! Syntax: `[[book::[<collection>:]<title> [<chapter>][:<section_range>] [| <version> ...]]]`
//! (and bare `book::...`, plus comma-separated multi-book references).
//!
//! Indexable NKBIP-08 tags:
//! - `C`: Collection (e.g., `"bible"`, `"shakespeare-complete"`)
//! - `T`: Title (mandatory)
//! - `c`: Chapter
//! - `s`: Section
//! - `v`: Version/edition
use crate::format::html_escape;
use crate::nips::nip54::normalize_wiki_dtag;
use nostr::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

/// Collection tag (uppercase C)
pub const TAG_COLLECTION: &str = "C";
/// Title tag (uppercase T)
pub const TAG_TITLE: &str = "T";
/// Chapter tag (lowercase c)
pub const TAG_CHAPTER: &str = "c";
/// Section tag (lowercase s)
pub const TAG_SECTION: &str = "s";
/// Version tag (lowercase v)
pub const TAG_VERSION: &str = "v";

/// Upper bound for numeric section range expansion to guard against hostile ranges (`1-999999999`).
const MAX_SECTION_EXPANSION: u32 = 1_001;
/// Upper bound for numeric multi-chapter range expansion (`1:1-999999:3`).
const MAX_CHAPTER_EXPANSION: u32 = 200;

/// Matches either bracketed `[[book::...]]` or bare `book::...` macros in prose.
///
/// Bracketed form captures everything inside `[[book:: ... ]]` (allowing quoted or
/// unquoted multi-word titles, comma-separated multi-book refs, multi-chapter ranges,
/// named chapters/sections, and space- or comma-separated versions).
/// Bare form matches a single-token/hyphenated book macro terminated by punctuation/whitespace.
static BOOK_MACRO_IN_PROSE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:\[\[book::([^\]]+)\]\]|book::((?:[A-Za-z0-9_-]+:)?(?:\x22[^\x22]+\x22|[A-Za-z0-9_-]+)(?:[ \t]+(?:\d+(?::[A-Za-z0-9,_-]+(?:-\d+:[A-Za-z0-9,_-]+)?)?|[A-Za-z0-9_-]+:[A-Za-z0-9,_-]+))?(?:[ \t]*\|[ \t]*[A-Za-z0-9_-]+(?:[ \t]*,[ \t]*[A-Za-z0-9_-]+)*)?))",
    )
    .expect("Invalid book wikilink regex")
});

/// Parsed book wikilink reference
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookReference {
    /// Canonical `book::...` macro string (kept in sync by `with_*` builders)
    pub raw: String,
    /// Collection identifier (`C` tag, normalized) - e.g., `"bible"`
    pub collection: Option<String>,
    /// Title identifier (`T` tag, normalized, mandatory) - e.g., `"genesis"`, `"song-of-solomon"`
    pub title: String,
    /// Chapter identifier (`c` tag, normalized) - e.g., `"2"`, `"introduction"`, `"act-iii"`
    pub chapter: Option<String>,
    /// Expanded section identifiers (`s` tags, normalized) - e.g., `["4", "5", "6"]` or `["preface"]`
    pub sections: Vec<String>,
    /// Primary version/edition (`v` tag, normalized) - e.g., `"kjv"`
    pub version: Option<String>,
    /// All versions when space-separated multi-versions are supplied (`| kjv drb`)
    #[serde(default)]
    pub versions: Vec<String>,
}

impl BookReference {
    /// Create a new `BookReference` (normalizing the title via NIP-54 rules)
    pub fn new(title: &str) -> Self {
        let norm_title = normalize_field(title);
        let mut r = Self {
            raw: String::new(),
            collection: None,
            title: norm_title,
            chapter: None,
            sections: Vec::new(),
            version: None,
            versions: Vec::new(),
        };
        r.refresh_raw();
        r
    }

    /// Set collection and refresh `raw`
    pub fn with_collection(mut self, collection: &str) -> Self {
        let norm = normalize_field(collection);
        self.collection = if norm.is_empty() { None } else { Some(norm) };
        self.refresh_raw();
        self
    }

    /// Set chapter and refresh `raw`
    pub fn with_chapter(mut self, chapter: &str) -> Self {
        let norm = normalize_field(chapter);
        self.chapter = if norm.is_empty() { None } else { Some(norm) };
        self.refresh_raw();
        self
    }

    /// Add section (or section range like `"4-9"`) and refresh `raw`
    pub fn with_section(mut self, section: &str) -> Self {
        let expanded = parse_section_range(section);
        if expanded.is_empty() {
            let norm = normalize_field(section);
            if !norm.is_empty() {
                self.sections.push(norm);
            }
        } else {
            self.sections.extend(expanded);
        }
        self.refresh_raw();
        self
    }

    /// Set primary version (and sync `versions`) and refresh `raw`
    pub fn with_version(mut self, version: &str) -> Self {
        let list: Vec<String> = version
            .split(|c: char| c.is_whitespace() || c == ',')
            .map(normalize_field)
            .filter(|v| !v.is_empty())
            .collect();
        self.version = list.first().cloned();
        self.versions = list;
        self.refresh_raw();
        self
    }

    /// Rebuild the canonical `book::...` macro string from current fields
    pub fn to_macro(&self) -> String {
        let compact_sections = format_compact_sections(&self.sections);
        let mut out = String::from("book::");
        if let Some(ref c) = self.collection {
            out.push_str(c);
            out.push(':');
        }
        out.push_str(&self.title);
        if let Some(ref ch) = self.chapter {
            out.push(' ');
            out.push_str(ch);
            if !compact_sections.is_empty() {
                out.push(':');
                out.push_str(&compact_sections);
            }
        } else if !compact_sections.is_empty() {
            out.push(':');
            out.push_str(&compact_sections);
        }
        if !self.versions.is_empty() {
            out.push_str(" | ");
            out.push_str(&self.versions.join(" "));
        } else if let Some(ref v) = self.version {
            out.push_str(" | ");
            out.push_str(v);
        }
        out
    }

    fn refresh_raw(&mut self) {
        self.raw = self.to_macro();
    }

    /// Generate human-readable compact display text (e.g. `"Genesis 2:4-9 (KJV)"`)
    pub fn display_text(&self) -> String {
        let mut parts = Vec::new();
        parts.push(title_case_slug(&self.title));
        let compact_sections = format_compact_sections(&self.sections);
        if let Some(ref chapter) = self.chapter {
            let mut chapter_str = if chapter.chars().all(|c| c.is_ascii_digit()) {
                chapter.clone()
            } else {
                title_case_slug(chapter)
            };
            if !compact_sections.is_empty() {
                chapter_str.push(':');
                chapter_str.push_str(&compact_sections);
            }
            parts.push(chapter_str);
        } else if !compact_sections.is_empty() {
            parts.push(compact_sections);
        }
        if !self.versions.is_empty() {
            let v_disp = self
                .versions
                .iter()
                .map(|v| v.to_uppercase().replace('-', " "))
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!("({})", v_disp));
        } else if let Some(ref version) = self.version {
            parts.push(format!("({})", version.to_uppercase().replace('-', " ")));
        }
        parts.join(" ")
    }

    /// Convert to NKBIP-08 indexable Nostr tags
    pub fn to_tags(&self) -> Vec<Tag> {
        let mut tags = Vec::new();
        tags.push(Tag::custom(TAG_TITLE, vec![self.title.clone()]));
        if let Some(ref collection) = self.collection {
            tags.push(Tag::custom(TAG_COLLECTION, vec![collection.clone()]));
        }
        if let Some(ref chapter) = self.chapter {
            tags.push(Tag::custom(TAG_CHAPTER, vec![chapter.clone()]));
        }
        for section in &self.sections {
            tags.push(Tag::custom(TAG_SECTION, vec![section.clone()]));
        }
        if !self.versions.is_empty() {
            for version in &self.versions {
                tags.push(Tag::custom(TAG_VERSION, vec![version.clone()]));
            }
        } else if let Some(ref version) = self.version {
            tags.push(Tag::custom(TAG_VERSION, vec![version.clone()]));
        }
        tags
    }

    /// Build a Nostr filter for the referenced publication index (`30040`) or section (`30041`).
    ///
    /// Per NKBIP-08:
    /// - Book-only (no chapter, no sections) -> `Kind 30040` (`#T`, optional `#C`, `#v`)
    /// - Chapter-level (chapter, no sections) -> `[Kind 30040, Kind 30041]` (`#T`, `#c`, optional `#C`, `#v`)
    /// - Section-level (`!sections.is_empty()`) -> `Kind 30041` with `#s` tags!
    pub fn to_filter(&self, author_pubkey: Option<&str>) -> Filter {
        let mut filter = if !self.sections.is_empty() {
            Filter::new()
                .kind(Kind::Custom(30041))
                .custom_tags(
                    SingleLetterTag::from_char('s').unwrap(),
                    self.sections.clone(),
                )
        } else if self.chapter.is_some() {
            Filter::new().kinds([Kind::Custom(30040), Kind::Custom(30041)])
        } else {
            Filter::new().kind(Kind::Custom(30040))
        };

        filter = filter.custom_tag(SingleLetterTag::from_char('T').unwrap(), self.title.clone());
        if let Some(ref collection) = self.collection {
            filter = filter.custom_tag(
                SingleLetterTag::from_char('C').unwrap(),
                collection.clone(),
            );
        }
        if let Some(ref chapter) = self.chapter {
            filter = filter.custom_tag(SingleLetterTag::from_char('c').unwrap(), chapter.clone());
        }
        if !self.versions.is_empty() {
            filter = filter.custom_tags(
                SingleLetterTag::from_char('v').unwrap(),
                self.versions.clone(),
            );
        } else if let Some(ref version) = self.version {
            filter = filter.custom_tag(SingleLetterTag::from_char('v').unwrap(), version.clone());
        }
        if let Some(pubkey) = author_pubkey
            && let Ok(pk) = PublicKey::from_hex(pubkey)
        {
            filter = filter.author(pk);
        }
        filter
    }

    /// Convert to legacy URL query parameters (`T=...&C=...&c=...&s=...&v=...`)
    pub fn to_query_string(&self) -> String {
        let mut params = Vec::new();
        params.push(format!("T={}", urlencoding::encode(&self.title)));
        if let Some(ref collection) = self.collection {
            params.push(format!("C={}", urlencoding::encode(collection)));
        }
        if let Some(ref chapter) = self.chapter {
            params.push(format!("c={}", urlencoding::encode(chapter)));
        }
        for section in &self.sections {
            params.push(format!("s={}", urlencoding::encode(section)));
        }
        if !self.versions.is_empty() {
            for version in &self.versions {
                params.push(format!("v={}", urlencoding::encode(version)));
            }
        } else if let Some(ref version) = self.version {
            params.push(format!("v={}", urlencoding::encode(version)));
        }
        params.join("&")
    }

    /// Build the canonical in-app search href (`/publications/search?query=...`)
    pub fn search_href(&self) -> String {
        format!(
            "/publications/search?query={}",
            urlencoding::encode(&self.to_macro())
        )
    }
}

fn normalize_field(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    // Preserve `npub1...` verbatim if used as a version identifier per NKBIP-08
    if trimmed.to_ascii_lowercase().starts_with("npub1") {
        return trimmed.to_ascii_lowercase();
    }
    normalize_wiki_dtag(trimmed)
}

fn title_case_slug(slug: &str) -> String {
    slug.replace('-', " ")
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Compact contiguous numeric runs: `["4","5","6","7","8","9"]` -> `"4-9"`,
/// `["1","2","3","7"]` -> `"1-3,7"`, `["preface","1","2"]` -> `"preface,1-2"`.
fn format_compact_sections(sections: &[String]) -> String {
    if sections.is_empty() {
        return String::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < sections.len() {
        if let Ok(start) = sections[i].parse::<u32>() {
            let mut end = start;
            while i + 1 < sections.len() {
                if let Ok(next) = sections[i + 1].parse::<u32>()
                    && next == end.saturating_add(1)
                {
                    end = next;
                    i += 1;
                    continue;
                }
                break;
            }
            if end > start {
                out.push(format!("{}-{}", start, end));
            } else {
                out.push(start.to_string());
            }
        } else {
            out.push(sections[i].clone());
        }
        i += 1;
    }
    out.join(",")
}

/// Parse one or more book references from a `[[book::...]]` or `book::...` macro string.
///
/// Per NKBIP-08:
/// - Multiple books are separated by `, ` (comma + space), e.g.
///   `[[book::bible:gen 2:4-9, romans 1:1-10 | kjv]]`
/// - Trailing `| v1 v2` versions apply across the reference list.
/// - Collection prefix from the first item carries over to subsequent items that omit one.
pub fn parse_book_wikilinks(input: &str) -> Vec<BookReference> {
    let trimmed = input.trim();
    let inner = trimmed
        .strip_prefix("[[")
        .and_then(|s| s.strip_suffix("]]"))
        .unwrap_or(trimmed)
        .trim();
    let Some(body) = inner
        .strip_prefix("book::")
        .or_else(|| inner.strip_prefix("BOOK::"))
    else {
        return Vec::new();
    };
    parse_book_body(body)
}

/// Parse a single `book::` wikilink macro (returns the first reference if multi-book).
#[cfg(test)]
pub fn parse_book_wikilink(input: &str) -> Option<BookReference> {
    parse_book_wikilinks(input).into_iter().next()
}

fn parse_book_body(body: &str) -> Vec<BookReference> {
    let body = body.trim();
    if body.is_empty() {
        return Vec::new();
    }
    let (refs_part, versions_part) = match body.split_once('|') {
        Some((left, right)) => (left.trim(), Some(right.trim())),
        None => (body, None),
    };
    let versions: Vec<String> = versions_part
        .map(|v| {
            v.split(|c: char| c.is_whitespace() || c == ',')
                .map(normalize_field)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    // Per NKBIP-08: ", " (comma followed by whitespace) starts a new book reference,
    // while bare "," inside section lists ("1,3,5") stays within one reference.
    let segments = split_book_segments(refs_part);
    let mut results = Vec::new();
    let mut inherited_collection: Option<String> = None;

    for seg in segments {
        for mut book in parse_single_book_segment(seg, &inherited_collection, &versions) {
            if book.collection.is_some() && inherited_collection.is_none() {
                inherited_collection = book.collection.clone();
            }
            book.refresh_raw();
            results.push(book);
        }
    }
    results
}

fn split_book_segments(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_quotes = false;
    let mut start = 0;
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes && bytes.get(i + 1).is_some_and(|b| b.is_ascii_whitespace()) => {
                let seg = input[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Returns `true` when the trailing whitespace-delimited token of an unquoted
/// book reference is a chapter/section locator (e.g. `2:1`, `1:1-2:3`, `act-III:preface`,
/// `:preface`, `2`, `2-3`) rather than a word of a multi-word book title (`Song of Solomon`).
fn looks_like_chapter_or_section_token(token: &str) -> bool {
    !token.is_empty()
        && (token.contains(':') || token.chars().next().is_some_and(|c| c.is_ascii_digit()))
}

/// Split a chapter/section remainder into one or more `(chapter, sections)` specs,
/// handling single-chapter refs (`2:4-9`), multi-chapter ranges (`1:1-2:3`),
/// chapter-only refs (`2`), and section-only refs (`:preface`).
fn parse_chapter_section_specs(remainder: &str) -> Vec<(Option<String>, Vec<String>)> {
    let rem = remainder.trim();
    if rem.is_empty() {
        return vec![(None, Vec::new())];
    }
    if let Some(sec_only) = rem.strip_prefix(':') {
        return vec![(None, parse_section_range(sec_only))];
    }
    // Check for multi-chapter range `<start_ch>:<start_sec>-<end_ch>:<end_sec>` (e.g. `1:1-2:3`)
    if let Some(colon_first) = rem.find(':')
        && let Some(colon_last) = rem.rfind(':')
        && colon_first != colon_last
        && let Some(dash_rel) = rem[colon_first + 1..colon_last].rfind('-')
    {
        let dash_idx = colon_first + 1 + dash_rel;
        let left = rem[..dash_idx].trim();
        let right = rem[dash_idx + 1..].trim();
        if let (Some((start_ch_raw, start_sec_raw)), Some((end_ch_raw, end_sec_raw))) =
            (left.split_once(':'), right.split_once(':'))
        {
            let start_ch = normalize_field(start_ch_raw);
            let end_ch = normalize_field(end_ch_raw);
            if !start_ch.is_empty() && !end_ch.is_empty() {
                if start_ch == end_ch {
                    let combined = format!("{}-{}", start_sec_raw.trim(), end_sec_raw.trim());
                    return vec![(Some(start_ch), parse_section_range(&combined))];
                }
                if let (Ok(sc), Ok(ec)) = (start_ch.parse::<u32>(), end_ch.parse::<u32>())
                    && ec > sc
                    && ec.saturating_sub(sc) < MAX_CHAPTER_EXPANSION
                {
                    let mut out = Vec::new();
                    out.push((Some(sc.to_string()), parse_section_range(start_sec_raw)));
                    for mid in (sc + 1)..ec {
                        out.push((Some(mid.to_string()), Vec::new()));
                    }
                    let end_sections = if let Ok(end_sec_num) = end_sec_raw.trim().parse::<u32>()
                        && (1..=MAX_SECTION_EXPANSION).contains(&end_sec_num)
                    {
                        (1..=end_sec_num).map(|n| n.to_string()).collect()
                    } else {
                        parse_section_range(end_sec_raw)
                    };
                    out.push((Some(ec.to_string()), end_sections));
                    return out;
                }
                return vec![
                    (Some(start_ch), parse_section_range(start_sec_raw)),
                    (Some(end_ch), parse_section_range(end_sec_raw)),
                ];
            }
        }
    }

    if let Some((ch_raw, sec_raw)) = rem.split_once(':') {
        let norm_ch = normalize_field(ch_raw);
        let chapter = (!norm_ch.is_empty()).then_some(norm_ch);
        return vec![(chapter, parse_section_range(sec_raw))];
    }

    let norm_ch = normalize_field(rem);
    let chapter = (!norm_ch.is_empty()).then_some(norm_ch);
    vec![(chapter, Vec::new())]
}

fn parse_single_book_segment(
    seg: &str,
    inherited_collection: &Option<String>,
    versions: &[String],
) -> Vec<BookReference> {
    let mut rest = seg.trim();
    if rest.is_empty() {
        return Vec::new();
    }

    // 1. Optional collection prefix: `<collection>:<title>` (only when ':' appears before whitespace and outside quotes)
    let mut collection = None;
    if !rest.starts_with('"')
        && let Some(colon_idx) = rest.find(':')
    {
        let before_colon = &rest[..colon_idx];
        if !before_colon.is_empty()
            && !before_colon.chars().any(char::is_whitespace)
            && !before_colon.contains('"')
        {
            let after_colon = &rest[colon_idx + 1..];
            // Distinguish `collection:title` from `title:section` (where after_colon starts with digits/range)
            let looks_like_section_only = after_colon
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit());
            if !looks_like_section_only && !after_colon.is_empty() {
                let norm_col = normalize_field(before_colon);
                if !norm_col.is_empty() {
                    collection = Some(norm_col);
                    rest = after_colon.trim_start();
                }
            }
        }
    }
    if collection.is_none() {
        collection = inherited_collection.clone();
    }

    // 2. Title: either `"Quoted Title"` or unquoted (including multi-word titles like
    //    `Song of Solomon 2:1`, detected by peeling a trailing chapter/section token).
    let (title_raw, remainder) = if let Some(after_quote) = rest.strip_prefix('"') {
        let Some(end_quote) = after_quote.find('"') else {
            return Vec::new();
        };
        let t = &after_quote[..end_quote];
        let rem = after_quote[end_quote + 1..].trim();
        (t, rem)
    } else if let Some(last_ws) = rest.rfind(char::is_whitespace) {
        let tail = rest[last_ws..].trim();
        if looks_like_chapter_or_section_token(tail) {
            (rest[..last_ws].trim_end(), tail)
        } else {
            (rest, "")
        }
    } else {
        (rest, "")
    };

    // Handle `title:section` without chapter (e.g. `book::essay:1-3`)
    let (title_str, inline_sections) = if !rest.starts_with('"') && remainder.is_empty() {
        if let Some((t, s)) = title_raw.split_once(':') {
            (t, Some(s))
        } else {
            (title_raw, None)
        }
    } else {
        (title_raw, None)
    };

    let title = normalize_field(title_str);
    if title.is_empty() {
        return Vec::new();
    }

    // 3. Optional chapter and/or `:sections` (including multi-chapter ranges like `1:1-2:3`)
    if let Some(sec_str) = inline_sections {
        return vec![BookReference {
            raw: String::new(),
            collection,
            title,
            chapter: None,
            sections: parse_section_range(sec_str),
            version: versions.first().cloned(),
            versions: versions.to_vec(),
        }];
    }

    parse_chapter_section_specs(remainder)
        .into_iter()
        .map(|(chapter, sections)| BookReference {
            raw: String::new(),
            collection: collection.clone(),
            title: title.clone(),
            chapter,
            sections,
            version: versions.first().cloned(),
            versions: versions.to_vec(),
        })
        .collect()
}

/// Parse section range string into individual section identifiers.
///
/// Supports numeric ranges (`"4-9"` -> `["4".."9"]`), comma lists (`"1,3,5"`),
/// mixed numeric ranges (`"1-3,7"`), and named sections (`"preface"`, `"appendix-a"`).
/// Ranges wider than [`MAX_SECTION_EXPANSION`] are dropped whole.
fn parse_section_range(input: &str) -> Vec<String> {
    let mut sections = Vec::new();
    for part in input.split(',') {
        if sections.len() >= MAX_SECTION_EXPANSION as usize {
            break;
        }
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = part.split_once('-')
            && let (Ok(start), Ok(end)) = (start_s.trim().parse::<u32>(), end_s.trim().parse::<u32>())
        {
            if end >= start && end.saturating_sub(start) < MAX_SECTION_EXPANSION {
                for i in start..=end {
                    if sections.len() >= MAX_SECTION_EXPANSION as usize {
                        break;
                    }
                    sections.push(i.to_string());
                }
            }
        } else if part.parse::<u32>().is_ok() {
            sections.push(part.to_string());
        } else {
            let norm = normalize_field(part);
            if !norm.is_empty() {
                sections.push(norm);
            }
        }
    }
    sections
}

/// Extract all `book::` wikilinks from content (both bracketed `[[book::...]]` and bare `book::...`).
pub fn extract_book_wikilinks(content: &str) -> Vec<BookReference> {
    let mut refs = Vec::new();
    for caps in BOOK_MACRO_IN_PROSE_REGEX.captures_iter(content) {
        if let Some(body) = caps.get(1).or_else(|| caps.get(2)).map(|m| m.as_str()) {
            refs.extend(parse_book_body(body));
        }
    }
    refs
}

/// Split raw unescaped prose into alternating plain slices (`false`) and rendered `book::` HTML (`true`).
pub(crate) fn split_book_wikilinks_segments<'a>(
    text: &'a str,
    out: &mut Vec<(bool, std::borrow::Cow<'a, str>)>,
) {
    let mut last = 0usize;
    for caps in BOOK_MACRO_IN_PROSE_REGEX.captures_iter(text) {
        let Some(m) = caps.get(0) else {
            continue;
        };
        let Some(body) = caps.get(1).or_else(|| caps.get(2)).map(|c| c.as_str()) else {
            continue;
        };
        let refs = parse_book_body(body);
        if refs.is_empty() {
            continue;
        }
        if m.start() > last {
            out.push((false, std::borrow::Cow::Borrowed(&text[last..m.start()])));
        }
        let html = refs
            .iter()
            .map(|r| {
                format!(
                    r#"<a href="{}" class="book-wikilink" title="{}">{}</a>"#,
                    html_escape(&r.search_href()),
                    html_escape(&r.to_macro()),
                    html_escape(&r.display_text()),
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push((true, std::borrow::Cow::Owned(html)));
        last = m.end();
    }
    if last < text.len() {
        out.push((false, std::borrow::Cow::Borrowed(&text[last..])));
    }
}

/// Render `book::` wikilinks in content to clickable HTML using a single-pass regex replacement
/// (eliminating `.replace()` prefix corruption and routing to `/publications/search?query=...`).
pub fn render_book_wikilinks(content: &str) -> String {
    BOOK_MACRO_IN_PROSE_REGEX
        .replace_all(content, |caps: &regex::Captures| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let Some(body) = caps.get(1).or_else(|| caps.get(2)).map(|m| m.as_str()) else {
                return full.to_string();
            };
            let refs = parse_book_body(body);
            if refs.is_empty() {
                return full.to_string();
            }
            refs.iter()
                .map(|r| {
                    format!(
                        r#"<a href="{}" class="book-wikilink" title="{}">{}</a>"#,
                        html_escape(&r.search_href()),
                        html_escape(&r.to_macro()),
                        html_escape(&r.display_text()),
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .into_owned()
}

/// Extract `BookReference` from NKBIP-08 event tags
pub fn extract_book_reference_from_tags(tags: &[Tag]) -> Option<BookReference> {
    let mut title: Option<String> = None;
    let mut collection: Option<String> = None;
    let mut chapter: Option<String> = None;
    let mut sections: Vec<String> = Vec::new();
    let mut versions: Vec<String> = Vec::new();
    for tag in tags {
        let slice = tag.as_slice();
        match slice.first().map(|s| s.as_str()) {
            Some("T") => {
                if title.is_none() {
                    title = slice.get(1).map(|s| normalize_field(s)).filter(|s| !s.is_empty());
                }
            }
            Some("C") => {
                if collection.is_none() {
                    collection = slice.get(1).map(|s| normalize_field(s)).filter(|s| !s.is_empty());
                }
            }
            Some("c") => {
                if chapter.is_none() {
                    chapter = slice.get(1).map(|s| normalize_field(s)).filter(|s| !s.is_empty());
                }
            }
            Some("s") => {
                if let Some(s) = slice.get(1).map(|s| normalize_field(s)).filter(|s| !s.is_empty()) {
                    sections.push(s);
                }
            }
            Some("v") => {
                if let Some(v) = slice.get(1).map(|s| normalize_field(s)).filter(|s| !s.is_empty()) {
                    versions.push(v);
                }
            }
            _ => {}
        }
    }
    title.map(|t| {
        let mut book = BookReference {
            raw: String::new(),
            title: t,
            collection,
            chapter,
            sections,
            version: versions.first().cloned(),
            versions,
        };
        book.refresh_raw();
        book
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_and_bracketed_book() {
        let r1 = parse_book_wikilink("book::genesis").unwrap();
        assert_eq!(r1.title, "genesis");
        assert_eq!(r1.raw, "book::genesis");

        let r2 = parse_book_wikilink("[[book::bible:genesis 2:4-9 | kjv]]").unwrap();
        assert_eq!(r2.collection.as_deref(), Some("bible"));
        assert_eq!(r2.title, "genesis");
        assert_eq!(r2.chapter.as_deref(), Some("2"));
        assert_eq!(r2.sections, vec!["4", "5", "6", "7", "8", "9"]);
        assert_eq!(r2.version.as_deref(), Some("kjv"));
        assert_eq!(r2.display_text(), "Genesis 2:4-9 (KJV)");
        assert_eq!(r2.to_macro(), "book::bible:genesis 2:4-9 | kjv");
    }

    #[test]
    fn test_parse_quoted_title_named_chapter_and_multi_version() {
        let r = parse_book_wikilink(r#"[[book::bible:"Song of Solomon" 1:1-3 | KJV DRB]]"#).unwrap();
        assert_eq!(r.collection.as_deref(), Some("bible"));
        assert_eq!(r.title, "song-of-solomon");
        assert_eq!(r.chapter.as_deref(), Some("1"));
        assert_eq!(r.sections, vec!["1", "2", "3"]);
        assert_eq!(r.version.as_deref(), Some("kjv"));
        assert_eq!(r.versions, vec!["kjv", "drb"]);
        assert_eq!(r.display_text(), "Song Of Solomon 1:1-3 (KJV, DRB)");

        let named = parse_book_wikilink("[[book::hamlet act-III:preface]]").unwrap();
        assert_eq!(named.title, "hamlet");
        assert_eq!(named.chapter.as_deref(), Some("act-iii"));
        assert_eq!(named.sections, vec!["preface"]);
    }

    #[test]
    fn test_parse_multi_book_reference() {
        let refs = parse_book_wikilinks("[[book::bible:gen 2:4-9, romans 1:1-2 | kjv]]");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].collection.as_deref(), Some("bible"));
        assert_eq!(refs[0].title, "gen");
        assert_eq!(refs[0].chapter.as_deref(), Some("2"));
        assert_eq!(refs[0].version.as_deref(), Some("kjv"));
        assert_eq!(refs[1].collection.as_deref(), Some("bible"));
        assert_eq!(refs[1].title, "romans");
        assert_eq!(refs[1].chapter.as_deref(), Some("1"));
        assert_eq!(refs[1].sections, vec!["1", "2"]);
        assert_eq!(refs[1].version.as_deref(), Some("kjv"));
    }

    #[test]
    fn test_builders_refresh_raw() {
        let reference = BookReference::new("genesis")
            .with_collection("bible")
            .with_chapter("2")
            .with_section("4-9")
            .with_version("kjv");
        assert_eq!(reference.raw, "book::bible:genesis 2:4-9 | kjv");
        assert_eq!(reference.display_text(), "Genesis 2:4-9 (KJV)");
    }

    #[test]
    fn test_to_filter_kinds_and_section_tags() {
        let book_only = BookReference::new("genesis");
        let f_book = book_only.to_filter(None);
        assert_eq!(f_book.kinds.as_ref().unwrap().len(), 1);
        assert!(f_book.kinds.as_ref().unwrap().contains(&Kind::Custom(30040)));

        let with_section = BookReference::new("genesis")
            .with_chapter("2")
            .with_section("4-5");
        let f_sec = with_section.to_filter(None);
        assert!(f_sec.kinds.as_ref().unwrap().contains(&Kind::Custom(30041)));
        let s_vals = f_sec
            .generic_tags
            .get(&SingleLetterTag::from_char('s').unwrap())
            .expect("#s tags must be set");
        assert!(s_vals.contains("4"));
        assert!(s_vals.contains("5"));
    }

    #[test]
    fn test_render_book_wikilinks_no_prefix_corruption_and_plural_route() {
        let content = "Compare book::genesis and book::genesis 2:4-9 | kjv and [[book::jane-eyre 21:8]].";
        let rendered = render_book_wikilinks(content);
        assert!(rendered.contains(r#"href="/publications/search?query=book%3A%3Agenesis""#));
        assert!(rendered.contains("Genesis 2:4-9 (KJV)"));
        assert!(rendered.contains("Jane Eyre 21:8"));
        assert!(!rendered.contains("/publication/search"));
        assert!(!rendered.contains("[["));
    }

    #[test]
    fn test_parse_section_range_caps_hostile_spans() {
        assert!(parse_section_range("1-5000").is_empty());
        assert!(parse_section_range("1-4294967295").is_empty());
        assert_eq!(parse_section_range("1-1001").len(), 1001);
        assert!(parse_section_range("1-1002").is_empty());
        let many = vec!["1"; 5000].join(",");
        assert_eq!(parse_section_range(&many).len(), 1001);
        assert_eq!(
            parse_section_range("4-9,1-5000,12"),
            vec!["4", "5", "6", "7", "8", "9", "12"]
        );
    }

    #[test]
    fn test_invalid_book_wikilink() {
        assert!(parse_book_wikilink("not a book link").is_none());
        assert!(parse_book_wikilink("book::").is_none());
    }

    #[test]
    fn test_parse_unquoted_multi_word_title_comma_versions_and_multi_chapter_range() {
        // Unquoted multi-word title
        let r = parse_book_wikilink("[[book::Song of Solomon 2:1]]").unwrap();
        assert_eq!(r.title, "song-of-solomon");
        assert_eq!(r.chapter.as_deref(), Some("2"));
        assert_eq!(r.sections, vec!["1"]);

        // Comma-separated versions + collection + unquoted multi-word title
        let r2 = parse_book_wikilink("[[book::bible:Song of Solomon 2:1-3 | KJV, NIV]]").unwrap();
        assert_eq!(r2.collection.as_deref(), Some("bible"));
        assert_eq!(r2.title, "song-of-solomon");
        assert_eq!(r2.chapter.as_deref(), Some("2"));
        assert_eq!(r2.sections, vec!["1", "2", "3"]);
        assert_eq!(r2.version.as_deref(), Some("kjv"));
        assert_eq!(r2.versions, vec!["kjv", "niv"]);

        // Multi-chapter reference `1:1-2:3`
        let refs = parse_book_wikilinks("[[book::bible:Genesis 1:1-2:3 | KJV, NIV]]");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].collection.as_deref(), Some("bible"));
        assert_eq!(refs[0].title, "genesis");
        assert_eq!(refs[0].chapter.as_deref(), Some("1"));
        assert_eq!(refs[0].sections, vec!["1"]);
        assert_eq!(refs[0].versions, vec!["kjv", "niv"]);
        assert_eq!(refs[1].collection.as_deref(), Some("bible"));
        assert_eq!(refs[1].title, "genesis");
        assert_eq!(refs[1].chapter.as_deref(), Some("2"));
        assert_eq!(refs[1].sections, vec!["1", "2", "3"]);
        assert_eq!(refs[1].versions, vec!["kjv", "niv"]);

        // 3-chapter span `1:5-3:2` includes whole middle chapter 2
        let span3 = parse_book_wikilinks("[[book::John 1:5-3:2]]");
        assert_eq!(span3.len(), 3);
        assert_eq!(span3[0].chapter.as_deref(), Some("1"));
        assert_eq!(span3[0].sections, vec!["5"]);
        assert_eq!(span3[1].chapter.as_deref(), Some("2"));
        assert!(span3[1].sections.is_empty());
        assert_eq!(span3[2].chapter.as_deref(), Some("3"));
        assert_eq!(span3[2].sections, vec!["1", "2"]);
    }
}
