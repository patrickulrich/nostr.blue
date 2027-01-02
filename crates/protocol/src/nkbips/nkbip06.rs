//! NKBIP-06 Nostr MIME Type Utilities
//!
//! Handles generation and parsing of Nostr-specific MIME type tags:
//! - `m` tag: Standard MIME type (`text/plain`, `text/asciidoc`, `text/vnd.djot`, `text/markdown`, `application/json`, etc.)
//! - `M` tag: Nostr-specific categorization (`category/use-case/replaceability`)
//!
//! The `M` tag format is: `category/use-case/replaceability`
//! - `category`: `note`, `article`, `meta-data`, `media`, `social`, etc.
//! - `use-case`: `microblog`, `comment`, `publication-content`, `wiki`, `index`, `specification`, `directory`, `jwt`, `blossom-index`, etc.
//! - `replaceability`: `replaceable`, `nonreplaceable`
use nostr::prelude::*;
use serde::{Deserialize, Serialize};

/// Category: Short text notes
pub const CATEGORY_NOTE: &str = "note";
/// Category: Long-form articles/content
pub const CATEGORY_ARTICLE: &str = "article";
/// Category: Meta-data/index events
pub const CATEGORY_METADATA: &str = "meta-data";
/// Category: Media content
pub const CATEGORY_MEDIA: &str = "media";
/// Category: Social interactions
pub const CATEGORY_SOCIAL: &str = "social";

/// Use case: Microblog post (kind 1)
pub const USE_MICROBLOG: &str = "microblog";
/// Use case: Comment (kind 1111)
pub const USE_COMMENT: &str = "comment";
/// Use case: Publication index (kind 30040)
pub const USE_INDEX: &str = "index";
/// Use case: Publication content/section (kind 30041)
pub const USE_PUBLICATION_CONTENT: &str = "publication-content";
/// Use case: Wiki article (kind 30818)
pub const USE_WIKI: &str = "wiki";
/// Use case: Protocol specification / custom NIP (kind 30817)
pub const USE_SPECIFICATION: &str = "specification";
/// Use case: Long-form content (kind 30023)
pub const USE_LONGFORM: &str = "long-form";
/// Use case: Vector embedding (kind 1987)
pub const USE_EMBEDDING: &str = "embedding";
/// Use case: Citation reference (kinds 30-33)
pub const USE_CITATION: &str = "citation";
/// Use case: Directory (kind 30045)
pub const USE_DIRECTORY: &str = "directory";
/// Use case: Badge (kinds 8, 30009)
pub const USE_BADGE: &str = "badge";
/// Use case: JWT binding (kind 13004, NKBIP-05)
pub const USE_JWT: &str = "jwt";
/// Use case: Hierarchical Blossom piece index (kind 32176, NKBIP-07)
pub const USE_BLOSSOM_INDEX: &str = "blossom-index";

/// Event is replaceable (kinds 0, 3, 10000-19999, or addressable 30000-39999)
pub const REPLACEABILITY_REPLACEABLE: &str = "replaceable";
/// Event is not replaceable (regular or ephemeral events)
pub const REPLACEABILITY_NONREPLACEABLE: &str = "nonreplaceable";

/// Nostr MIME type information
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NostrMimeType {
    /// Standard MIME type (`m` tag)
    pub standard: String,
    /// Category (`note`, `article`, `meta-data`, etc.)
    pub category: String,
    /// Use case (`microblog`, `wiki`, `index`, etc.)
    pub use_case: String,
    /// Replaceability (`replaceable`, `nonreplaceable`)
    pub replaceability: String,
}

impl NostrMimeType {
    /// Create a new `NostrMimeType`
    pub fn new(standard: &str, category: &str, use_case: &str, replaceability: &str) -> Self {
        Self {
            standard: standard.to_string(),
            category: category.to_string(),
            use_case: use_case.to_string(),
            replaceability: replaceability.to_string(),
        }
    }

    /// Get the `M` tag value (`category/use-case/replaceability`)
    pub fn m_tag_value(&self) -> String {
        format!(
            "{}/{}/{}",
            self.category, self.use_case, self.replaceability
        )
    }

    /// Create `m` and `M` tags for this MIME type
    pub fn to_tags(&self) -> Vec<Tag> {
        vec![
            Tag::custom("m", vec![self.standard.clone()]),
            Tag::custom("M", vec![self.m_tag_value()]),
        ]
    }
}

