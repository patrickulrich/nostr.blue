/// Convert a UTF-16 code unit index from DOM APIs into a UTF-8 byte index for Rust strings.
pub fn utf16_to_utf8_index(text: &str, utf16_index: usize) -> usize {
    let mut utf16_count = 0;
    let mut utf8_byte_index = 0;
    for ch in text.chars() {
        if utf16_count >= utf16_index {
            break;
        }
        utf16_count += ch.len_utf16();
        utf8_byte_index += ch.len_utf8();
    }
    utf8_byte_index.min(text.len())
}

/// Convert a UTF-8 byte index for Rust strings into a UTF-16 code unit index for DOM APIs.
pub fn utf8_to_utf16_index(text: &str, utf8_index: usize) -> usize {
    let utf8_index = utf8_index.min(text.len());
    let mut utf16_count = 0;
    let mut utf8_byte_index = 0;
    for ch in text.chars() {
        if utf8_byte_index >= utf8_index {
            break;
        }
        utf16_count += ch.len_utf16();
        utf8_byte_index += ch.len_utf8();
    }
    utf16_count
}

/// Find a case-insensitive match and return byte offsets safe for slicing.
/// Iterates the original haystack directly to ensure byte offsets are correct,
/// even when case-folding changes character counts (e.g., ß → ss).
/// Returns (start_byte, end_byte) or None if no match.
///
/// The shared matcher for the search-result highlighters: offsets are always
/// taken from the original text, so a query whose lowercasing changes byte
/// lengths can never misalign a slice.
pub fn find_match_byte_range(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    let needle_lower: Vec<char> = needle.to_lowercase().chars().collect();
    if needle_lower.is_empty() {
        return None;
    }
    let char_indices: Vec<(usize, char)> = haystack.char_indices().collect();
    if char_indices.is_empty() {
        return None;
    }
    let mut match_start_idx: Option<usize> = None;
    let mut needle_pos = 0;
    for (idx, &(_byte_pos, c)) in char_indices.iter().enumerate() {
        let c_lower: Vec<char> = c.to_lowercase().collect();
        let mut matched_in_this_char = false;
        for lc in &c_lower {
            if needle_pos < needle_lower.len() && *lc == needle_lower[needle_pos] {
                if needle_pos == 0 {
                    match_start_idx = Some(idx);
                }
                needle_pos += 1;
                matched_in_this_char = true;
            } else if matched_in_this_char {
                needle_pos = 0;
                match_start_idx = None;
                if *lc == needle_lower[0] {
                    match_start_idx = Some(idx);
                    needle_pos = 1;
                }
            }
        }
        if !matched_in_this_char && c_lower.iter().all(|lc| *lc != needle_lower[0]) {
            needle_pos = 0;
            match_start_idx = None;
        } else if !matched_in_this_char {
            needle_pos = 0;
            match_start_idx = None;
            for lc in &c_lower {
                if *lc == needle_lower[0] {
                    match_start_idx = Some(idx);
                    needle_pos = 1;
                    break;
                }
            }
        }
        if needle_pos == needle_lower.len() {
            let start_idx = match_start_idx.unwrap();
            let start_byte = char_indices[start_idx].0;
            let end_byte = if idx + 1 < char_indices.len() {
                char_indices[idx + 1].0
            } else {
                haystack.len()
            };
            return Some((start_byte, end_byte));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_to_utf8_ascii() {
        assert_eq!(utf16_to_utf8_index("hello", 3), 3);
        assert_eq!(utf16_to_utf8_index("hello", 100), 5);
    }

    #[test]
    fn utf16_to_utf8_emoji() {
        // "a😀b": 😀 is 4 UTF-8 bytes / 2 UTF-16 units
        let s = "a\u{1F600}b";
        assert_eq!(utf16_to_utf8_index(s, 1), 1);
        assert_eq!(utf16_to_utf8_index(s, 3), 5); // after emoji
        assert_eq!(utf16_to_utf8_index(s, 4), 6);
    }

    #[test]
    fn utf8_to_utf16_ascii() {
        assert_eq!(utf8_to_utf16_index("hello", 3), 3);
        assert_eq!(utf8_to_utf16_index("hello", 100), 5);
    }

    #[test]
    fn utf8_to_utf16_emoji() {
        let s = "a\u{1F600}b";
        assert_eq!(utf8_to_utf16_index(s, 1), 1);
        assert_eq!(utf8_to_utf16_index(s, 5), 3);
        assert_eq!(utf8_to_utf16_index(s, 6), 4);
    }

    #[test]
    fn conversions_round_trip() {
        let s = "héllo 😀 wörld";
        for byte_idx in 0..=s.len() {
            if !s.is_char_boundary(byte_idx) {
                continue;
            }
            let utf16 = utf8_to_utf16_index(s, byte_idx);
            let back = utf16_to_utf8_index(s, utf16);
            assert_eq!(back, byte_idx);
        }
    }

    #[test]
    fn match_range_is_ascii_case_insensitive() {
        assert_eq!(find_match_byte_range("In the beginning", "BEGIN"), Some((7, 12)));
        assert_eq!(find_match_byte_range("In the beginning", ""), None);
        assert_eq!(find_match_byte_range("", "x"), None);
    }

    #[test]
    fn match_range_boundaries_are_char_boundaries() {
        // Emoji and CJK text: every returned range must be sliceable and must
        // cover the match.
        for (text, needle) in [("a😀b 世界的", "😀"), ("a😀b 世界的", "世界"), ("héllo wörld", "WÖRLD")] {
            let (start, end) = find_match_byte_range(text, needle).expect("expected a match");
            assert!(text.is_char_boundary(start) && text.is_char_boundary(end));
            assert!(text[start..end].to_lowercase().contains(&needle.to_lowercase()));
        }
    }

    #[test]
    fn match_range_never_panics_on_case_folding_length_changes() {
        // 'İ' and 'ß' lowercase to two characters and 'ﬁ' to three bytes that
        // lowercase to two: the offsets come from the original text, so none
        // of these can panic or split a character.
        for (text, needle) in
            [("İman", "i"), ("İstanbul", "i"), ("Straße", "ss"), ("ﬁle", "fi"), ("İman", "iman")]
        {
            if let Some((start, end)) = find_match_byte_range(text, needle) {
                assert!(text.is_char_boundary(start) && text.is_char_boundary(end));
                assert!(start < end);
            }
        }
    }
}
