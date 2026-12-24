//! Format utilities
//!
//! Provides formatting functions for display strings.

/// Format server URL for user-friendly display
/// Removes protocol prefixes and trailing slashes
pub fn display_server_url(url: &str) -> String {
    url.replace("https://", "")
        .replace("http://", "")
        .trim_end_matches('/')
        .to_string()
}

/// Truncate `s` to at most `max_bytes` bytes without splitting a UTF-8 codepoint.
///
/// Use this instead of `&s[..N.min(s.len())]` for any string that may contain
/// multibyte UTF-8 (user content, JSON, URLs, etc.). Hex/bech32 strings are
/// ASCII-safe, but using this helper everywhere eliminates the
/// `byte index N is not a char boundary` panic class entirely.
///
/// # Example
/// ```
/// use nostrblue_protocol::format::safe_slice;
/// let emoji = "hello🌍world";
/// assert_eq!(safe_slice(emoji, 8), "hello");
/// assert_eq!(safe_slice(emoji, 100), "hello🌍world");
/// ```
pub fn safe_slice(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The nearest valid UTF-8 char boundary at or before `byte_idx`.
///
/// Snapping a caret or a slice index this way is what keeps multi-byte
/// characters — Hebrew, Greek, emoji — from panicking a slice or being cut
/// in half. `byte_idx` past the end clamps to the end.
pub fn floor_char_boundary(s: &str, byte_idx: usize) -> usize {
    let mut idx = byte_idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// The nearest valid UTF-8 char boundary at or after `byte_idx` — the
/// other end of a slice whose start was snapped with
/// [`floor_char_boundary`]. `byte_idx` past the end clamps to the end.
pub fn ceil_char_boundary(s: &str, byte_idx: usize) -> usize {
    let mut idx = byte_idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

/// Format bytes into a human-readable binary size string.
pub fn format_bytes(bytes: usize) -> String {
    let units = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    let mut value = bytes as f64;
    let mut unit_index = 0usize;
    while value >= 1024.0 && unit_index < units.len() - 1 {
        value /= 1024.0;
        unit_index += 1;
    }
    if unit_index == 0 {
        format!("{} {}", bytes, units[unit_index])
    } else {
        format!("{value:.1} {}", units[unit_index])
    }
}
/// Format a millisatoshi amount as satoshis with at most three decimal places
/// and no trailing zeros (e.g., `0` -> `"0"`, `500` -> `"0.5"`, `1_250` -> `"1.25"`, `21_000` -> `"21"`).
pub fn msats_to_sats_string(msats: u64) -> String {
    let whole = msats / 1_000;
    let frac = msats % 1_000;
    if frac == 0 {
        return whole.to_string();
    }
    let frac_str = format!("{frac:03}");
    let trimmed = frac_str.trim_end_matches('0');
    format!("{whole}.{trimmed}")
}
/// Format satoshi amount with thousands separator (e.g., 1,234,567)
pub fn format_sats_with_separator(sats: u64) -> String {
    let s = sats.to_string();
    let mut result = String::new();
    for (count, c) in s.chars().rev().enumerate() {
        if count > 0 && count % 3 == 0 {
            result.push(',');
        }
        result.push(c);
    }
    result.chars().rev().collect()
}
/// Format satoshi amount in compact form (e.g., 1M, 234k)
pub fn format_sats_compact(sats: u64) -> String {
    if sats >= 1_000_000 {
        format!("{}M", sats / 1_000_000)
    } else if sats >= 1_000 {
        format!("{}k", sats / 1_000)
    } else {
        sats.to_string()
    }
}
/// Format satoshi amount in human-readable compact form with decimals (e.g., "1.5M", "2.3k")
/// No suffix - just the compact number representation
pub fn format_sats_human(sats: u64) -> String {
    if sats >= 1_000_000 {
        format!("{:.1}M", sats as f64 / 1_000_000.0)
    } else if sats >= 1_000 {
        format!("{:.1}k", sats as f64 / 1_000.0)
    } else {
        sats.to_string()
    }
}
/// Format satoshi amount with "sats" suffix in human-readable form
/// For very large amounts (>=100M sats), displays as BTC instead
/// Examples: "1.5M sats", "2.3K sats", "123 sats", "1.00000000 BTC"
pub fn format_sats_with_unit(sats: u64) -> String {
    if sats >= 100_000_000 {
        format!("{:.8} BTC", sats as f64 / 100_000_000.0)
    } else if sats >= 1_000_000 {
        format!("{:.2}M sats", sats as f64 / 1_000_000.0)
    } else if sats >= 1_000 {
        format!("{:.1}K sats", sats as f64 / 1_000.0)
    } else {
        format!("{} sats", sats)
    }
}
/// Truncate `s` in the middle keeping `head_chars` leading and `tail_chars`
/// trailing Unicode scalar values separated by `sep` (e.g. `"…"` or `"..."`),
/// returning `s` unchanged when it is already short enough. Never panics on
/// multibyte UTF-8.
pub fn truncate_mid(s: &str, head_chars: usize, tail_chars: usize, sep: &str) -> String {
    let char_count = s.chars().count();
    if char_count
        <= head_chars
            .saturating_add(tail_chars)
            .saturating_add(sep.chars().count())
    {
        return s.to_string();
    }
    let head: String = s.chars().take(head_chars).collect();
    let tail: String = s.chars().skip(char_count - tail_chars).collect();
    format!("{head}{sep}{tail}")
}

/// Truncates a pubkey/hex string to show first 8 and last 8 chars
/// Returns "abcd1234...wxyz5678" format for long strings
pub fn truncate_pubkey(pubkey: &str) -> String {
    truncate_mid(pubkey, 8, 8, "...")
}
/// Truncates a git commit hash to the first 7 characters
/// Standard short-form for git commits (e.g., "abc1234")
///
/// Char-boundary safe: commit hashes come from remote NIP-34 events, and a
/// crafted value with multibyte characters must not panic the client.
pub fn truncate_commit(hash: &str) -> String {
    safe_slice(hash, 7).to_string()
}
/// Truncates text at a word boundary to avoid breaking words
/// Returns text with "..." suffix if truncated
/// Fully char-aware implementation - no byte slicing for UTF-8 safety
pub fn truncate_with_word_break(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    let last_space_pos = chars[..max_chars]
        .iter()
        .enumerate()
        .rev()
        .find(|(_, c)| **c == ' ')
        .map(|(i, _)| i);
    let truncate_at = last_space_pos.unwrap_or(max_chars);
    let result: String = chars[..truncate_at].iter().collect();
    format!("{}...", result)
}
/// Shortens a URL for display by stripping protocol and truncating
/// Uses UTF-8 safe character-based slicing to avoid panic on multi-byte chars
pub fn shorten_url(url: &str, max_len: usize) -> String {
    let url = url
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    if max_len <= 3 {
        return url.chars().take(max_len).collect();
    }
    if url.is_ascii() && url.len() > max_len {
        return format!("{}...", &url[..max_len.saturating_sub(3)]);
    }
    let char_count = url.chars().count();
    if char_count > max_len {
        format!(
            "{}...",
            url.chars()
                .take(max_len.saturating_sub(3))
                .collect::<String>()
        )
    } else {
        url.to_string()
    }
}

/// Truncates any identifier string to the first N characters safely
/// Uses UTF-8 safe character-based slicing to avoid panic on multi-byte chars
/// Returns the original string if it's already within the length limit
///
/// # Examples
/// ```
/// use nostrblue_protocol::format::truncate_id;
/// let short = truncate_id("abc123def456", 8);
/// assert_eq!(short, "abc123de");
///
/// let already_short = truncate_id("abc", 8);
/// assert_eq!(already_short, "abc");
/// ```
pub fn truncate_id(id: &str, len: usize) -> String {
    if id.is_empty() || len == 0 {
        return String::new();
    }
    if id.is_ascii() {
        if id.len() <= len {
            return id.to_string();
        }
        return id[..len].to_string();
    }
    id.chars().take(len).collect()
}

/// `text` as HTML text, or as a double-quoted attribute value: `&`, `<`,
/// `>`, `"` and `'` become their entities.
pub fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {

    #[test]
    fn char_boundary_snaps() {
        // h(1) + é(2) + l + l + o
        assert_eq!(floor_char_boundary("h\u{e9}llo", 100), 6);
        assert_eq!(floor_char_boundary("h\u{e9}llo", 1), 1);
        assert_eq!(floor_char_boundary("h\u{e9}llo", 2), 1, "inside é (2 bytes)");
        assert_eq!(floor_char_boundary("\u{1F600}", 2), 0, "inside emoji");
        assert_eq!(floor_char_boundary("", 3), 0);

        assert_eq!(ceil_char_boundary("h\u{e9}llo", 2), 3, "inside é: on to the next char");
        assert_eq!(ceil_char_boundary("\u{1F600}", 2), 4);
        assert_eq!(ceil_char_boundary("h\u{e9}llo", 100), 6);
        assert_eq!(ceil_char_boundary("h\u{e9}llo", 1), 1);
        // A slice between the two snaps never panics: slicing at a
        // non-boundary would, so every pair of offsets getting through the
        // loop is the assertion.
        let text = "a\u{1F600}b\u{e9}";
        for start in 0..=text.len() {
            for end in 0..=text.len() {
                let from = floor_char_boundary(text, start);
                let _slice = &text[from..ceil_char_boundary(text, end).max(from)];
            }
        }
    }
    use super::*;

    #[test]
    fn truncate_commit_keeps_the_short_form() {
        assert_eq!(truncate_commit("abc1234def5678"), "abc1234");
        assert_eq!(truncate_commit("abc1234"), "abc1234");
        assert_eq!(truncate_commit("abc"), "abc");
        assert_eq!(truncate_commit(""), "");
    }

    /// T9: `msats_to_sats_string` formats exact millisatoshis with up to 3 decimals and no trailing zeros.
    #[test]
    fn t9_msats_to_sats_string_formatting() {
        assert_eq!(msats_to_sats_string(0), "0");
        assert_eq!(msats_to_sats_string(500), "0.5");
        assert_eq!(msats_to_sats_string(1_000), "1");
        assert_eq!(msats_to_sats_string(1_250), "1.25");
        assert_eq!(msats_to_sats_string(21_000), "21");
        assert_eq!(msats_to_sats_string(1), "0.001");
        assert_eq!(msats_to_sats_string(1_005), "1.005");
    }

    #[test]
    fn truncate_commit_does_not_panic_on_multibyte_hash() {
        // Each emoji is 4 bytes; byte 7 falls inside the second one, so the
        // cut backs off to the preceding char boundary instead of panicking.
        assert_eq!(truncate_commit("🌍🌍🌍🌍abc"), "🌍");
        assert_eq!(truncate_commit("éééééééé"), "ééé");
    }
}
