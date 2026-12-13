//! A search result's text with its match marked, and an ellipsis where the
//! text was cut to make room for it.

use crate::utils::format::{ceil_char_boundary, floor_char_boundary};
use crate::utils::text::find_match_byte_range;
use dioxus::prelude::*;

/// How much text is kept on each side of a match.
pub const SNIPPET_CONTEXT: usize = 50;

/// A text around its first match of a query, in the parts a `<mark>` needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snippet {
    /// What comes before the match — an ellipsis first when the text was
    /// cut to fit.
    pub before: String,
    /// The match, as it reads in the text.
    pub matched: String,
    /// What comes after the match — an ellipsis last when the text was cut.
    pub after: String,
}

/// The `context` bytes on each side (on character boundaries) of the first
/// match of `query` in `text`, without regard to case. `None` when there
/// is no match — or nothing to look for.
pub fn snippet_around(text: &str, query: &str, context: usize) -> Option<Snippet> {
    let (match_start, match_end) = find_match_byte_range(text, query)?;
    let start = floor_char_boundary(text, match_start.saturating_sub(context));
    let end = ceil_char_boundary(text, match_end.saturating_add(context));
    Some(Snippet {
        before: format!("{}{}", ellipsis_if(start > 0), &text[start..match_start]),
        matched: text[match_start..match_end].to_string(),
        after: text[match_end..end].to_string() + ellipsis_if(end < text.len()),
    })
}

/// The head of `text`, at most `max_chars` characters, with an ellipsis
/// when that cut some of it.
pub fn snippet_head(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}{}", &text[..cut], "..."),
        None => text.to_string(),
    }
}

fn ellipsis_if(cut: bool) -> &'static str {
    if cut {
        "..."
    } else {
        ""
    }
}

/// `text` with its first match of `query` marked — or its head, when
/// `query` does not match it.
#[component]
pub fn HighlightedSnippet(text: String, query: String) -> Element {
    let (before, matched, after) = match snippet_around(&text, &query, SNIPPET_CONTEXT) {
        Some(snippet) => (snippet.before, snippet.matched, snippet.after),
        None => (String::new(), String::new(), snippet_head(&text, 150)),
    };
    rsx! {
        span {
            "{before}"
            if !matched.is_empty() {
                mark { class: "bg-yellow-200 dark:bg-yellow-800 rounded px-0.5", "{matched}" }
            }
            "{after}"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The match, with the text around it on both sides.
    #[test]
    fn the_match_is_marked_with_its_surroundings() {
        let snippet = snippet_around("In the beginning God created", "god", 50).unwrap();
        assert_eq!(snippet.before, "In the beginning ");
        assert_eq!(snippet.matched, "God");
        assert_eq!(snippet.after, " created");
    }

    /// Only the context is kept, and an ellipsis says where the text was cut.
    #[test]
    fn far_text_is_cut_with_an_ellipsis() {
        let text = format!("{}MATCH{}", "a".repeat(80), "b".repeat(80));
        let snippet = snippet_around(&text, "match", 10).unwrap();
        assert_eq!(snippet.before, format!("...{}", "a".repeat(10)));
        assert_eq!(snippet.matched, "MATCH");
        assert_eq!(snippet.after, format!("{}...", "b".repeat(10)));
    }

    /// The context ends on character boundaries: nothing is cut in half.
    #[test]
    fn the_cut_lands_between_characters() {
        // `🌍` is four bytes; the match starts at byte 40.
        let text = format!("{}match{}", "🌍".repeat(10), "🌍".repeat(10));
        let snippet = snippet_around(&text, "MATCH", 6).unwrap();
        assert_eq!(snippet.before, format!("...{}", "🌍".repeat(2)));
        assert_eq!(snippet.matched, "match");
        assert_eq!(snippet.after, format!("{}...", "🌍".repeat(2)));
        // A context that reaches past both ends keeps the whole text, with
        // no ellipsis: nothing was cut.
        let whole = snippet_around(&text, "match", 100).unwrap();
        assert_eq!(whole.before, "🌍".repeat(10));
        assert_eq!(whole.after, "🌍".repeat(10));
    }

    /// A match past the first characters of the text: non-ASCII case
    /// folding changes byte offsets, never the characters marked.
    #[test]
    fn a_non_ascii_match_marks_whole_characters() {
        let text = "héllo WÖRLD and more";
        let snippet = snippet_around(text, "wörld", 50).unwrap();
        assert_eq!(snippet.before, "héllo ");
        assert_eq!(snippet.matched, "WÖRLD");
        assert_eq!(snippet.after, " and more");
    }

    #[test]
    fn no_match_and_no_query_are_none() {
        assert!(snippet_around("nothing here", "query", 50).is_none());
        assert!(snippet_around("anything", "", 50).is_none());
    }

    /// The head of a long text is cut at a character, with an ellipsis.
    #[test]
    fn the_head_is_cut_at_a_character() {
        assert_eq!(snippet_head("short", 10), "short");
        assert_eq!(snippet_head("éééééé", 3), "ééé...");
    }
}
