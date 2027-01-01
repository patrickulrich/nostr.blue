//! NIP-54 Wiki Utilities
//!
//! Handles parsing, ranking, normalization, and wikilink extraction/rendering
//! for NIP-54 wiki events:
//! - Kind 30818: Wiki Article (addressable)
//! - Kind 818: Merge Request (regular)
//! - Kind 30819: Wiki Redirect (addressable)
//! - Kind 10101: Good Wiki Authors (replaceable)
//! - Kind 10102: Good Wiki Relays (replaceable)
use crate::sort::CompactSortExt;
use crate::event::{build_naddr, tag_value};
use crate::format::html_escape;
use crate::nkbips::nkbip06::{extract_mime_from_event, NostrMimeType};
use nostr::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::LazyLock;

/// Wiki article event kind (addressable)
pub const KIND_WIKI_ARTICLE: u16 = 30818;
/// Merge request event kind (regular)
pub const KIND_MERGE_REQUEST: u16 = 818;
/// Wiki redirect event kind (addressable)
pub const KIND_WIKI_REDIRECT: u16 = 30819;
/// Good wiki authors list (replaceable, NIP-54)
pub const KIND_GOOD_WIKI_AUTHORS: u16 = 10101;
/// Good wiki relays list (replaceable, NIP-54)
pub const KIND_GOOD_WIKI_RELAYS: u16 = 10102;

/// A parsed wikilink from content
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WikiLink {
    /// The raw matched text including brackets or macro wrapper
    pub raw: String,
    /// The target page identifier (normalized d-tag)
    pub target: String,
    /// The display text (if different from target)
    pub display: Option<String>,
}

impl WikiLink {
    /// Get the display text, falling back to target if not specified
    pub fn display_text(&self) -> &str {
        self.display.as_deref().unwrap_or(&self.target)
    }
}

/// Paired `a` / `e` provenance reference carrying a NIP-54 marker (`fork` or `defer`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiTagRef {
    /// Addressable coordinate from `["a", "<kind>:<pubkey>:<d>", "<relay>", "<marker>"]`
    pub address: Option<String>,
    /// Event ID from `["e", "<event_id>", "<relay>", "<marker>"]`
    pub event_id: Option<String>,
    /// Optional relay hint from index 2
    pub relay_hint: Option<String>,
}

impl WikiTagRef {
    /// Returns the preferred identifier (`a` coordinate if present, else `e` event id).
    pub fn primary(&self) -> Option<&str> {
        self.address.as_deref().or(self.event_id.as_deref())
    }
}

/// Normalize a string to a valid NIP-54 wiki `d` tag.
///
/// Per NIP-54 (`d` tag normalization rules):
/// - All letters with uppercase/lowercase variants MUST be converted to lowercase.
/// - Whitespace MUST be converted to `-`.
/// - Punctuation and symbols SHOULD be removed.
/// - Multiple consecutive `-` SHOULD be collapsed to a single `-`.
/// - Leading and trailing `-` SHOULD be removed.
/// - Non-ASCII letters (Japanese, Chinese, Arabic, Cyrillic, etc.) MUST be preserved.
/// - Numbers MUST be preserved.
pub fn normalize_wiki_dtag(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = true; // suppresses leading '-'
    for ch in input.chars().flat_map(char::to_lowercase) {
        if ch.is_alphabetic() || ch.is_numeric() {
            out.push(ch);
            prev_dash = false;
        } else if (ch.is_whitespace() || ch == '-') && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        // Other punctuation and symbols are stripped without inserting a dash.
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Check if a string is already a valid normalized NIP-54 wiki `d` tag.
pub fn is_normalized_dtag(input: &str) -> bool {
    if input.is_empty() || input.starts_with('-') || input.ends_with('-') {
        return false;
    }
    let mut prev_dash = false;
    for c in input.chars() {
        if c == '-' {
            if prev_dash {
                return false;
            }
            prev_dash = true;
        } else if c.is_numeric() {
            prev_dash = false;
        } else if c.is_alphabetic() {
            // Accept lowercase cased letters and caseless scripts (CJK, Arabic, etc.),
            // while rejecting any uppercase variant (including multi-char lowercase forms).
            let mut lower = c.to_lowercase();
            if lower.next() != Some(c) || lower.next().is_some() {
                return false;
            }
            prev_dash = false;
        } else {
            return false;
        }
    }
    true
}

static WIKILINK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]").expect("Invalid wikilink regex")
});

static ASCIIDOC_WIKILINK_MACRO_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"link:wikilink:([^\[\s]+)\[([^\]]*)\]").expect("Invalid asciidoc wikilink regex")
});

