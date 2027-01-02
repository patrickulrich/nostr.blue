//! Nostr entities as they are written in prose: with a `nostr:` scheme, or
//! as a bare bech32 word.

use std::sync::LazyLock;
use regex::Regex;

/// A `nostr:` URI: the scheme and a bech32 entity — `npub1`, `nprofile1`,
/// `note1`, `nevent1` or `naddr1` — restricted to the valid Bech32 data
/// alphabet (`qpzry9x8gf2tvdw0s3jn54khce6mua7l`) so trailing non-bech32 prose
/// characters (`b`, `i`, `o`, `1`, etc.) are never greedily swallowed.
pub static NOSTR_URI_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)nostr:(npub1|nprofile1|note1|nevent1|naddr1)[qpzry9x8gf2tvdw0s3jn54khce6mua7l]+")
        .expect("Failed to compile nostr URI regex")
});

/// The same entities on their own, without the scheme.
pub static BARE_BECH32_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(npub1|nprofile1|note1|nevent1|naddr1)[qpzry9x8gf2tvdw0s3jn54khce6mua7l]+")
        .expect("Failed to compile bare bech32 regex")
});

/// A URL as it ends in prose: the punctuation that closes the sentence it
/// sits in is not part of it. Preserves balanced closing parentheses inside
/// URLs (e.g. Wikipedia links) while stripping unmatched trailing `)` and
/// typographic/curly closing quotes.
pub fn clean_url_trailing_punctuation(url: &str) -> &str {
    let mut s = url;
    let opens = s.bytes().filter(|&b| b == b'(').count();
    let mut closes = s.bytes().filter(|&b| b == b')').count();
    loop {
        let before_len = s.len();
        s = s.trim_end_matches([
            '.', ',', ';', ':', '!', '?', ']', '}', '\'', '"', '>', '”', '’', '»', '›',
        ]);
        while s.ends_with(')') && closes > opens {
            s = &s[..s.len() - 1];
            closes -= 1;
        }
        if s.len() == before_len {
            break;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_url_preserves_balanced_parens_and_strips_curly_quotes() {
        assert_eq!(
            clean_url_trailing_punctuation("https://en.wikipedia.org/wiki/Rust_(programming_language)"),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(
            clean_url_trailing_punctuation("https://en.wikipedia.org/wiki/Rust_(programming_language))."),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(
            clean_url_trailing_punctuation("https://example.com/post”."),
            "https://example.com/post"
        );
        assert_eq!(
            clean_url_trailing_punctuation("https://example.com/post’"),
            "https://example.com/post"
        );
    }

    #[test]
    fn bech32_pattern_stops_before_non_bech32_chars() {
        let m = NOSTR_URI_PATTERN
            .find("nostr:npub1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqbig")
            .unwrap();
        // 'b' and 'i' are invalid in the Bech32 alphabet; match must stop before 'b'.
        assert!(!m.as_str().ends_with("big"));
    }

    #[test]
    fn clean_url_trailing_punctuation_is_linear_on_many_closing_parens() {
        let huge = format!("https://example.com/wiki/Rust_(lang){}", ").".repeat(25_000));
        assert_eq!(
            clean_url_trailing_punctuation(&huge),
            "https://example.com/wiki/Rust_(lang)"
        );
    }
}
