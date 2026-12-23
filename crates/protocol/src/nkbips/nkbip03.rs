//! NKBIP-03 Citation Utilities
//!
//! Handles parsing and creation of regular citation events:
//! - Kind 30: Internal Nostr reference
//! - Kind 31: External web reference
//! - Kind 32: Hardcopy reference
//! - Kind 33: Prompt reference (AI citations)
//!
//! Also handles citation markup in document content (canonical bracketed and bare forms):
//! - `[[citation::end::nevent...]]` / `citation::end::nevent...` - Endnotes
//! - `[[citation::foot::nevent...]]` / `citation::foot::nevent...` - Footnotes
//! - `[[citation::foot-end::nevent...]]` - Footnote linked to endnote
//! - `[[citation::inline::nevent...]]` - Inline "(Author, Year)"
//! - `[[citation::quote::nevent...]]` - Block quotes with attribution
//! - `[[citation::prompt-end::nevent...]]` - AI citation endnote
//! - `[[citation::prompt-inline::nevent...]]` - AI citation inline
use crate::event::{first_tag, tag_value};
use crate::format::html_escape;
use nostr::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Internal Nostr reference (kind 30, regular event)
pub const KIND_INTERNAL_REF: u16 = 30;
/// External web reference (kind 31, regular event)
pub const KIND_EXTERNAL_WEB: u16 = 31;
/// Hardcopy reference (kind 32, regular event)
pub const KIND_HARDCOPY: u16 = 32;
/// Prompt/AI reference (kind 33, regular event)
pub const KIND_PROMPT: u16 = 33;

/// Type of citation
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CitationType {
    /// Internal Nostr reference (kind 30)
    Internal,
    /// External web reference (kind 31)
    ExternalWeb,
    /// Hardcopy reference (kind 32)
    Hardcopy,
    /// AI prompt reference (kind 33)
    Prompt,
}

impl CitationType {
    /// Get the event kind for this citation type
    pub fn kind(&self) -> u16 {
        match self {
            CitationType::Internal => KIND_INTERNAL_REF,
            CitationType::ExternalWeb => KIND_EXTERNAL_WEB,
            CitationType::Hardcopy => KIND_HARDCOPY,
            CitationType::Prompt => KIND_PROMPT,
        }
    }

    /// Create from event kind
    pub fn from_kind(kind: u16) -> Option<Self> {
        match kind {
            KIND_INTERNAL_REF => Some(CitationType::Internal),
            KIND_EXTERNAL_WEB => Some(CitationType::ExternalWeb),
            KIND_HARDCOPY => Some(CitationType::Hardcopy),
            KIND_PROMPT => Some(CitationType::Prompt),
            _ => None,
        }
    }
}

/// Style of citation reference in content
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CitationStyle {
    /// Endnote (listed at end of document)
    End,
    /// Footnote (at bottom of section)
    Foot,
    /// Footnote that links to endnote
    FootEnd,
    /// Inline reference "(Author, Year)"
    Inline,
    /// Block quote with citation
    Quote,
    /// AI prompt endnote
    PromptEnd,
    /// AI prompt inline
    PromptInline,
}

impl CitationStyle {
    /// Get the canonical markup prefix for this style
    pub fn markup_prefix(&self) -> &'static str {
        match self {
            CitationStyle::End => "citation::end::",
            CitationStyle::Foot => "citation::foot::",
            CitationStyle::FootEnd => "citation::foot-end::",
            CitationStyle::Inline => "citation::inline::",
            CitationStyle::Quote => "citation::quote::",
            CitationStyle::PromptEnd => "citation::prompt-end::",
            CitationStyle::PromptInline => "citation::prompt-inline::",
        }
    }

    /// Format a canonical bracketed NKBIP-03 markup macro `[[citation::<style>::<id>]]`
    pub fn format_markup(&self, identifier: &str) -> String {
        format!("[[{}{}]]", self.markup_prefix(), identifier)
    }

    /// Parse from markup prefix
    pub fn from_prefix(prefix: &str) -> Option<Self> {
        match prefix {
            "end" => Some(CitationStyle::End),
            "foot" => Some(CitationStyle::Foot),
            "foot-end" => Some(CitationStyle::FootEnd),
            "inline" => Some(CitationStyle::Inline),
            "quote" => Some(CitationStyle::Quote),
            "prompt-end" => Some(CitationStyle::PromptEnd),
            "prompt-inline" => Some(CitationStyle::PromptInline),
            _ => None,
        }
    }
}