/// Returns true if a `[[...]]` inner target belongs to another NKBIP macro
/// (`citation::...` or `book::...`) and MUST NOT be parsed as a NIP-54 wikilink.
fn is_non_wiki_macro(target_raw: &str) -> bool {
    let trimmed = target_raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("citation::") || lower.starts_with("book::")
}

/// Strip optional `w:` or `d:` wikilink namespace prefixes used by some AsciiDoc tools.
fn strip_wikilink_prefix(target_raw: &str) -> &str {
    let trimmed = target_raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("w:")
        .or_else(|| trimmed.strip_prefix("W:"))
        .or_else(|| trimmed.strip_prefix("d:"))
        .or_else(|| trimmed.strip_prefix("D:"))
    {
        rest.trim()
    } else {
        trimmed
    }
}

/// Extract all wikilinks from content.
///
/// Supports:
/// 1. `[[Target Page]]` -> links to `"target-page"`, displays `"Target Page"`
/// 2. `[[target page|see this]]` -> links to `"target-page"`, displays `"see this"`
/// 3. `[[w:Target Page]]` / `[[d:Target Page|see this]]`
/// 4. AsciiDoc `link:wikilink:target-page[Display Text]`
///
/// Explicitly skips `[[citation::...]]` and `[[book::...]]` macros.
pub fn extract_wikilinks(content: &str) -> Vec<WikiLink> {
    let mut links = Vec::new();
    for cap in WIKILINK_REGEX.captures_iter(content) {
        let raw = cap
            .get(0)
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
        let target_raw = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        if is_non_wiki_macro(target_raw) {
            continue;
        }
        let stripped = strip_wikilink_prefix(target_raw);
        let target = normalize_wiki_dtag(stripped);
        if target.is_empty() {
            continue;
        }
        let display = cap.get(2).map(|m| m.as_str().trim().to_string());
        links.push(WikiLink {
            raw,
            target,
            display,
        });
    }
    for cap in ASCIIDOC_WIKILINK_MACRO_REGEX.captures_iter(content) {
        let raw = cap
            .get(0)
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
        let target_raw = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let target = normalize_wiki_dtag(target_raw);
        if target.is_empty() {
            continue;
        }
        let display_raw = cap.get(2).map(|m| m.as_str().trim()).unwrap_or("");
        let display = if display_raw.is_empty() {
            None
        } else {
            Some(display_raw.to_string())
        };
        links.push(WikiLink {
            raw,
            target,
            display,
        });
    }
    links
}

/// Convert wikilinks to Nostr tags for publishing (`["w", "<normalized-target>"]`).
pub fn wikilinks_to_tags(links: &[WikiLink]) -> Vec<Tag> {
    let mut seen = HashSet::new();
    links
        .iter()
        .filter_map(|link| {
            if !link.target.is_empty() && seen.insert(&link.target) {
                Some(Tag::custom("w", vec![link.target.clone()]))
            } else {
                None
            }
        })
        .collect()
}

/// Build the canonical `/wiki/<slug>` href, optionally carrying `?prefer=<npub>`
/// for preferred-author tie-breaking without hard-locking to a single author URL.
pub fn wiki_href(target_slug: &str, preferred_author_npub: Option<&str>) -> String {
    match preferred_author_npub.map(str::trim).filter(|s| !s.is_empty()) {
        Some(npub) => format!(
            "/wiki/{}?prefer={}",
            urlencoding::encode(target_slug),
            urlencoding::encode(npub)
        ),
        None => format!("/wiki/{}", urlencoding::encode(target_slug)),
    }
}

