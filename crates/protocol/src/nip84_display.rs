//! Pure-Rust display, context-windowing, source-label recovery, and W3C text-fragment
//! helpers for NIP-84 Highlights (Kind 9802).
//!
//! Zero Dioxus, network, or platform dependencies so every rule is fast and unit-tested.

/// High-level source category used by `/highlights` discovery filters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HighlightSourceBucket {
    #[default]
    All,
    Articles,
    WikiAndBooks,
    Web,
    Notes,
    Scripture,
}

impl HighlightSourceBucket {
    pub const ALL: &'static [Self] = &[
        Self::All,
        Self::Articles,
        Self::WikiAndBooks,
        Self::Web,
        Self::Notes,
        Self::Scripture,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Articles => "Articles",
            Self::WikiAndBooks => "Wiki & Books",
            Self::Web => "Web",
            Self::Notes => "Notes",
            Self::Scripture => "Scripture",
        }
    }
}

/// Surrounding passage window for a NIP-84 highlight.
///
/// When `context` actually contains `highlight`, [`HighlightQuote::of`] returns
/// a bounded ±160-char word-aligned window around the quote with `marked` byte
/// indices `(start, end)` pointing to the highlighted span inside `text`.
/// When `context` does not contain `highlight` (for example, a short citation
/// such as `"John 3:16 (BSB)"`), `marked` is `None` and `text` is the quote alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightQuote {
    pub text: String,
    /// Byte range `(start, end)` inside `text` representing the marked passage.
    pub marked: Option<(usize, usize)>,
}

impl HighlightQuote {
    /// Maximum surrounding characters kept on each side of the highlighted quote.
    const MAX_CONTEXT_CHARS_PER_SIDE: usize = 160;
    const ELLIPSIS: &'static str = "…";

    pub fn of(highlight: &str, context: Option<&str>, prefix: Option<&str>) -> Self {
        if highlight.is_empty() {
            return Self {
                text: context.unwrap_or_default().to_string(),
                marked: None,
            };
        }
        let Some(ctx) = context.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self {
                text: highlight.to_string(),
                marked: None,
            };
        };
        // If context is identical to the quote, there is no surrounding passage to frame.
        if ctx == highlight.trim() {
            return Self {
                text: highlight.to_string(),
                marked: None,
            };
        }

        let Some(at) = locate_in_context(ctx, highlight, prefix) else {
            return Self {
                text: highlight.to_string(),
                marked: None,
            };
        };

        window_around(ctx, at, at + highlight.len())
    }
}