/// A citation reference found in content
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationReference {
    /// The raw matched text (including enclosing `[[...]]` if present)
    pub raw: String,
    /// Citation style (end, foot, inline, etc.)
    pub style: CitationStyle,
    /// The event identifier (nevent, note, naddr)
    pub identifier: String,
}

/// Base citation data (common to all types)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationBase {
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Title to display
    pub title: String,
    /// Author name to display
    pub author: String,
    /// Cited text content
    pub content: String,
    /// Access date (ISO 8601)
    pub accessed_on: Option<String>,
    /// Summary of the citation
    pub summary: Option<String>,
    /// Created timestamp
    pub created_at: u64,
}

/// Internal Nostr citation (kind 30)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternalCitation {
    /// Base citation data
    #[serde(flatten)]
    pub base: CitationBase,
    /// Referenced event coordinate (`c` tag: `<kind>:<pubkey>:<event_id>`)
    pub coordinate: String,
    /// Optional relay hint (`c` tag 3rd element)
    #[serde(default)]
    pub relay_hint: Option<String>,
    /// Publication date (ISO 8601)
    pub published_on: Option<String>,
    /// Location
    pub location: Option<String>,
    /// Geohash
    pub geohash: Option<String>,
}

/// External web citation (kind 31)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalWebCitation {
    /// Base citation data
    #[serde(flatten)]
    pub base: CitationBase,
    /// URL where citation was accessed
    pub url: String,
    /// Publication date (ISO 8601)
    pub published_on: Option<String>,
    /// Publisher name
    pub published_by: Option<String>,
    /// Version/edition
    pub version: Option<String>,
    /// OpenTimestamps event tag
    pub open_timestamp: Option<String>,
    /// Location
    pub location: Option<String>,
    /// Geohash
    pub geohash: Option<String>,
}

/// Hardcopy citation (kind 32)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardcopyCitation {
    /// Base citation data
    #[serde(flatten)]
    pub base: CitationBase,
    /// Page range
    pub page_range: Option<String>,
    /// Chapter/section title
    pub chapter_title: Option<String>,
    /// Editor name
    pub editor: Option<String>,
    /// Publication date (ISO 8601)
    pub published_on: Option<String>,
    /// Publisher name
    pub published_by: Option<String>,
    /// Journal name and volume
    pub published_in: Option<(String, Option<String>)>,
    /// DOI number
    pub doi: Option<String>,
    /// Version/edition
    pub version: Option<String>,
    /// Location
    pub location: Option<String>,
    /// Geohash
    pub geohash: Option<String>,
}

/// AI prompt citation (kind 33)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptCitation {
    /// Base citation data
    #[serde(flatten)]
    pub base: CitationBase,
    /// Language model used
    pub llm: String,
    /// Model version
    pub version: Option<String>,
    /// Website URL (if accessed via web)
    pub url: Option<String>,
}

/// Unified citation enum
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Citation {
    Internal(InternalCitation),
    ExternalWeb(ExternalWebCitation),
    Hardcopy(HardcopyCitation),
    Prompt(PromptCitation),
}

impl Citation {
    /// Get the citation type
    pub fn citation_type(&self) -> CitationType {
        match self {
            Citation::Internal(_) => CitationType::Internal,
            Citation::ExternalWeb(_) => CitationType::ExternalWeb,
            Citation::Hardcopy(_) => CitationType::Hardcopy,
            Citation::Prompt(_) => CitationType::Prompt,
        }
    }

    /// Get the event kind
    pub fn kind(&self) -> u16 {
        self.citation_type().kind()
    }

    /// Get the base citation data
    pub fn base(&self) -> &CitationBase {
        match self {
            Citation::Internal(c) => &c.base,
            Citation::ExternalWeb(c) => &c.base,
            Citation::Hardcopy(c) => &c.base,
            Citation::Prompt(c) => &c.base,
        }
    }

    /// Get a short display string for the citation
    pub fn short_display(&self) -> String {
        let base = self.base();
        if !base.author.is_empty() && !base.title.is_empty() {
            format!("{}, {}", base.author, base.title)
        } else if !base.title.is_empty() {
            base.title.clone()
        } else if !base.author.is_empty() {
            base.author.clone()
        } else {
            truncate_identifier(&base.event_id)
        }
    }
}

/// Matches BOTH canonical bracketed `[[citation::<style>::<id>]]` and bare
/// `citation::<style>::<id>` without unbalancing stray brackets.
static CITATION_MARKUP_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:\[\[citation::(end|foot|foot-end|inline|quote|prompt-end|prompt-inline)::(n(?:event|ote|addr)[a-zA-Z0-9]+)\]\]|citation::(end|foot|foot-end|inline|quote|prompt-end|prompt-inline)::(n(?:event|ote|addr)[a-zA-Z0-9]+))",
    )
    .expect("Invalid citation markup regex")
});