/// Split raw unescaped prose into alternating plain slices (`false`) and rendered wikilink HTML (`true`).
pub(crate) fn split_wikilinks_segments<'a>(
    text: &'a str,
    preferred_author_npub: Option<&str>,
    out: &mut Vec<(bool, std::borrow::Cow<'a, str>)>,
) {
    let mut step1: Vec<(bool, std::borrow::Cow<'a, str>)> = Vec::new();
    let mut last = 0usize;
    for caps in WIKILINK_REGEX.captures_iter(text) {
        let Some(m) = caps.get(0) else {
            continue;
        };
        let target_raw = caps.get(1).map(|c| c.as_str()).unwrap_or("");
        if is_non_wiki_macro(target_raw) {
            continue;
        }
        let stripped = strip_wikilink_prefix(target_raw);
        let target = normalize_wiki_dtag(stripped);
        if target.is_empty() {
            continue;
        }
        let display = caps
            .get(2)
            .map(|c| c.as_str().trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(stripped);
        let href = wiki_href(&target, preferred_author_npub);
        if m.start() > last {
            step1.push((false, std::borrow::Cow::Borrowed(&text[last..m.start()])));
        }
        step1.push((
            true,
            std::borrow::Cow::Owned(format!(
                r#"<a href="{}" class="wikilink" data-target="{}">{}</a>"#,
                html_escape(&href),
                html_escape(&target),
                html_escape(display),
            )),
        ));
        last = m.end();
    }
    if last < text.len() {
        step1.push((false, std::borrow::Cow::Borrowed(&text[last..])));
    }

    for (is_html, seg) in step1 {
        if is_html {
            out.push((true, seg));
            continue;
        }
        let s = match seg {
            std::borrow::Cow::Borrowed(b) => b,
            std::borrow::Cow::Owned(_) => unreachable!(),
        };
        let mut last2 = 0usize;
        for caps in ASCIIDOC_WIKILINK_MACRO_REGEX.captures_iter(s) {
            let Some(m) = caps.get(0) else {
                continue;
            };
            let target_raw = caps.get(1).map(|c| c.as_str()).unwrap_or("");
            let target = normalize_wiki_dtag(target_raw);
            if target.is_empty() {
                continue;
            }
            let display = caps
                .get(2)
                .map(|c| c.as_str().trim())
                .filter(|d| !d.is_empty())
                .unwrap_or(target_raw);
            let href = wiki_href(&target, preferred_author_npub);
            if m.start() > last2 {
                out.push((false, std::borrow::Cow::Borrowed(&s[last2..m.start()])));
            }
            out.push((
                true,
                std::borrow::Cow::Owned(format!(
                    r#"<a href="{}" class="wikilink" data-target="{}">{}</a>"#,
                    html_escape(&href),
                    html_escape(&target),
                    html_escape(display),
                )),
            ));
            last2 = m.end();
        }
        if last2 < s.len() {
            out.push((false, std::borrow::Cow::Borrowed(&s[last2..])));
        }
    }
}

/// Render wikilinks in content to clickable HTML links.
///
/// Routes all wikilinks to `/wiki/<slug>` (or `/wiki/<slug>?prefer=<npub>` when
/// `preferred_author_npub` is supplied) so clicking a link always resolves to the
/// best available version even if the current article's author has not written
/// the target page.
///
/// Leaves `[[citation::...]]` and `[[book::...]]` untouched.
pub fn render_wikilinks_to_html(content: &str, preferred_author_npub: Option<&str>) -> String {
    let step1 = WIKILINK_REGEX.replace_all(content, |caps: &regex::Captures| {
        let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
        let target_raw = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        if is_non_wiki_macro(target_raw) {
            return full.to_string();
        }
        let stripped = strip_wikilink_prefix(target_raw);
        let target = normalize_wiki_dtag(stripped);
        if target.is_empty() {
            return full.to_string();
        }
        let display = caps
            .get(2)
            .map(|m| m.as_str().trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(stripped);
        let href = wiki_href(&target, preferred_author_npub);
        format!(
            r#"<a href="{}" class="wikilink" data-target="{}">{}</a>"#,
            html_escape(&href),
            html_escape(&target),
            html_escape(display),
        )
    });

    ASCIIDOC_WIKILINK_MACRO_REGEX
        .replace_all(&step1, |caps: &regex::Captures| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let target_raw = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let target = normalize_wiki_dtag(target_raw);
            if target.is_empty() {
                return full.to_string();
            }
            let display = caps
                .get(2)
                .map(|m| m.as_str().trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(target_raw);
            let href = wiki_href(&target, preferred_author_npub);
            format!(
                r#"<a href="{}" class="wikilink" data-target="{}">{}</a>"#,
                html_escape(&href),
                html_escape(&target),
                html_escape(display),
            )
        })
        .into_owned()
}

/// A wiki article parsed from a Kind 30818 event
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WikiArticle {
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Normalized identifier (d-tag)
    pub identifier: String,
    /// Display title (from title tag, or d-tag)
    pub title: String,
    /// Article summary (optional)
    pub summary: Option<String>,
    /// Article body (Djot, AsciiDoc, or Markdown)
    pub content: String,
    /// Forward wikilinks extracted from content (and `w` tags)
    pub forward_links: Vec<String>,
    /// Fork source coordinate or event ID (legacy shorthand; see `fork_ref` for full paired `a`/`e` + relay)
    pub fork_source: Option<String>,
    /// Defer target coordinate or event ID (legacy shorthand; see `defer_ref` for full paired `a`/`e` + relay)
    pub defer_to: Option<String>,
    /// Full NIP-54 `fork` provenance reference (`a` + `e` + relay hint)
    #[serde(default)]
    pub fork_ref: Option<WikiTagRef>,
    /// Full NIP-54 `defer` provenance reference (`a` + `e` + relay hint)
    #[serde(default)]
    pub defer_ref: Option<WikiTagRef>,
    /// Topic hashtags (`t` tags)
    #[serde(default)]
    pub topics: Vec<String>,
    /// Explicit wikilink target tags (`w` tags, normalized)
    #[serde(default)]
    pub wikilink_targets: Vec<String>,
    /// NKBIP-06 MIME metadata (`m` / `M` tags)
    #[serde(default)]
    pub mime_type: Option<NostrMimeType>,
    /// NIP-19 naddr
    pub naddr: String,
    /// Coordinate string: "30818:pubkey:identifier"
    pub coordinate: String,
    /// Created timestamp
    pub created_at: u64,
}

/// A wiki redirect parsed from a Kind 30819 event
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WikiRedirect {
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Source identifier (d-tag)
    pub from: String,
    /// Target identifier (from content or a-tag)
    pub to: String,
    /// Created timestamp
    pub created_at: u64,
}

/// A merge request parsed from a Kind 818 event
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WikiMergeRequest {
    /// Event ID (hex)
    pub event_id: String,
    /// Requester pubkey (hex)
    pub pubkey: String,
    /// Target article coordinate (a-tag)
    pub destination: String,
    /// Destination author pubkey
    pub destination_author: String,
    /// Source article event ID (e-tag with "source" marker)
    pub source_event_id: String,
    /// Base version event ID (optional, for diff)
    pub base_version: Option<String>,
    /// Request message/explanation
    pub content: String,
    /// Created timestamp
    pub created_at: u64,
}

/// Extract a leading AsciiDoc heading (`= Document Title`, `== Section Title`, etc.)
/// from `content`, skipping leading blank lines, `//` comment lines, and `:attr:`
/// document attribute preamble lines. Stops at the first non-preamble body line so
/// mid-article headings do not override a missing document title.
pub fn extract_asciidoc_heading_title(content: &str) -> Option<String> {
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("//")
            || (line.starts_with(':') && line[1..].contains(':'))
        {
            continue;
        }
        let eq_count = line.bytes().take_while(|&b| b == b'=').count();
        if (1..=6).contains(&eq_count) {
            let rest = &line[eq_count..];
            if rest.starts_with(' ') || rest.starts_with('\t') {
                let title = rest.trim().trim_end_matches('=').trim();
                if !title.is_empty() {
                    return Some(title.to_string());
                }
            }
        }
        break;
    }
    None
}

/// Parse a wiki article from a Kind 30818 event
pub fn parse_wiki_article(event: &Event) -> Result<WikiArticle, String> {
    if event.kind.as_u16() != KIND_WIKI_ARTICLE {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_WIKI_ARTICLE,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let identifier = tag_value(event, "d").ok_or("Missing required 'd' tag (identifier)")?;
    if !is_normalized_dtag(&identifier) {
        log::debug!("Wiki article d-tag is not normalized: {}", identifier);
    }
    let coordinate = format!("{}:{}:{}", KIND_WIKI_ARTICLE, pubkey, identifier);
    let naddr = build_wiki_naddr(&pubkey, &identifier).unwrap_or_default();
    let title = tag_value(event, "title")
        .filter(|t| !t.trim().is_empty())
        .or_else(|| extract_asciidoc_heading_title(&event.content))
        .unwrap_or_else(|| identifier.clone());
    let summary = tag_value(event, "summary").filter(|s| !s.trim().is_empty());

    let mut topics = Vec::new();
    let mut seen_topics = HashSet::new();
    let mut wikilink_targets = Vec::new();
    let mut seen_w = HashSet::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        match slice.first().map(|s| s.as_str()) {
            Some("t") => {
                if let Some(val) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    let lower = val.to_lowercase();
                    if seen_topics.insert(lower) {
                        topics.push(val.to_string());
                    }
                }
            }
            Some("w") => {
                if let Some(val) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    let norm = normalize_wiki_dtag(val);
                    if !norm.is_empty() && seen_w.insert(norm.clone()) {
                        wikilink_targets.push(norm);
                    }
                }
            }
            _ => {}
        }
    }

    let mut forward_links = Vec::new();
    let mut seen_forward = HashSet::new();
    for link in extract_wikilinks(&event.content) {
        if seen_forward.insert(link.target.clone()) {
            forward_links.push(link.target);
        }
    }
    for w in &wikilink_targets {
        if seen_forward.insert(w.clone()) {
            forward_links.push(w.clone());
        }
    }

    let fork_ref = extract_marker_ref(event, "fork");
    let defer_ref = extract_marker_ref(event, "defer");
    let fork_source = fork_ref.as_ref().and_then(|r| r.primary().map(str::to_string));
    let defer_to = defer_ref.as_ref().and_then(|r| r.primary().map(str::to_string));
    let mime_type = extract_mime_from_event(event);

    Ok(WikiArticle {
        event_id: event.id.to_hex(),
        pubkey,
        identifier,
        title,
        summary,
        content: event.content.clone(),
        forward_links,
        fork_source,
        defer_to,
        fork_ref,
        defer_ref,
        topics,
        wikilink_targets,
        mime_type,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
    })
}

