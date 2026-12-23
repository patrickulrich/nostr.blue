//! Nostr entities as they are written in prose: with a `nostr:` scheme, or
//! as a bare bech32 word.

use std::sync::LazyLock;
use regex::Regex;

/// A `nostr:` URI: the scheme and a bech32 entity — `npub1`, `nprofile1`,
/// `note1`, `nevent1` or `naddr1`.
pub static NOSTR_URI_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)nostr:(npub1|nprofile1|note1|nevent1|naddr1)[a-zA-Z0-9]+")
        .expect("Failed to compile nostr URI regex")
});

/// The same entities on their own, without the scheme.
pub static BARE_BECH32_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(npub1|nprofile1|note1|nevent1|naddr1)[a-zA-Z0-9]+")
        .expect("Failed to compile bare bech32 regex")
});

/// A URL as it ends in prose: the punctuation that closes the sentence it
/// sits in is not part of it.
pub fn clean_url_trailing_punctuation(url: &str) -> &str {
    url.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"', '>'])
}