fn capture_style_and_id<'a>(caps: &'a regex::Captures<'a>) -> Option<(&'a str, &'a str)> {
    let style = caps.get(1).or_else(|| caps.get(3))?.as_str();
    let id = caps.get(2).or_else(|| caps.get(4))?.as_str();
    Some((style, id))
}

/// Extract citation references from content (both `[[citation::...]]` and bare `citation::...`).
pub fn extract_citations(content: &str) -> Vec<CitationReference> {
    CITATION_MARKUP_REGEX
        .captures_iter(content)
        .filter_map(|cap| {
            let raw = cap.get(0)?.as_str().to_string();
            let (style_str, id_str) = capture_style_and_id(&cap)?;
            let style = CitationStyle::from_prefix(style_str)?;
            Some(CitationReference {
                raw,
                style,
                identifier: id_str.to_string(),
            })
        })
        .collect()
}

/// Check if content contains any citation markup
pub fn has_citations(content: &str) -> bool {
    CITATION_MARKUP_REGEX.is_match(content)
}

/// Resolved citation data for rendering (avoids circular dependency with store)
#[derive(Clone, Debug)]
pub struct ResolvedCitation {
    /// The identifier (nevent, naddr, note)
    pub identifier: String,
    /// Display title
    pub title: String,
    /// Author name
    pub author: String,
    /// Cited content/quote
    pub content: String,
    /// Citation type
    pub citation_type: CitationType,
    /// URL for external citations
    pub url: Option<String>,
    /// Publication date
    pub published_on: Option<String>,
    /// Publisher name
    pub published_by: Option<String>,
    /// DOI for academic citations
    pub doi: Option<String>,
    /// Page range for hardcopy citations
    pub page_range: Option<String>,
    /// LLM name for prompt citations
    pub llm: Option<String>,
}

impl ResolvedCitation {
    /// Create from a Citation
    pub fn from_citation(identifier: String, citation: &Citation) -> Self {
        let base = citation.base();
        let (url, published_on, published_by, doi, page_range, llm) = match citation {
            Citation::Internal(c) => (None, c.published_on.clone(), None, None, None, None),
            Citation::ExternalWeb(c) => (
                Some(c.url.clone()),
                c.published_on.clone(),
                c.published_by.clone(),
                None,
                None,
                None,
            ),
            Citation::Hardcopy(c) => (
                None,
                c.published_on.clone(),
                c.published_by.clone(),
                c.doi.clone(),
                c.page_range.clone(),
                None,
            ),
            Citation::Prompt(c) => (
                c.url.clone(),
                base.accessed_on.clone(),
                None,
                None,
                None,
                Some(c.llm.clone()),
            ),
        };
        ResolvedCitation {
            identifier,
            title: base.title.clone(),
            author: base.author.clone(),
            content: base.content.clone(),
            citation_type: citation.citation_type(),
            url,
            published_on,
            published_by,
            doi,
            page_range,
            llm,
        }
    }

    /// Format inline citation text "(Author, Year)" or "(Title)"
    pub fn inline_text(&self) -> String {
        if !self.author.is_empty() {
            if let Some(year) = self.extract_year() {
                format!("({}, {})", self.author, year)
            } else {
                format!("({})", self.author)
            }
        } else if !self.title.is_empty() {
            format!("({})", truncate_text(&self.title, 30))
        } else if let Some(ref llm) = self.llm {
            if let Some(year) = self.extract_year() {
                format!("({}, {})", llm, year)
            } else {
                format!("({})", llm)
            }
        } else {
            format!("[{}]", truncate_identifier(&self.identifier))
        }
    }

    /// Format bibliographic entry for footnotes/endnotes
    pub fn bibliographic_entry(&self) -> String {
        let mut parts = Vec::new();
        if !self.author.is_empty() {
            parts.push(self.author.clone());
        }
        if let Some(year) = self.extract_year() {
            parts.push(format!("({})", year));
        }
        if !self.title.is_empty() {
            parts.push(format!("\"{}\"", self.title));
        }
        if let Some(ref pub_) = self.published_by {
            parts.push(pub_.clone());
        }
        if let Some(ref pages) = self.page_range {
            parts.push(format!("pp. {}", pages));
        }
        if let Some(ref doi) = self.doi {
            parts.push(format!("doi:{}", doi));
        } else if let Some(ref url) = self.url {
            parts.push(url.clone());
        }
        if let Some(ref llm) = self.llm
            && llm != &self.author
        {
            parts.push(format!("AI: {}", llm));
        }
        if parts.is_empty() {
            self.identifier.clone()
        } else {
            parts.join(". ")
        }
    }