/// Get `NostrMimeType` for a given event kind
pub fn mime_type_for_kind(kind: u16) -> NostrMimeType {
    match kind {
        1 => NostrMimeType::new(
            "text/plain",
            CATEGORY_NOTE,
            USE_MICROBLOG,
            REPLACEABILITY_NONREPLACEABLE,
        ),
        1111 => NostrMimeType::new(
            "text/plain",
            CATEGORY_NOTE,
            USE_COMMENT,
            REPLACEABILITY_NONREPLACEABLE,
        ),
        1987 => NostrMimeType::new(
            "application/json",
            CATEGORY_METADATA,
            USE_EMBEDDING,
            REPLACEABILITY_NONREPLACEABLE,
        ),
        30..=33 => NostrMimeType::new(
            "text/plain",
            CATEGORY_METADATA,
            USE_CITATION,
            REPLACEABILITY_NONREPLACEABLE,
        ),
        13004 => NostrMimeType::new(
            "application/json",
            CATEGORY_METADATA,
            USE_JWT,
            REPLACEABILITY_REPLACEABLE,
        ),
        30023 => NostrMimeType::new(
            "text/markdown",
            CATEGORY_ARTICLE,
            USE_LONGFORM,
            REPLACEABILITY_REPLACEABLE,
        ),
        30040 => NostrMimeType::new(
            "application/json",
            CATEGORY_METADATA,
            USE_INDEX,
            REPLACEABILITY_REPLACEABLE,
        ),
        30041 => NostrMimeType::new(
            "text/asciidoc",
            CATEGORY_ARTICLE,
            USE_PUBLICATION_CONTENT,
            REPLACEABILITY_REPLACEABLE,
        ),
        30045 => NostrMimeType::new(
            "application/json",
            CATEGORY_METADATA,
            USE_DIRECTORY,
            REPLACEABILITY_REPLACEABLE,
        ),
        30817 => NostrMimeType::new(
            "text/markdown",
            CATEGORY_METADATA,
            USE_SPECIFICATION,
            REPLACEABILITY_REPLACEABLE,
        ),
        30818 => NostrMimeType::new(
            "text/asciidoc",
            CATEGORY_ARTICLE,
            USE_WIKI,
            REPLACEABILITY_REPLACEABLE,
        ),
        32176 => NostrMimeType::new(
            "application/json",
            CATEGORY_METADATA,
            USE_BLOSSOM_INDEX,
            REPLACEABILITY_REPLACEABLE,
        ),
        30009 => NostrMimeType::new(
            "application/json",
            CATEGORY_METADATA,
            USE_BADGE,
            REPLACEABILITY_REPLACEABLE,
        ),
        8 => NostrMimeType::new(
            "application/json",
            CATEGORY_SOCIAL,
            USE_BADGE,
            REPLACEABILITY_NONREPLACEABLE,
        ),
        _ => {
            let replaceability = if is_replaceable_kind(kind) {
                REPLACEABILITY_REPLACEABLE
            } else {
                REPLACEABILITY_NONREPLACEABLE
            };
            let category = if Kind::from(kind).is_addressable() {
                CATEGORY_ARTICLE
            } else if Kind::from(kind).is_replaceable() {
                CATEGORY_METADATA
            } else {
                CATEGORY_NOTE
            };
            NostrMimeType::new("text/plain", category, "unknown", replaceability)
        }
    }
}

/// Check if a kind is replaceable or addressable per NIP-01 (`nostr::Kind`).
pub fn is_replaceable_kind(kind: u16) -> bool {
    let k = Kind::from(kind);
    k.is_replaceable() || k.is_addressable()
}

/// Generate `m` and `M` tags for an event kind
pub fn generate_mime_tags(kind: u16) -> Vec<Tag> {
    mime_type_for_kind(kind).to_tags()
}

/// Generate just the `m` tag (standard MIME type)
pub fn generate_m_tag(kind: u16) -> Tag {
    let mime = mime_type_for_kind(kind);
    Tag::custom("m", vec![mime.standard])
}

/// Generate just the `M` tag (Nostr MIME type)
pub fn generate_nostr_m_tag(kind: u16) -> Tag {
    let mime = mime_type_for_kind(kind);
    Tag::custom("M", vec![mime.m_tag_value()])
}

/// Build a MIME filter tag value for filtering events by category/use-case
///
/// # Example
/// ```
/// use nostrblue_protocol::nkbips::nkbip06::build_mime_filter_tag;
/// let tag_value = build_mime_filter_tag("article", "wiki", true);
/// assert_eq!(tag_value, "article/wiki/replaceable");
/// ```
pub fn build_mime_filter_tag(category: &str, use_case: &str, replaceable: bool) -> String {
    let replaceability = if replaceable {
        REPLACEABILITY_REPLACEABLE
    } else {
        REPLACEABILITY_NONREPLACEABLE
    };
    format!("{}/{}/{}", category, use_case, replaceability)
}

/// Build a MIME filter tag value for a specific event kind
pub fn build_mime_filter_tag_for_kind(kind: u16) -> String {
    mime_type_for_kind(kind).m_tag_value()
}

/// Parse a Nostr MIME type from an `M` tag value
pub fn parse_nostr_mime(m_value: &str) -> Option<NostrMimeType> {
    let parts: Vec<&str> = m_value.split('/').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.trim().is_empty()) {
        return None;
    }
    Some(NostrMimeType {
        standard: String::new(),
        category: parts[0].trim().to_string(),
        use_case: parts[1].trim().to_string(),
        replaceability: parts[2].trim().to_string(),
    })
}