fn locate_in_context(context: &str, highlight: &str, prefix: Option<&str>) -> Option<usize> {
    let clean_prefix = prefix.map(str::trim_end).filter(|s| !s.is_empty());
    if clean_prefix.is_none() {
        return context.find(highlight);
    }

    let mut positions = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = context[search_from..].find(highlight) {
        let abs = search_from + rel;
        positions.push(abs);
        // Advance by one UTF-8 char to support overlapping matches safely.
        let step = context[abs..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        search_from = abs + step;
        if search_from >= context.len() {
            break;
        }
    }

    if positions.is_empty() {
        return None;
    }
    if positions.len() == 1 {
        return Some(positions[0]);
    }
    let tail = clean_prefix.unwrap_or_default();
    positions
        .iter()
        .copied()
        .find(|&pos| context[..pos].trim_end().ends_with(tail))
        .or_else(|| positions.first().copied())
}

fn window_around(context: &str, start: usize, end: usize) -> HighlightQuote {
    let (lead_text, lead_trimmed) = trim_lead(&context[..start]);
    let (trail_text, trail_trimmed) = trim_trail(&context[end..]);
    let quote = &context[start..end];

    let prefix = if lead_trimmed {
        format!("{} ", HighlightQuote::ELLIPSIS)
    } else {
        String::new()
    };
    let suffix = if trail_trimmed {
        format!(" {}", HighlightQuote::ELLIPSIS)
    } else {
        String::new()
    };

    let raw = format!("{prefix}{lead_text}{quote}{trail_text}{suffix}");
    let trimmed_start_bytes = raw.len() - raw.trim_start().len();
    let text = raw.trim().to_string();

    let raw_mark_start = prefix.len() + lead_text.len();
    let mark_start = raw_mark_start.saturating_sub(trimmed_start_bytes);
    let mark_end = (mark_start + quote.len()).min(text.len());

    if mark_start <= mark_end && text.is_char_boundary(mark_start) && text.is_char_boundary(mark_end)
    {
        HighlightQuote {
            text,
            marked: Some((mark_start, mark_end)),
        }
    } else {
        HighlightQuote {
            text: quote.to_string(),
            marked: None,
        }
    }
}

fn trim_lead(lead: &str) -> (&str, bool) {
    let char_count = lead.chars().count();
    if char_count <= HighlightQuote::MAX_CONTEXT_CHARS_PER_SIDE {
        return (lead, false);
    }
    let skip_chars = char_count - HighlightQuote::MAX_CONTEXT_CHARS_PER_SIDE;
    let budget_byte = lead
        .char_indices()
        .nth(skip_chars)
        .map(|(idx, _)| idx)
        .unwrap_or(0);

    // Advance past any partial word at the cut boundary, then whitespace.
    let mut byte_idx = budget_byte;
    let slice = &lead[budget_byte..];
    let mut iter = slice.char_indices().peekable();
    while let Some(&(rel, ch)) = iter.peek() {
        if ch.is_whitespace() {
            byte_idx = budget_byte + rel;
            break;
        }
        byte_idx = budget_byte + rel + ch.len_utf8();
        iter.next();
    }
    while let Some(&(rel, ch)) = iter.peek() {
        if !ch.is_whitespace() {
            byte_idx = budget_byte + rel;
            break;
        }
        byte_idx = budget_byte + rel + ch.len_utf8();
        iter.next();
    }

    let cut = if byte_idx >= lead.len() {
        budget_byte
    } else {
        byte_idx
    };
    (&lead[cut..], true)
}

fn trim_trail(trail: &str) -> (&str, bool) {
    let char_count = trail.chars().count();
    if char_count <= HighlightQuote::MAX_CONTEXT_CHARS_PER_SIDE {
        return (trail, false);
    }
    let budget_byte = trail
        .char_indices()
        .nth(HighlightQuote::MAX_CONTEXT_CHARS_PER_SIDE)
        .map(|(idx, _)| idx)
        .unwrap_or(trail.len());

    // Retreat over any partial word and trailing whitespace before the cut.
    let prefix = &trail[..budget_byte];
    let mut cut = budget_byte;
    for (idx, ch) in prefix.char_indices().rev() {
        if ch.is_whitespace() {
            cut = idx;
            break;
        }
        cut = idx;
    }
    let trimmed = prefix[..cut].trim_end();
    if trimmed.is_empty() {
        (&trail[..budget_byte], true)
    } else {
        (trimmed, true)
    }
}

/// Structured external work identifier parsed from a NIP-73 `i` tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Nip73ExternalWork {
    Book { isbn: String },
    Paper { doi: String },
    Movie { isan: String },
    PodcastFeed { guid: String },
    PodcastEpisode { guid: String },
    Geohash { geohash: String },
    Url { url: String },
}

impl Nip73ExternalWork {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "isbn:") {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(Self::Book {
                    isbn: clean.to_string(),
                });
            }
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "doi:") {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(Self::Paper {
                    doi: clean.to_string(),
                });
            }
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "isan:") {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(Self::Movie {
                    isan: clean.to_string(),
                });
            }
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "podcast:item:guid:") {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(Self::PodcastEpisode {
                    guid: clean.to_string(),
                });
            }
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "podcast:guid:") {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(Self::PodcastFeed {
                    guid: clean.to_string(),
                });
            }
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "geo:") {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(Self::Geohash {
                    geohash: clean.to_string(),
                });
            }
        }
        if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
            return Some(Self::Url {
                url: trimmed.to_string(),
            });
        }
        None
    }

    pub fn display_title(&self) -> String {
        match self {
            Self::Book { isbn } => format!("ISBN {isbn}"),
            Self::Paper { doi } => format!("DOI {doi}"),
            Self::Movie { isan } => format!("ISAN {isan}"),
            Self::PodcastFeed { .. } => "Podcast".to_string(),
            Self::PodcastEpisode { .. } => "Podcast episode".to_string(),
            Self::Geohash { geohash } => format!("Location {geohash}"),
            Self::Url { url } => title_from_url(url)
                .or_else(|| site_from_url(url))
                .unwrap_or_else(|| url.clone()),
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Book { .. } => "Book",
            Self::Paper { .. } => "Paper",
            Self::Movie { .. } => "Movie",
            Self::PodcastFeed { .. } | Self::PodcastEpisode { .. } => "Podcast",
            Self::Geohash { .. } => "Place",
            Self::Url { .. } => "Web",
        }
    }

    pub fn external_href(&self) -> Option<String> {
        match self {
            Self::Paper { doi } => Some(format!("https://doi.org/{doi}")),
            Self::Url { url } => Some(url.clone()),
            _ => None,
        }
    }
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_ascii()
        && s.as_bytes()
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