    fn extract_year(&self) -> Option<String> {
        self.published_on.as_ref().and_then(|date| {
            let trimmed = date.trim();
            if trimmed.len() >= 4 && trimmed.as_bytes()[..4].iter().all(|b| b.is_ascii_digit()) {
                Some(crate::format::safe_slice(trimmed, 4).to_string())
            } else {
                None
            }
        })
    }
}

fn truncate_text(text: &str, max_len: usize) -> String {
    if text.len() <= max_len {
        text.to_string()
    } else {
        format!(
            "{}…",
            crate::format::safe_slice(text, max_len.saturating_sub(1))
        )
    }
}

fn truncate_identifier(identifier: &str) -> String {
    if identifier.len() > 12 {
        format!("{}…", crate::format::safe_slice(identifier, 12))
    } else {
        identifier.to_string()
    }
}

fn citation_type_badge_html(citation_type: &CitationType) -> &'static str {
    match citation_type {
        CitationType::Internal => {
            r#"<span class="citation-type-badge citation-type-internal" title="Nostr reference">Nostr</span>"#
        }
        CitationType::ExternalWeb => {
            r#"<span class="citation-type-badge citation-type-external" title="Web reference">Web</span>"#
        }
        CitationType::Hardcopy => {
            r#"<span class="citation-type-badge citation-type-hardcopy" title="Book or journal">Print</span>"#
        }
        CitationType::Prompt => {
            r#"<span class="citation-type-badge citation-type-prompt" title="AI prompt citation">AI</span>"#
        }
    }
}

/// Render citation markup to HTML (basic version without resolved data).
pub fn render_citations(content: &str, _citations: &[Citation]) -> String {
    render_citations_with_data(content, &HashMap::new())
}