/// Extract MIME information from event tags.
///
/// Tolerant of real-world events that emit only `m` (e.g. `["m", "text/vnd.djot"]`)
/// or only `M` (e.g. `["M", "article/wiki/replaceable"]`) or both.
pub fn extract_mime_from_event(event: &Event) -> Option<NostrMimeType> {
    let mut standard = None;
    let mut nostr_mime = None;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        match slice.first().map(|s| s.as_str()) {
            Some("m") => {
                if let Some(val) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    standard = Some(val.to_string());
                }
            }
            Some("M") => {
                if let Some(value) = slice.get(1) {
                    nostr_mime = parse_nostr_mime(value);
                }
            }
            _ => {}
        }
    }
    match (nostr_mime, standard) {
        (Some(mut mime), Some(std)) => {
            mime.standard = std;
            Some(mime)
        }
        (Some(mut mime), None) => {
            mime.standard = mime_type_for_kind(event.kind.as_u16()).standard;
            Some(mime)
        }
        (None, Some(std)) => {
            let mut fallback = mime_type_for_kind(event.kind.as_u16());
            fallback.standard = std;
            Some(fallback)
        }
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mime_type_for_kind_30040() {
        let mime = mime_type_for_kind(30040);
        assert_eq!(mime.standard, "application/json");
        assert_eq!(mime.category, "meta-data");
        assert_eq!(mime.use_case, "index");
        assert_eq!(mime.replaceability, "replaceable");
        assert_eq!(mime.m_tag_value(), "meta-data/index/replaceable");
    }

    #[test]
    fn test_mime_type_for_kind_30041_and_30818() {
        let sec = mime_type_for_kind(30041);
        assert_eq!(sec.standard, "text/asciidoc");
        assert_eq!(sec.category, "article");
        assert_eq!(sec.use_case, "publication-content");
        assert_eq!(sec.replaceability, "replaceable");

        let wiki = mime_type_for_kind(30818);
        assert_eq!(wiki.standard, "text/asciidoc");
        assert_eq!(wiki.category, "article");
        assert_eq!(wiki.use_case, "wiki");
        assert_eq!(wiki.replaceability, "replaceable");
    }

    #[test]
    fn test_mime_type_for_citations_and_nkbips() {
        for kind in 30..=33 {
            let mime = mime_type_for_kind(kind);
            assert_eq!(mime.use_case, USE_CITATION);
            assert_eq!(mime.replaceability, REPLACEABILITY_NONREPLACEABLE);
        }
        assert_eq!(mime_type_for_kind(30817).standard, "text/markdown");
        assert_eq!(mime_type_for_kind(30817).use_case, USE_SPECIFICATION);
        assert_eq!(mime_type_for_kind(13004).use_case, USE_JWT);
        assert_eq!(mime_type_for_kind(32176).use_case, USE_BLOSSOM_INDEX);
        assert_eq!(mime_type_for_kind(30045).use_case, USE_DIRECTORY);
        // Superseded 30042..=30044 fall through to generic addressable mapping.
        assert_eq!(mime_type_for_kind(30042).use_case, "unknown");
    }

    #[test]
    fn test_is_replaceable_kind() {
        assert!(is_replaceable_kind(0));
        assert!(!is_replaceable_kind(1));
        assert!(is_replaceable_kind(3));
        assert!(!is_replaceable_kind(30));
        assert!(!is_replaceable_kind(33));
        assert!(!is_replaceable_kind(1111));
        assert!(is_replaceable_kind(10000));
        assert!(is_replaceable_kind(10002));
        assert!(is_replaceable_kind(13004));
        assert!(is_replaceable_kind(30000));
        assert!(is_replaceable_kind(30817));
        assert!(is_replaceable_kind(30818));
        assert!(is_replaceable_kind(32176));
        assert!(!is_replaceable_kind(40000));
    }

    #[test]
    fn test_extract_mime_tolerant_single_tag() {
        let keys = Keys::generate();
        let m_only = EventBuilder::new(Kind::Custom(30818), "# Djot")
            .tag(Tag::custom("m", vec!["text/vnd.djot"]))
            .finalize(&keys)
            .unwrap();
        let extracted = extract_mime_from_event(&m_only).expect("m-only should parse");
        assert_eq!(extracted.standard, "text/vnd.djot");
        assert_eq!(extracted.use_case, USE_WIKI);

        let cap_m_only = EventBuilder::new(Kind::Custom(30818), "= AsciiDoc")
            .tag(Tag::custom("M", vec!["article/wiki/replaceable"]))
            .finalize(&keys)
            .unwrap();
        let extracted = extract_mime_from_event(&cap_m_only).expect("M-only should parse");
        assert_eq!(extracted.standard, "text/asciidoc");
        assert_eq!(extracted.use_case, USE_WIKI);
    }

    #[test]
    fn test_parse_nostr_mime_invalid() {
        assert!(parse_nostr_mime("invalid").is_none());
        assert!(parse_nostr_mime("only/two").is_none());
        assert!(parse_nostr_mime("too/many/parts/here").is_none());
        assert!(parse_nostr_mime("a//c").is_none());
    }

    #[test]
    fn test_generate_mime_tags() {
        let tags = generate_mime_tags(30818);
        assert_eq!(tags.len(), 2);
    }
}
