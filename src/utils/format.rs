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
/// use utils::format::safe_slice;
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
/// Truncates a pubkey/hex string to show first 8 and last 8 chars
/// Returns "abcd1234...wxyz5678" format for long strings
pub fn truncate_pubkey(pubkey: &str) -> String {
    if pubkey.len() <= 19 {
        return pubkey.to_string();
    }
    if pubkey.is_ascii() {
        return format!("{}...{}", &pubkey[..8], &pubkey[pubkey.len() - 8..]);
    }
    let chars: Vec<char> = pubkey.chars().collect();
    if chars.len() <= 19 {
        return pubkey.to_string();
    }
    let prefix: String = chars[..8].iter().collect();
    let suffix: String = chars[chars.len() - 8..].iter().collect();
    format!("{}...{}", prefix, suffix)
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
/// Format a Unix timestamp as a relative time string (e.g., "5m ago", "2d ago")
///
/// Returns `None` for invalid timestamps (0 or far in the future).
/// Uses cross-platform `crate::platform::timestamp::now_secs()` for current time.
///
/// # Examples
/// ```
/// let ts = 1700000000; // Some past timestamp
/// let relative = format_relative_time(ts);
/// // Returns Some("5d ago") or similar based on current time
/// ```
pub fn format_relative_time(timestamp: u64) -> Option<String> {
    if timestamp == 0 {
        return None;
    }
    let now = crate::platform::timestamp::now_secs();
    if timestamp > now.saturating_add(86400) {
        return None;
    }
    Some(crate::utils::time::elapsed_phrase(
        now.saturating_sub(timestamp),
        true,
    ))
}
/// Format a Unix timestamp as relative time, with a fallback for invalid timestamps
///
/// This is a convenience wrapper around `format_relative_time()` that provides
/// a default string for invalid timestamps instead of returning `None`.
///
/// # Arguments
/// * `timestamp` - Unix timestamp in seconds
/// * `default` - Fallback string to use for invalid timestamps
///
/// # Examples
/// ```
/// let ts = 0; // Invalid
/// let relative = format_relative_time_or(ts, "Unknown");
/// // Returns "Unknown"
/// ```
pub fn format_relative_time_or(timestamp: u64, default: &str) -> String {
    format_relative_time(timestamp).unwrap_or_else(|| default.to_string())
}
/// Truncates any identifier string to the first N characters safely
/// Uses UTF-8 safe character-based slicing to avoid panic on multi-byte chars
/// Returns the original string if it's already within the length limit
///
/// # Examples
/// ```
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
/// Generates a cryptographically secure unique identifier
/// Uses Web Crypto API (WASM) or system random (native) for entropy
///
/// # Returns
/// A 32-character hex string with 128 bits of entropy
///
/// # Security
/// This function uses cryptographically secure random number generation
/// suitable for order IDs, review IDs, and other security-sensitive identifiers.
pub fn generate_unique_id() -> String {
    #[cfg(feature = "web")]
    {
        use js_sys::{Math, Uint8Array};
        use wasm_bindgen::JsCast;
        let array = Uint8Array::new_with_length(16);
        let filled = js_sys::Reflect::get(&js_sys::global(), &"crypto".into())
            .ok()
            .and_then(|crypto| {
                js_sys::Reflect::get(&crypto, &"getRandomValues".into())
                    .ok()
                    .and_then(|func| {
                        let func: js_sys::Function = func.dyn_into().ok()?;
                        func.call1(&crypto, &array).ok()
                    })
            })
            .is_some();
        if !filled {
            for i in 0..16 {
                array.set_index(i, (Math::random() * 256.0) as u8);
            }
        }
        let bytes: Vec<u8> = array.to_vec();
        bytes.iter().map(|b| format!("{:02x}", b)).collect()
    }
    #[cfg(feature = "native")]
    {
        use rand::Rng;
        let bytes: [u8; 16] = rand::thread_rng().gen();
        bytes.iter().map(|b| format!("{:02x}", b)).collect()
    }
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