/// Render citation markup to HTML with resolved citation data.
///
/// Emits safe in-app `/<identifier>` hrefs (instead of `nostr:` URLs stripped by HTML sanitizers),
/// `id="fnrefN"` / `id="enrefN"` anchors for `↩` backlinks, and HTML-escapes all fields.
pub fn render_citations_with_data(
    content: &str,
    resolved: &HashMap<String, ResolvedCitation>,
) -> String {
    let mut footnote_counter = 0usize;
    let mut endnote_counter = 0usize;
    CITATION_MARKUP_REGEX
        .replace_all(content, |caps: &regex::Captures| {
            let Some((style_str, identifier)) = capture_style_and_id(caps) else {
                return caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string();
            };
            let style = CitationStyle::from_prefix(style_str);
            let citation_data = resolved.get(identifier);
            let is_resolved = citation_data.is_some();
            let resolved_class = if is_resolved {
                ""
            } else {
                " citation-unresolved"
            };
            let safe_id = html_escape(identifier);
            let title_attr = citation_data
                .filter(|c| !c.title.is_empty())
                .map(|c| format!(r#" title="{}""#, html_escape(&c.title)))
                .unwrap_or_default();

            match style {
                Some(CitationStyle::Inline) | Some(CitationStyle::PromptInline) => {
                    let display = citation_data
                        .map(|c| c.inline_text())
                        .unwrap_or_else(|| format!("[{}]", truncate_identifier(identifier)));
                    format!(
                        r#"<a href="/{id}" class="citation citation-inline{rc}" data-identifier="{id}" data-nostr-uri="nostr:{id}"{ta} data-resolved="{res}">{disp}</a>"#,
                        id = safe_id,
                        rc = resolved_class,
                        ta = title_attr,
                        res = is_resolved,
                        disp = html_escape(&display),
                    )
                }
                Some(CitationStyle::Foot) => {
                    footnote_counter += 1;
                    format!(
                        r##"<sup id="fnref{n}" class="citation citation-footnote{rc}" data-identifier="{id}"{ta} data-resolved="{res}"><a href="#fn{n}">{n}</a></sup>"##,
                        n = footnote_counter,
                        rc = resolved_class,
                        id = safe_id,
                        ta = title_attr,
                        res = is_resolved,
                    )
                }
                Some(CitationStyle::FootEnd) => {
                    footnote_counter += 1;
                    endnote_counter += 1;
                    format!(
                        r##"<sup id="fnref{fn_n}" class="citation citation-footnote citation-foot-end{rc}" data-identifier="{id}"{ta} data-resolved="{res}"><a href="#fn{fn_n}">{fn_n}</a><a id="enref{en_n}" href="#en{en_n}" class="citation-end-ref">[→]</a></sup>"##,
                        fn_n = footnote_counter,
                        en_n = endnote_counter,
                        rc = resolved_class,
                        id = safe_id,
                        ta = title_attr,
                        res = is_resolved,
                    )
                }
                Some(CitationStyle::End) | Some(CitationStyle::PromptEnd) => {
                    endnote_counter += 1;
                    format!(
                        r##"<sup id="enref{n}" class="citation citation-endnote{rc}" data-identifier="{id}"{ta} data-resolved="{res}"><a href="#en{n}">{n}</a></sup>"##,
                        n = endnote_counter,
                        rc = resolved_class,
                        id = safe_id,
                        ta = title_attr,
                        res = is_resolved,
                    )
                }
                Some(CitationStyle::Quote) => {
                    let quote_content = citation_data
                        .map(|c| html_escape(&c.content))
                        .unwrap_or_default();
                    let attribution = citation_data
                        .map(|c| {
                            let mut attr = String::new();
                            if !c.author.is_empty() {
                                attr.push_str(&format!("— {}", html_escape(&c.author)));
                                if !c.title.is_empty() {
                                    attr.push_str(&format!(
                                        ", <cite>{}</cite>",
                                        html_escape(&c.title)
                                    ));
                                }
                            } else if !c.title.is_empty() {
                                attr.push_str(&format!(
                                    "— <cite>{}</cite>",
                                    html_escape(&c.title)
                                ));
                            }
                            attr
                        })
                        .unwrap_or_default();
                    format!(
                        r#"<figure class="citation citation-quote{rc}" data-identifier="{id}" data-resolved="{res}"><blockquote>{quote}</blockquote><figcaption>{attr} <a href="/{id}" class="citation-link" data-nostr-uri="nostr:{id}">Source</a></figcaption></figure>"#,
                        rc = resolved_class,
                        id = safe_id,
                        res = is_resolved,
                        quote = quote_content,
                        attr = attribution,
                    )
                }
                None => caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string(),
            }
        })
        .to_string()
}

/// Generate footnotes HTML section (basic version).
pub fn generate_footnotes_html(citations: &[CitationReference]) -> String {
    generate_footnotes_html_with_data(citations, &HashMap::new())
}

/// Generate footnotes HTML section with resolved citation data
pub fn generate_footnotes_html_with_data(
    citations: &[CitationReference],
    resolved: &HashMap<String, ResolvedCitation>,
) -> String {
    let footnotes: Vec<_> = citations
        .iter()
        .filter(|c| matches!(c.style, CitationStyle::Foot | CitationStyle::FootEnd))
        .collect();
    if footnotes.is_empty() {
        return String::new();
    }
    let mut html = String::from(
        r#"<section class="citation-footnotes" aria-label="Footnotes"><hr class="citation-divider"><ol class="citation-list">"#,
    );
    for (i, citation) in footnotes.iter().enumerate() {
        let citation_data = resolved.get(&citation.identifier);
        let is_resolved = citation_data.is_some();
        let resolved_class = if is_resolved {
            ""
        } else {
            " citation-unresolved"
        };
        let content = citation_data
            .map(|c| c.bibliographic_entry())
            .unwrap_or_else(|| citation.identifier.clone());
        let type_badge = citation_data
            .map(|c| citation_type_badge_html(&c.citation_type))
            .unwrap_or("");
        let safe_id = html_escape(&citation.identifier);
        html.push_str(&format!(
            r##"<li id="fn{n}" class="citation-entry{rc}">{badge}<a href="/{id}" class="citation-link" data-nostr-uri="nostr:{id}">{body}</a><a href="#fnref{n}" class="citation-backref" aria-label="Back to content">↩</a></li>"##,
            n = i + 1,
            rc = resolved_class,
            badge = type_badge,
            id = safe_id,
            body = html_escape(&content),
        ));
    }
    html.push_str("</ol></section>");
    html
}

/// Generate endnotes / References HTML section (basic version).
pub fn generate_endnotes_html(citations: &[CitationReference]) -> String {
    generate_endnotes_html_with_data(citations, &HashMap::new())
}

/// Generate endnotes / References HTML section with resolved citation data.
///
/// Per NKBIP-03, includes `End`, `PromptEnd`, `FootEnd`, `Inline`, `PromptInline`,
/// and `Quote` citations in the document's References list (preserving numbered
/// backlinks for `End`/`PromptEnd`/`FootEnd` and deduplicating repeated inline/quote refs).
pub fn generate_endnotes_html_with_data(
    citations: &[CitationReference],
    resolved: &HashMap<String, ResolvedCitation>,
) -> String {
    let mut numbered_endnotes: Vec<(&CitationReference, usize)> = Vec::new();
    let mut extra_refs: Vec<&CitationReference> = Vec::new();
    let mut seen_ids: HashSet<&str> = HashSet::new();

    for c in citations {
        match c.style {
            CitationStyle::End | CitationStyle::PromptEnd | CitationStyle::FootEnd => {
                let idx = numbered_endnotes.len() + 1;
                seen_ids.insert(c.identifier.as_str());
                numbered_endnotes.push((c, idx));
            }
            CitationStyle::Inline | CitationStyle::PromptInline | CitationStyle::Quote => {
                if seen_ids.insert(c.identifier.as_str()) {
                    extra_refs.push(c);
                }
            }
            CitationStyle::Foot => {}
        }
    }

    if numbered_endnotes.is_empty() && extra_refs.is_empty() {
        return String::new();
    }

    let mut html = String::from(
        r#"<section class="citation-endnotes" aria-label="References"><h2 class="citation-heading">References</h2><ol class="citation-list">"#,
    );
    for (citation, n) in &numbered_endnotes {
        let citation_data = resolved.get(&citation.identifier);
        let is_resolved = citation_data.is_some();
        let resolved_class = if is_resolved {
            ""
        } else {
            " citation-unresolved"
        };
        let content = citation_data
            .map(|c| c.bibliographic_entry())
            .unwrap_or_else(|| citation.identifier.clone());
        let type_badge = citation_data
            .map(|c| citation_type_badge_html(&c.citation_type))
            .unwrap_or("");
        let safe_id = html_escape(&citation.identifier);
        html.push_str(&format!(
            r##"<li id="en{n}" class="citation-entry{rc}">{badge}<a href="/{id}" class="citation-link" data-nostr-uri="nostr:{id}">{body}</a><a href="#enref{n}" class="citation-backref" aria-label="Back to content">↩</a></li>"##,
            n = n,
            rc = resolved_class,
            badge = type_badge,
            id = safe_id,
            body = html_escape(&content),
        ));
    }
    for (idx, citation) in extra_refs.iter().enumerate() {
        let n = numbered_endnotes.len() + idx + 1;
        let citation_data = resolved.get(&citation.identifier);
        let is_resolved = citation_data.is_some();
        let resolved_class = if is_resolved {
            ""
        } else {
            " citation-unresolved"
        };
        let content = citation_data
            .map(|c| c.bibliographic_entry())
            .unwrap_or_else(|| citation.identifier.clone());
        let type_badge = citation_data
            .map(|c| citation_type_badge_html(&c.citation_type))
            .unwrap_or("");
        let safe_id = html_escape(&citation.identifier);
        html.push_str(&format!(
            r#"<li id="en{n}" class="citation-entry{rc}">{badge}<a href="/{id}" class="citation-link" data-nostr-uri="nostr:{id}">{body}</a></li>"#,
            n = n,
            rc = resolved_class,
            badge = type_badge,
            id = safe_id,
            body = html_escape(&content),
        ));
    }
    html.push_str("</ol></section>");
    html
}

/// Parse an internal citation from a Kind 30 event
pub fn parse_internal_citation(event: &Event) -> Result<InternalCitation, String> {
    if event.kind.as_u16() != KIND_INTERNAL_REF {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_INTERNAL_REF,
            event.kind.as_u16()
        ));
    }
    let (coordinate, relay_hint) = get_tag_with_optional_second(event, "c")
        .ok_or("Missing required 'c' tag (coordinate)")?;
    let mut base = parse_citation_base(event);
    if base.title.is_empty() {
        base.title = base
            .summary
            .clone()
            .unwrap_or_else(|| coordinate.clone());
    }
    Ok(InternalCitation {
        base,
        coordinate,
        relay_hint: relay_hint.filter(|r| !r.trim().is_empty()),
        published_on: tag_value(event, "published_on"),
        location: tag_value(event, "location"),
        geohash: tag_value(event, "g"),
    })
}