const PAGE_EXTENSIONS: &[&str] = &[
    ".html", ".htm", ".shtml", ".php", ".aspx", ".asp", ".jsp", ".md",
];

const VIEW_SEGMENTS: &[&str] = &["index", "amp", "print", "view", "full", "comments", ""];

const GENERIC_SECTIONS: &[&str] = &[
    "p",
    "post",
    "posts",
    "blog",
    "blogs",
    "article",
    "articles",
    "news",
    "story",
    "stories",
    "wiki",
    "pages",
    "page",
    "watch",
    "status",
    "entry",
    "entries",
    "read",
    "docs",
    "doc",
    "archive",
    "archives",
    "content",
    "index",
    "amp",
    "view",
    "item",
    "items",
    "questions",
    "question",
    "abs",
    "pdf",
    "html",
    "en",
    "www",
    "home",
    "public",
    "s",
    "a",
    "c",
    "t",
];

const TRACKING_QUERY_KEYS: &[&str] = &[
    "fbclid",
    "gclid",
    "dclid",
    "gbraid",
    "wbraid",
    "msclkid",
    "yclid",
    "mc_cid",
    "mc_eid",
    "igshid",
    "si",
    "ref",
    "ref_src",
    "ref_url",
    "spm",
    "s",
];

/// Recover a readable title from a URL's path slug with zero network calls.
pub fn title_from_url(url: &str) -> Option<String> {
    let segments = path_segments(url);
    if segments.is_empty() {
        return None;
    }
    let last = segments.last()?;
    if let Some(title) = title_from_slug(last) {
        return Some(title);
    }
    if segments.len() >= 2 && is_view_segment(last) {
        return title_from_slug(segments[segments.len() - 2]);
    }
    None
}

/// Convert a URL or `d`-tag slug into a readable title, rejecting opaque IDs and UUIDs.
pub fn title_from_slug(slug: &str) -> Option<String> {
    let mut text = percent_decode(slug).trim().to_string();
    for ext in PAGE_EXTENSIONS {
        if text.len() > ext.len()
            && text
                .as_bytes()
                .get(text.len() - ext.len()..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(ext.as_bytes()))
        {
            text.truncate(text.len() - ext.len());
            break;
        }
    }

    let mut tokens: Vec<&str> = text
        .split(['-', '_', '+', ' ', '~'])
        .filter(|t| !t.is_empty())
        .collect();

    while tokens.last().is_some_and(|t| is_id_token(t)) {
        tokens.pop();
    }
    while tokens
        .first()
        .is_some_and(|t| t.chars().all(|c| c.is_ascii_digit()))
    {
        tokens.remove(0);
    }

    if tokens.len() < 2 {
        return None;
    }
    if tokens.iter().any(|t| t.len() > 30) {
        return None;
    }
    if tokens.iter().all(|t| {
        t.chars().all(|c| c.is_ascii_hexdigit()) && t.chars().any(|c| c.is_ascii_digit())
    }) {
        return None;
    }

    let word_count = tokens.iter().filter(|t| is_word(t)).count();
    if word_count < 2 || word_count * 3 < tokens.len() * 2 {
        return None;
    }
    if !tokens
        .iter()
        .any(|t| t.chars().filter(|c| c.is_alphabetic()).count() >= 3)
    {
        return None;
    }

    let joined = tokens.join(" ");
    let mut chars = joined.chars();
    let first = chars.next()?;
    let mut out = String::with_capacity(joined.len());
    for c in first.to_uppercase() {
        out.push(c);
    }
    out.push_str(chars.as_str());
    Some(out)
}