/// Parse a wiki redirect from a Kind 30819 event
pub fn parse_wiki_redirect(event: &Event) -> Result<WikiRedirect, String> {
    if event.kind.as_u16() != KIND_WIKI_REDIRECT {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_WIKI_REDIRECT,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let from = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let normalized_content = normalize_wiki_dtag(&event.content);
    let to = if !normalized_content.is_empty() {
        normalized_content
    } else {
        tag_value(event, "a")
            .and_then(|coord| coord.split(':').next_back().map(normalize_wiki_dtag))
            .filter(|s| !s.is_empty())
            .ok_or("Missing redirect target")?
    };
    Ok(WikiRedirect {
        event_id: event.id.to_hex(),
        pubkey,
        from,
        to,
        created_at: event.created_at.as_secs(),
    })
}

/// Parse a merge request from a Kind 818 event
pub fn parse_merge_request(event: &Event) -> Result<WikiMergeRequest, String> {
    if event.kind.as_u16() != KIND_MERGE_REQUEST {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_MERGE_REQUEST,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let destination = tag_value(event, "a").ok_or("Missing required 'a' tag (destination)")?;
    let destination_author =
        tag_value(event, "p").ok_or("Missing required 'p' tag (destination author)")?;
    let source_event_id = get_tag_with_marker(event, "e", "source")
        .map(|(val, _)| val)
        .ok_or("Missing source event ID")?;
    let base_version = get_first_e_tag_without_marker(event);
    Ok(WikiMergeRequest {
        event_id: event.id.to_hex(),
        pubkey,
        destination,
        destination_author,
        source_event_id,
        base_version,
        content: event.content.clone(),
        created_at: event.created_at.as_secs(),
    })
}

/// Ranking signals for choosing the best author version of a wiki topic.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WikiVersionRank {
    /// Coordinate `"30818:<pubkey>:<d>"`
    pub coordinate: String,
    /// Author hex pubkey
    pub pubkey: String,
    /// Event creation timestamp (seconds)
    pub created_at: u64,
    /// Matches explicit `?prefer=<npub>` query hint
    pub is_preferred: bool,
    /// Authored by the currently signed-in user
    pub is_self: bool,
    /// Listed in NIP-54 kind 10101 "Good Wiki Authors"
    pub is_good_wiki_author: bool,
    /// Directly followed or in Web of Trust
    pub in_wot: bool,
    /// Net NIP-25 reaction score (`+` minus `-`)
    pub reaction_score: i64,
    /// Number of other versions deferring to this coordinate
    pub deferrals_in: u32,
    /// Whether this article itself carries a `defer` marker pointing elsewhere
    pub has_deferred_out: bool,
}

impl WikiVersionRank {
    /// Composite priority tier used for deterministic version sorting.
    ///
    /// Order (highest first):
    /// 1. Explicit `?prefer=<npub>` (unless deferred out)
    /// 2. Non-deferred preferred / self / good-wiki-author / WoT tier
    /// 3. Incoming deferrals + reaction score
    /// 4. Most recent `created_at`
    pub fn cmp_best(&self, other: &Self) -> Ordering {
        let self_score = self.priority_tuple();
        let other_score = other.priority_tuple();
        other_score
            .cmp(&self_score)
            .then_with(|| self.coordinate.cmp(&other.coordinate))
    }

    fn priority_tuple(&self) -> (u8, u8, u8, u8, u8, u32, i64, u64) {
        (
            u8::from(!self.has_deferred_out),
            u8::from(self.is_preferred),
            u8::from(self.is_self),
            u8::from(self.is_good_wiki_author),
            u8::from(self.in_wot),
            self.deferrals_in,
            self.reaction_score,
            self.created_at,
        )
    }
}

/// Sort candidate wiki versions from best to lowest priority using NIP-54 signals.
pub fn rank_wiki_versions(candidates: &mut [WikiVersionRank]) {
    candidates.sort_compact_by(WikiVersionRank::cmp_best);
}

/// Build a NIP-19 naddr for a wiki article
pub fn build_wiki_naddr(pubkey: &str, identifier: &str) -> Option<String> {
    build_naddr(KIND_WIKI_ARTICLE, pubkey, identifier)
}

/// Build a filter for backlinks (articles or publication sections linking to a target via `w` tag)
pub fn wiki_backlinks_filter(identifier: &str, limit: usize) -> Filter {
    let normalized = normalize_wiki_dtag(identifier);
    Filter::new()
        .kinds([Kind::Custom(KIND_WIKI_ARTICLE), Kind::Custom(30041)])
        .custom_tag(SingleLetterTag::from_char('w').unwrap(), normalized)
        .limit(limit)
}

/// Get tag value and optional relay hint with a specific NIP-54 marker.
///
/// Canonical NIP-54 format: `["a"|"e", "<value>", "<relay-hint>", "<marker>"]` (marker at index 3).
/// Also accepts the 3-element shorthand `["a"|"e", "<value>", "<marker>"]` when relay hint is omitted.
fn get_tag_with_marker(
    event: &Event,
    tag_name: &str,
    marker: &str,
) -> Option<(String, Option<String>)> {
    event.tags.iter().find_map(|t| {
        let slice = t.as_slice();
        if slice.first().map(|s| s.as_str()) != Some(tag_name) {
            return None;
        }
        let value = slice.get(1).filter(|s| !s.trim().is_empty())?;
        if slice.get(3).map(|s| s.as_str()) == Some(marker) {
            let relay = slice
                .get(2)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Some((value.clone(), relay))
        } else if slice.len() == 3 && slice.get(2).map(|s| s.as_str()) == Some(marker) {
            Some((value.clone(), None))
        } else {
            None
        }
    })
}

/// Extract paired `a` and `e` tags with a given NIP-54 marker (`"fork"` or `"defer"`).
fn extract_marker_ref(event: &Event, marker: &str) -> Option<WikiTagRef> {
    let a_match = get_tag_with_marker(event, "a", marker);
    let e_match = get_tag_with_marker(event, "e", marker);
    if a_match.is_none() && e_match.is_none() {
        return None;
    }
    let relay_hint = a_match
        .as_ref()
        .and_then(|(_, r)| r.clone())
        .or_else(|| e_match.as_ref().and_then(|(_, r)| r.clone()));
    Some(WikiTagRef {
        address: a_match.map(|(v, _)| v),
        event_id: e_match.map(|(v, _)| v),
        relay_hint,
    })
}

/// Get first e-tag that doesn't have the `"source"` marker at index 3 (or shorthand index 2).
fn get_first_e_tag_without_marker(event: &Event) -> Option<String> {
    event
        .tags
        .iter()
        .find(|t| {
            let slice = t.as_slice();
            slice.first().map(|s| s.as_str()) == Some("e")
                && slice.get(3).map(|s| s.as_str()) != Some("source")
                && !(slice.len() == 3 && slice.get(2).map(|s| s.as_str()) == Some("source"))
        })
        .and_then(|t| t.as_slice().get(1).map(|s| s.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_wiki_dtag() {
        assert_eq!(normalize_wiki_dtag("Wiki Article"), "wiki-article");
        assert_eq!(normalize_wiki_dtag("Hello World!"), "hello-world");
        assert_eq!(normalize_wiki_dtag("What's Up?"), "whats-up");
        assert_eq!(
            normalize_wiki_dtag("Bitcoin & Lightning"),
            "bitcoin-lightning"
        );
        assert_eq!(normalize_wiki_dtag("NIP-54"), "nip-54");
        assert_eq!(normalize_wiki_dtag("NKBIP-01"), "nkbip-01");
        assert_eq!(normalize_wiki_dtag("Article 1"), "article-1");
        assert_eq!(normalize_wiki_dtag("  Hello  World  "), "hello-world");
        assert_eq!(normalize_wiki_dtag("CamelCase"), "camelcase");
        assert_eq!(normalize_wiki_dtag("multiple---dashes"), "multiple-dashes");
        assert_eq!(normalize_wiki_dtag("123numbers456"), "123numbers456");
        assert_eq!(normalize_wiki_dtag("ウィキペディア"), "ウィキペディア");
        assert_eq!(normalize_wiki_dtag("Ñoño"), "ñoño");
        assert_eq!(normalize_wiki_dtag("Москва"), "москва");
        assert_eq!(normalize_wiki_dtag("日本語 Article"), "日本語-article");
    }

    #[test]
    fn test_is_normalized_dtag() {
        assert!(is_normalized_dtag("hello-world"));
        assert!(is_normalized_dtag("bitcoin"));
        assert!(is_normalized_dtag("nip-54"));
        assert!(is_normalized_dtag("article-1"));
        assert!(is_normalized_dtag("has123numbers"));
        assert!(is_normalized_dtag("ウィキペディア"));
        assert!(is_normalized_dtag("ñoño"));
        assert!(is_normalized_dtag("москва"));
        assert!(!is_normalized_dtag("-leading"));
        assert!(!is_normalized_dtag("trailing-"));
        assert!(!is_normalized_dtag("has--double"));
        assert!(!is_normalized_dtag("HasUppercase"));
        assert!(!is_normalized_dtag("Москва"));
        assert!(!is_normalized_dtag("whats'up"));
        assert!(!is_normalized_dtag(""));
    }

    #[test]
    fn test_extract_wikilinks_skips_citation_and_book_macros() {
        let content = "Check [[Bitcoin]], [[w:Nostr Protocol|Nostr]], [[d:NIP-54]], \
            link:wikilink:nkbip-06[NKBIP-06], [[book::bible:genesis 2:4-9 | kjv]], \
            and [[citation::end::nevent1abc123]].";
        let links = extract_wikilinks(content);
        assert_eq!(links.len(), 4);
        assert_eq!(links[0].target, "bitcoin");
        assert_eq!(links[0].display, None);
        assert_eq!(links[1].target, "nostr-protocol");
        assert_eq!(links[1].display, Some("Nostr".to_string()));
        assert_eq!(links[2].target, "nip-54");
        assert_eq!(links[3].target, "nkbip-06");
        assert_eq!(links[3].display, Some("NKBIP-06".to_string()));
    }

    #[test]
    fn test_render_wikilinks_to_html() {
        let content = "See [[NIP-54]] and [[citation::end::nevent1abc]] and [[book::genesis 1:1]].";
        let rendered = render_wikilinks_to_html(content, None);
        assert!(rendered.contains(r#"href="/wiki/nip-54""#));
        assert!(rendered.contains(">NIP-54</a>"));
        assert!(rendered.contains("[[citation::end::nevent1abc]]"));
        assert!(rendered.contains("[[book::genesis 1:1]]"));
    }

    #[test]
    fn test_render_wikilinks_to_html_with_preferred_author() {
        let content = "See [[Bitcoin]] and link:wikilink:lightning-network[LN].";
        let rendered = render_wikilinks_to_html(content, Some("npub1testauthor"));
        assert!(rendered.contains(r#"href="/wiki/bitcoin?prefer=npub1testauthor""#));
        assert!(rendered.contains(r#"href="/wiki/lightning-network?prefer=npub1testauthor""#));
        assert!(rendered.contains(">Bitcoin</a>"));
        assert!(rendered.contains(">LN</a>"));
    }

    #[test]
    fn test_parse_wiki_article_fork_defer_topics_and_mime() {
        let keys = Keys::generate();
        let event = EventBuilder::new(
            Kind::Custom(KIND_WIKI_ARTICLE),
            "See [[NKBIP-01]] and [[Lightning Network]].",
        )
        .tags([
            Tag::identifier("nkbip-01"),
            Tag::custom("title", vec!["NKBIP-01 Guide"]),
            Tag::custom("t", vec!["nostr"]),
            Tag::custom("w", vec!["NIP-54"]),
            Tag::custom("m", vec!["text/vnd.djot"]),
            Tag::custom(
                "a",
                vec![
                    "30818:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:nkbip-01",
                    "wss://relay.example.com",
                    "fork",
                ],
            ),
            Tag::custom(
                "e",
                vec![
                    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "wss://relay.example.com",
                    "fork",
                ],
            ),
        ])
        .finalize(&keys)
        .unwrap();

        let article = parse_wiki_article(&event).unwrap();
        assert_eq!(article.identifier, "nkbip-01");
        assert_eq!(article.topics, vec!["nostr"]);
        assert_eq!(article.wikilink_targets, vec!["nip-54"]);
        assert!(article.forward_links.contains(&"nkbip-01".to_string()));
        assert!(article.forward_links.contains(&"lightning-network".to_string()));
        assert!(article.forward_links.contains(&"nip-54".to_string()));
        let fork = article.fork_ref.expect("fork_ref");
        assert_eq!(
            fork.address.as_deref(),
            Some("30818:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:nkbip-01")
        );
        assert_eq!(
            fork.event_id.as_deref(),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        assert_eq!(fork.relay_hint.as_deref(), Some("wss://relay.example.com"));
        assert_eq!(
            article.mime_type.as_ref().map(|m| m.standard.as_str()),
            Some("text/vnd.djot")
        );
    }

    #[test]
    fn test_rank_wiki_versions_ordering() {
        let mut candidates = vec![
            WikiVersionRank {
                coordinate: "30818:c:topic".into(),
                pubkey: "c".into(),
                created_at: 300,
                has_deferred_out: true,
                is_self: true,
                ..Default::default()
            },
            WikiVersionRank {
                coordinate: "30818:a:topic".into(),
                pubkey: "a".into(),
                created_at: 100,
                in_wot: true,
                reaction_score: 5,
                ..Default::default()
            },
            WikiVersionRank {
                coordinate: "30818:b:topic".into(),
                pubkey: "b".into(),
                created_at: 50,
                is_good_wiki_author: true,
                ..Default::default()
            },
        ];
        rank_wiki_versions(&mut candidates);
        assert_eq!(candidates[0].pubkey, "b"); // good wiki author beats plain WoT
        assert_eq!(candidates[1].pubkey, "a"); // WoT beats deferred-out self
        assert_eq!(candidates[2].pubkey, "c"); // deferred-out sinks to bottom
    }

    #[test]
    fn test_build_wiki_naddr() {
        let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let identifier = "bitcoin";
        let naddr = build_wiki_naddr(pubkey, identifier);
        assert!(naddr.is_some());
        assert!(naddr.unwrap().starts_with("naddr1"));
    }

    #[test]
    fn test_extract_asciidoc_heading_title_and_wiki_fallback() {
        assert_eq!(
            extract_asciidoc_heading_title("= Bitcoin Protocol\n\nBody text").as_deref(),
            Some("Bitcoin Protocol")
        );
        assert_eq!(
            extract_asciidoc_heading_title(
                "// header comment\n:author: Satoshi\n\n== Section Heading ==\nBody"
            )
            .as_deref(),
            Some("Section Heading")
        );
        assert_eq!(
            extract_asciidoc_heading_title("Plain intro paragraph\n\n= Late Heading"),
            None
        );
        assert_eq!(extract_asciidoc_heading_title("=NoSpace"), None);
        assert_eq!(extract_asciidoc_heading_title("======= Too Deep"), None);

        let keys = Keys::generate();
        let ev_no_title = EventBuilder::new(
            Kind::Custom(KIND_WIKI_ARTICLE),
            "= Nostr Knowledge Base\n\nOverview text.",
        )
        .tags([Tag::identifier("nostr-knowledge-base")])
        .finalize(&keys)
        .unwrap();
        let parsed = parse_wiki_article(&ev_no_title).unwrap();
        assert_eq!(parsed.title, "Nostr Knowledge Base");

        // Explicit `title` tag still takes precedence over AsciiDoc heading.
        let ev_with_title = EventBuilder::new(
            Kind::Custom(KIND_WIKI_ARTICLE),
            "= Heading Title\n\nBody",
        )
        .tags([
            Tag::identifier("explicit-title"),
            Tag::custom("title", vec!["Explicit Tag Title"]),
        ])
        .finalize(&keys)
        .unwrap();
        let parsed_explicit = parse_wiki_article(&ev_with_title).unwrap();
        assert_eq!(parsed_explicit.title, "Explicit Tag Title");
    }

    #[test]
    fn p3_02_wiki_redirect_falls_back_to_a_tag_when_content_normalizes_empty() {
        let keys = Keys::generate();
        let target_coord = format!(
            "{}:{}:Bitcoin-Protocol",
            KIND_WIKI_ARTICLE,
            keys.public_key().to_hex()
        );

        // Punctuation-only content (`"---"`) normalizes to `""` and MUST fall through to `a` tag.
        let ev_with_fallback = EventBuilder::new(Kind::Custom(KIND_WIKI_REDIRECT), "---")
            .tags([
                Tag::identifier("btc"),
                Tag::custom("a", vec![target_coord]),
            ])
            .finalize(&keys)
            .unwrap();
        let redirect = parse_wiki_redirect(&ev_with_fallback).expect("falls back to a-tag");
        assert_eq!(redirect.from, "btc");
        assert_eq!(redirect.to, "bitcoin-protocol");

        // Punctuation-only content with NO `a` tag MUST fail rather than returning empty `to`.
        let ev_no_fallback = EventBuilder::new(Kind::Custom(KIND_WIKI_REDIRECT), "!!!")
            .tags([Tag::identifier("btc")])
            .finalize(&keys)
            .unwrap();
        assert!(parse_wiki_redirect(&ev_no_fallback).is_err());
    }
}