/// Parse an external web citation from a Kind 31 event
pub fn parse_external_web_citation(event: &Event) -> Result<ExternalWebCitation, String> {
    if event.kind.as_u16() != KIND_EXTERNAL_WEB {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_EXTERNAL_WEB,
            event.kind.as_u16()
        ));
    }
    let url = tag_value(event, "u").ok_or("Missing required 'u' tag (URL)")?;
    let mut base = parse_citation_base(event);
    if base.title.is_empty() {
        base.title = base.summary.clone().unwrap_or_else(|| url.clone());
    }
    Ok(ExternalWebCitation {
        base,
        url,
        published_on: tag_value(event, "published_on"),
        published_by: tag_value(event, "published_by"),
        version: tag_value(event, "version"),
        open_timestamp: tag_value(event, "open_timestamp"),
        location: tag_value(event, "location"),
        geohash: tag_value(event, "g"),
    })
}

/// Parse a hardcopy citation from a Kind 32 event
pub fn parse_hardcopy_citation(event: &Event) -> Result<HardcopyCitation, String> {
    if event.kind.as_u16() != KIND_HARDCOPY {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_HARDCOPY,
            event.kind.as_u16()
        ));
    }
    let mut base = parse_citation_base(event);
    if base.title.is_empty() {
        base.title = tag_value(event, "chapter_title")
            .or_else(|| base.summary.clone())
            .unwrap_or_else(|| "Untitled Hardcopy Citation".to_string());
    }
    let published_in = get_tag_with_optional_second(event, "published_in");
    Ok(HardcopyCitation {
        base,
        page_range: tag_value(event, "page_range"),
        chapter_title: tag_value(event, "chapter_title"),
        editor: tag_value(event, "editor"),
        published_on: tag_value(event, "published_on"),
        published_by: tag_value(event, "published_by"),
        published_in,
        doi: tag_value(event, "doi"),
        version: tag_value(event, "version"),
        location: tag_value(event, "location"),
        geohash: tag_value(event, "g"),
    })
}