/// Extract a clean site / publication label from a URL (`medium.com/feenk` or `example.com`).
pub fn site_from_url(url: &str) -> Option<String> {
    let after_scheme = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return None;
    }
    // Strip optional userinfo and port.
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port
        .split(':')
        .next()
        .unwrap_or(host_port)
        .trim()
        .to_ascii_lowercase();
    let clean_host = host.strip_prefix("www.").unwrap_or(&host);
    if clean_host.is_empty() {
        return None;
    }

    let segments = path_segments(url);
    if segments.len() < 2 {
        return Some(clean_host.to_string());
    }
    let first = percent_decode(segments[0]);
    let lower = first.to_ascii_lowercase();
    let is_pub = is_valid_section_segment(&first)
        && !first.chars().all(|c| c.is_ascii_digit())
        && !is_locale_segment(&first)
        && !GENERIC_SECTIONS.contains(&lower.as_str());

    if is_pub {
        Some(format!("{clean_host}/{first}"))
    } else {
        Some(clean_host.to_string())
    }
}

/// Strip common tracking query parameters (`utm_*`, `fbclid`, `gclid`, etc.) and URL fragments
/// so multiple highlights on the same web page resolve to one canonical source key.
pub fn clean_tracking_params(url: &str) -> String {
    let without_fragment = url.split('#').next().unwrap_or(url).trim();
    let Some((base, query)) = without_fragment.split_once('?') else {
        return without_fragment.trim_end_matches('/').to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
            !key.starts_with("utm_") && !TRACKING_QUERY_KEYS.contains(&key.as_str())
        })
        .collect();
    if kept.is_empty() {
        base.trim_end_matches('/').to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    }
}

/// Build a W3C Scroll-to-Text-Fragment URL (`#:~:text=…`) so tapping an external web source
/// opens the browser scrolled straight to the highlighted passage.
pub fn build_text_fragment_url(
    url: &str,
    quote: &str,
    prefix: Option<&str>,
    suffix: Option<&str>,
) -> String {
    let base = url.split('#').next().unwrap_or(url).trim();
    let normalized = collapse_whitespace(quote);
    if normalized.is_empty() {
        return base.to_string();
    }

    let words: Vec<&str> = normalized.split_whitespace().collect();
    let directive = if words.len() <= 14 && normalized.len() <= 120 {
        let mut parts = String::new();
        if let Some(p) = prefix.map(collapse_whitespace).filter(|s| !s.is_empty()) {
            parts.push_str(&encode_text_fragment_token(&p));
            parts.push_str("-,");
        }
        parts.push_str(&encode_text_fragment_token(&normalized));
        if let Some(s) = suffix.map(collapse_whitespace).filter(|s| !s.is_empty()) {
            parts.push_str(",-");
            parts.push_str(&encode_text_fragment_token(&s));
        }
        parts
    } else {
        // Long passages use start,end anchors (first 5 words, last 5 words).
        let head = words.iter().take(5).copied().collect::<Vec<_>>().join(" ");
        let tail = words
            .iter()
            .rev()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "{},{}",
            encode_text_fragment_token(&head),
            encode_text_fragment_token(&tail)
        )
    };

    format!("{base}#:~:text={directive}")
}

/// Singular human label for a Nostr event kind referenced by a highlight.
pub fn singular_kind_label(kind: u16) -> &'static str {
    match kind {
        1 => "Note",
        11 => "Thread",
        20 => "Photo",
        21 | 22 | 34235 | 34236 => "Video",
        30..=33 => "Citation",
        1111 => "Comment",
        1301 => "Workout",
        30023 => "Article",
        30040 => "Publication",
        30041 => "Chapter",
        30817 => "Protocol Spec",
        30818 => "Wiki",
        39701 => "Web Bookmark",
        _ => "Nostr Event",
    }
}