/// Parse a prompt citation from a Kind 33 event.
///
/// Per NKBIP-03, kind 33 events carry `llm`, `accessed_on`, `version`, `summary`,
/// and optional `u` — they do NOT require `title` or `author` tags.
pub fn parse_prompt_citation(event: &Event) -> Result<PromptCitation, String> {
    if event.kind.as_u16() != KIND_PROMPT {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_PROMPT,
            event.kind.as_u16()
        ));
    }
    let llm = tag_value(event, "llm").ok_or("Missing required 'llm' tag")?;
    let version = tag_value(event, "version");
    let mut base = parse_citation_base(event);
    if base.author.is_empty() {
        base.author = llm.clone();
    }
    if base.title.is_empty() {
        base.title = base.summary.clone().unwrap_or_else(|| match &version {
            Some(v) if !v.trim().is_empty() => format!("{} ({})", llm, v),
            _ => format!("AI Prompt ({})", llm),
        });
    }
    Ok(PromptCitation {
        base,
        llm,
        version,
        url: tag_value(event, "u"),
    })
}

/// Parse any citation from an event
pub fn parse_citation(event: &Event) -> Result<Citation, String> {
    let kind = event.kind.as_u16();
    let citation_type =
        CitationType::from_kind(kind).ok_or_else(|| format!("Unknown citation kind: {}", kind))?;
    match citation_type {
        CitationType::Internal => Ok(Citation::Internal(parse_internal_citation(event)?)),
        CitationType::ExternalWeb => Ok(Citation::ExternalWeb(parse_external_web_citation(event)?)),
        CitationType::Hardcopy => Ok(Citation::Hardcopy(parse_hardcopy_citation(event)?)),
        CitationType::Prompt => Ok(Citation::Prompt(parse_prompt_citation(event)?)),
    }
}

/// Parse base citation data from any citation event (graceful on optional `title`/`author`)
fn parse_citation_base(event: &Event) -> CitationBase {
    CitationBase {
        event_id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        title: tag_value(event, "title").unwrap_or_default(),
        author: tag_value(event, "author").unwrap_or_default(),
        content: event.content.clone(),
        accessed_on: tag_value(event, "accessed_on"),
        summary: tag_value(event, "summary"),
        created_at: event.created_at.as_secs(),
    }
}

/// Build a single filter for all citation events by an author.
pub fn citations_filter(author: &PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kinds(vec![
            Kind::Custom(KIND_INTERNAL_REF),
            Kind::Custom(KIND_EXTERNAL_WEB),
            Kind::Custom(KIND_HARDCOPY),
            Kind::Custom(KIND_PROMPT),
        ])
        .author(*author)
        .limit(limit)
}

/// Build a filter for a specific citation type.
pub fn citation_type_filter(citation_type: CitationType, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(citation_type.kind()))
        .limit(limit)
}

/// Get tag with optional second value (e.g., `c`: coordinate + relay hint, `published_in`: journal + volume)
fn get_tag_with_optional_second(event: &Event, tag_name: &str) -> Option<(String, Option<String>)> {
    let slice = first_tag(&event.tags, tag_name)?.as_slice();
    Some((
        slice.get(1)?.clone(),
        slice.get(2).filter(|s| !s.is_empty()).cloned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_bracketed_and_bare_citations() {
        let content = "See [[citation::end::nevent1abc123]] and citation::inline::nevent1def456.";
        let citations = extract_citations(content);
        assert_eq!(citations.len(), 2);
        assert_eq!(citations[0].raw, "[[citation::end::nevent1abc123]]");
        assert_eq!(citations[0].style, CitationStyle::End);
        assert_eq!(citations[0].identifier, "nevent1abc123");
        assert_eq!(citations[1].raw, "citation::inline::nevent1def456");
        assert_eq!(citations[1].style, CitationStyle::Inline);
        assert_eq!(citations[1].identifier, "nevent1def456");
    }

    #[test]
    fn test_render_citations_consumes_brackets_and_escapes_html() {
        let mut resolved = HashMap::new();
        resolved.insert(
            "nevent1abc".to_string(),
            ResolvedCitation {
                identifier: "nevent1abc".to_string(),
                title: "A <script>Title</script>".to_string(),
                author: "Alice & Bob".to_string(),
                content: "Quoted <text>".to_string(),
                citation_type: CitationType::ExternalWeb,
                url: Some("https://example.com".to_string()),
                published_on: Some("2025-05-01".to_string()),
                published_by: None,
                doi: None,
                page_range: None,
                llm: None,
            },
        );
        let rendered = render_citations_with_data(
            "Intro [[citation::inline::nevent1abc]] note [[citation::foot::nevent1abc]] end [[citation::end::nevent1abc]]",
            &resolved,
        );
        assert!(!rendered.contains("[["));
        assert!(!rendered.contains("]]"));
        assert!(!rendered.contains("nostr:nevent1abc\" class"));
        assert!(rendered.contains(r#"href="/nevent1abc""#));
        assert!(rendered.contains("Alice &amp; Bob, 2025"));
        assert!(rendered.contains(r#"id="fnref1""#));
        assert!(rendered.contains(r#"id="enref1""#));
    }

    #[test]
    fn test_endnotes_include_inline_and_quote_citations() {
        let citations = extract_citations(
            "A [[citation::inline::nevent1one]] B [[citation::quote::nevent1two]] C [[citation::end::nevent1three]]",
        );
        let html = generate_endnotes_html(&citations);
        assert!(html.contains("/nevent1one"));
        assert!(html.contains("/nevent1two"));
        assert!(html.contains("/nevent1three"));
        assert!(html.contains(r##"href="#enref1""##));
    }

    #[test]
    fn test_parse_prompt_citation_without_title_or_author() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_PROMPT), "Generated response text.")
            .tags([
                Tag::custom("llm", vec!["Claude"]),
                Tag::custom("version", vec!["3.7"]),
                Tag::custom("accessed_on", vec!["2026-01-15T12:00:00Z"]),
                Tag::custom("summary", vec!["Explain NKBIP-03"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_prompt_citation(&ev).expect("kind 33 without title/author should parse");
        assert_eq!(parsed.llm, "Claude");
        assert_eq!(parsed.base.author, "Claude");
        assert_eq!(parsed.base.title, "Explain NKBIP-03");
    }

    #[test]
    fn test_parse_internal_citation_with_relay_hint() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_INTERNAL_REF), "Cited quote")
            .tags([
                Tag::custom("c", vec!["1:pubkeyhex:eventidhex", "wss://relay.example.com"]),
                Tag::custom("title", vec!["Note Title"]),
                Tag::custom("author", vec!["Satoshi"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_internal_citation(&ev).unwrap();
        assert_eq!(parsed.coordinate, "1:pubkeyhex:eventidhex");
        assert_eq!(parsed.relay_hint.as_deref(), Some("wss://relay.example.com"));
    }

    #[test]
    fn test_has_citations() {
        assert!(has_citations("[[citation::end::nevent1abc]]"));
        assert!(has_citations("citation::end::nevent1abc"));
        assert!(!has_citations("no citations here"));
    }

    #[test]
    fn test_citation_type_roundtrip() {
        assert_eq!(CitationType::from_kind(30), Some(CitationType::Internal));
        assert_eq!(CitationType::from_kind(31), Some(CitationType::ExternalWeb));
        assert_eq!(CitationType::from_kind(32), Some(CitationType::Hardcopy));
        assert_eq!(CitationType::from_kind(33), Some(CitationType::Prompt));
        assert_eq!(CitationType::from_kind(99), None);
    }
}