fn path_segments(url: &str) -> Vec<&str> {
    let Some(scheme_pos) = url.find("://") else {
        return Vec::new();
    };
    let rest = &url[scheme_pos + 3..];
    let Some(slash_pos) = rest.find('/') else {
        return Vec::new();
    };
    let path_and_more = &rest[slash_pos..];
    let end = path_and_more.find(['?', '#']).unwrap_or(path_and_more.len());
    path_and_more[..end]
        .split('/')
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_view_segment(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    let base = PAGE_EXTENSIONS
        .iter()
        .find_map(|ext| lower.strip_suffix(ext))
        .unwrap_or(&lower);
    VIEW_SEGMENTS.contains(&base) || base.chars().all(|c| c.is_ascii_digit())
}

fn is_id_token(token: &str) -> bool {
    token.chars().all(|c| c.is_ascii_digit())
        || (token.len() >= 8
            && token.chars().any(|c| c.is_ascii_digit())
            && token.chars().any(|c| c.is_alphabetic()))
}

fn is_word(token: &str) -> bool {
    let letters = token.chars().filter(|c| c.is_alphabetic()).count();
    letters * 4 >= token.chars().count() * 3
}

fn is_valid_section_segment(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let rest_len = s.len().saturating_sub(first.len_utf8());
    if first == '@' {
        if !(1..=39).contains(&rest_len) {
            return false;
        }
        let mut r = chars;
        let Some(second) = r.next() else {
            return false;
        };
        second.is_ascii_alphanumeric()
            && r.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    } else {
        if s.len() < 2 || s.len() > 40 || !first.is_ascii_alphanumeric() {
            return false;
        }
        chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    }
}

fn is_locale_segment(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() == 2 {
        return bytes[0].is_ascii_lowercase() && bytes[1].is_ascii_lowercase();
    }
    if bytes.len() == 5 {
        return bytes[0].is_ascii_lowercase()
            && bytes[1].is_ascii_lowercase()
            && matches!(bytes[2], b'-' | b'_')
            && bytes[3].is_ascii_alphabetic()
            && bytes[4].is_ascii_alphabetic();
    }
    false
}

fn percent_decode(text: &str) -> String {
    if !text.contains('%') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            return text.to_string();
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn encode_text_fragment_token(s: &str) -> String {
    // Percent-encode RFC 3986 reserved plus `-` and `,` (which are text-fragment syntax delimiters).
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_window_marks_exact_passage_and_trims_long_context() {
        let lead = "word ".repeat(60);
        let trail = "after ".repeat(60);
        let quote = "new architectures of freedom";
        let context = format!("{lead}{quote} {trail}");

        let res = HighlightQuote::of(quote, Some(&context), None);
        let (start, end) = res.marked.expect("quote located inside context");
        assert_eq!(&res.text[start..end], quote);
        assert!(res.text.starts_with("… "));
        assert!(res.text.ends_with(" …"));
        assert!(res.text.len() < context.len());
    }

    #[test]
    fn quote_window_disambiguates_repeated_occurrences_with_prefix() {
        let context = "First alpha target here, then later beta target there.";
        let res = HighlightQuote::of("target", Some(context), Some("beta"));
        let (start, end) = res.marked.expect("located second target");
        assert_eq!(&res.text[start..end], "target");
        assert!(res.text[..start].ends_with("beta "));
    }

    #[test]
    fn citation_context_without_quote_leaves_marked_none() {
        let res = HighlightQuote::of("In the beginning was the Word", Some("John 1:1 (BSB)"), None);
        assert_eq!(res.text, "In the beginning was the Word");
        assert_eq!(res.marked, None);
    }

    #[test]
    fn source_labels_recover_titles_and_publications_without_network() {
        assert_eq!(
            title_from_url("https://medium.com/feenk/rewilding-software-engineering-083b86c81c43")
                .as_deref(),
            Some("Rewilding software engineering")
        );
        assert_eq!(
            site_from_url("https://medium.com/feenk/rewilding-software-engineering-083b86c81c43")
                .as_deref(),
            Some("medium.com/feenk")
        );
        assert_eq!(
            site_from_url("https://www.example.com/blog/how-nostr-works").as_deref(),
            Some("example.com")
        );
        assert_eq!(title_from_slug("bitcoin-here-now").as_deref(), Some("Bitcoin here now"));
        assert_eq!(title_from_slug("550e8400-e29b-41d4-a716-446655440000"), None);
    }

    #[test]
    fn clean_tracking_params_and_build_text_fragment_url() {
        assert_eq!(
            clean_tracking_params("https://example.com/post?utm_source=x&id=42&fbclid=abc#top"),
            "https://example.com/post?id=42"
        );
        let frag = build_text_fragment_url(
            "https://example.com/post",
            "sovereign writing matters",
            None,
            None,
        );
        assert_eq!(
            frag,
            "https://example.com/post#:~:text=sovereign%20writing%20matters"
        );
    }

    #[test]
    fn parses_nip73_external_works() {
        assert_eq!(
            Nip73ExternalWork::parse("isbn:9780765382030"),
            Some(Nip73ExternalWork::Book {
                isbn: "9780765382030".into()
            })
        );
        let paper = Nip73ExternalWork::parse("doi:10.1000/182").unwrap();
        assert_eq!(paper.external_href().as_deref(), Some("https://doi.org/10.1000/182"));
    }
}
