//! Pure-Rust Topics Threadboard & NIP-7D (`kind 11`) + NIP-22 (`kind 1111`) helpers.
//!
//! Zero Dioxus, platform, or store dependencies:
//! - NIP-7D Thread (`kind 11`) subject/topic extraction
//! - Short post IDs (`a1b2c3d4`), `>>xxxxxxxx` quote reference parsing, and backlink maps
//! - Deterministic per-thread anonymous tripcode tags (`Anon #7F2A` + badge tone)
//! - NIP-13 leading-zero PoW bit counter and pure-Rust burner PoW miner
use nostr::event::{Event, EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Tag};
use nostr::key::Keys;
use nostr::types::Timestamp;
use std::collections::HashMap;

/// NIP-7D Thread Root (`kind 11`).
pub const KIND_NIP7D_THREAD: u16 = 11;

/// NIP-22 Comment / Topic Post & Reply (`kind 1111`).
pub const KIND_TOPIC_COMMENT: u16 = 1111;

/// Default recommended NIP-13 PoW difficulty when posting anonymously.
pub const DEFAULT_ANON_POW_BITS: u8 = 12;

/// Short 8-char lowercase hex post ID used for `>>short_id` threadboard references.
pub fn short_post_id(event_id_hex: &str) -> String {
    event_id_hex
        .trim()
        .chars()
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Extract NIP-7D (`kind 11`) thread subject/title from `title` or `subject` tags.
pub fn extract_nip7d_subject(event: &Event) -> Option<String> {
    event.tags.iter().find_map(|tag| {
        let s = tag.as_slice();
        let k = s.first().map(String::as_str)?;
        if matches!(k, "title" | "subject") {
            let v = s.get(1)?.trim();
            (!v.is_empty()).then(|| v.to_string())
        } else {
            None
        }
    })
}

/// Extract the primary topic hashtag from a NIP-7D `kind 11` thread event (`["t", "<topic>"]`).
pub fn extract_nip7d_topic(event: &Event) -> Option<String> {
    event.tags.iter().find_map(|tag| {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("t") {
            let v = s.get(1)?.trim().trim_start_matches('#');
            (!v.is_empty()).then(|| v.to_ascii_lowercase())
        } else {
            None
        }
    })
}

/// Extract all `>>xxxxxxxx` (8-hex-char) cross-reference quote IDs referenced inside post text.
pub fn extract_quote_refs(content: &str) -> Vec<String> {
    let bytes = content.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 10 <= bytes.len() {
        if bytes[i] == b'>' && bytes[i + 1] == b'>' {
            let slice = &content[i + 2..i + 10];
            if slice.bytes().all(|b| b.is_ascii_hexdigit()) {
                let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let after_ok = i + 10 == bytes.len() || !bytes[i + 10].is_ascii_hexdigit();
                if before_ok && after_ok {
                    let norm = slice.to_ascii_lowercase();
                    if !out.contains(&norm) {
                        out.push(norm);
                    }
                    i += 10;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Build reverse backlinks map: `short_target_id -> Vec<short_quoting_post_id>`.
pub fn build_backlinks_map(posts: &[(String, String)]) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for (id, content) in posts {
        let src = short_post_id(id);
        for target in extract_quote_refs(content) {
            if target != src {
                let entry = map.entry(target).or_default();
                if !entry.contains(&src) {
                    entry.push(src.clone());
                }
            }
        }
    }
    map
}

/// Deterministic per-thread anonymous poster badge (`("Anon #7F2A", tailwind_class)`).
///
/// Uses FNV-1a over `(pubkey_hex, thread_id)` so the same session-anon key keeps a consistent
/// color & label inside a single thread without correlating across separate threads.
pub fn compute_tripcode_badge(pubkey_hex: &str, thread_id: &str) -> (String, &'static str) {
    const TONES: &[&str] = &[
        "bg-rose-500/15 text-rose-700 dark:text-rose-300 border-rose-500/25",
        "bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/25",
        "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/25",
        "bg-sky-500/15 text-sky-700 dark:text-sky-300 border-sky-500/25",
        "bg-violet-500/15 text-violet-700 dark:text-violet-300 border-violet-500/25",
        "bg-teal-500/15 text-teal-700 dark:text-teal-300 border-teal-500/25",
        "bg-orange-500/15 text-orange-700 dark:text-orange-300 border-orange-500/25",
        "bg-indigo-500/15 text-indigo-700 dark:text-indigo-300 border-indigo-500/25",
    ];
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in pubkey_hex
        .as_bytes()
        .iter()
        .chain(b":")
        .chain(thread_id.as_bytes())
    {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let code = (hash & 0xffff) as u16;
    let tone = TONES[((hash >> 16) as usize) % TONES.len()];
    (format!("Anon #{code:04X}"), tone)
}

/// Count leading zero bits in a 32-byte event ID (NIP-13 difficulty verification).
pub fn leading_pow_zero_bits_bytes(id_bytes: &[u8]) -> u8 {
    let mut bits: u8 = 0;
    for &b in id_bytes {
        if b == 0 {
            bits = bits.saturating_add(8);
        } else {
            bits = bits.saturating_add(b.leading_zeros() as u8);
            break;
        }
    }
    bits
}

/// Count leading zero bits from a hex event ID string.
pub fn leading_pow_zero_bits(event_id_hex: &str) -> u8 {
    hex::decode(event_id_hex)
        .map(|b| leading_pow_zero_bits_bytes(&b))
        .unwrap_or(0)
}

/// Extract the first valid image URL from a post's `imeta` tags or inline content (for Catalog tiles).
pub fn extract_first_image_url(event: &Event) -> Option<String> {
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("imeta") {
            let mut url = None;
            let mut is_img = false;
            for field in s.iter().skip(1) {
                if let Some(u) = field.strip_prefix("url ") {
                    url = Some(u.trim().to_string());
                } else if let Some(m) = field.strip_prefix("m ")
                    && m.trim().starts_with("image/")
                {
                    is_img = true;
                }
            }
            if let Some(u) = url
                && (is_img || looks_like_image_url(&u))
            {
                return Some(u);
            }
        }
    }
    event
        .content
        .split_whitespace()
        .find(|w| looks_like_image_url(w))
        .map(str::to_string)
}

fn looks_like_image_url(url: &str) -> bool {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return false;
    }
    let clean = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    clean.ends_with(".jpg")
        || clean.ends_with(".jpeg")
        || clean.ends_with(".png")
        || clean.ends_with(".webp")
        || clean.ends_with(".gif")
        || clean.ends_with(".avif")
}

/// Sign an `EventBuilder` directly with an ephemeral `Keys` pair, optionally mining NIP-13 PoW.
///
/// Caps difficulty to `<= 20` bits so interactive browser/mobile threads remain responsive.
pub fn sign_ephemeral_with_pow(
    builder: EventBuilder,
    keys: &Keys,
    now_secs: u64,
    difficulty: u8,
) -> Result<Event, String> {
    let capped = difficulty.min(20);
    let ts = Timestamp::from_secs(now_secs);
    let base_builder = builder.custom_created_at(ts);
    if capped == 0 {
        return base_builder
            .finalize(keys)
            .map_err(|e| format!("Failed to sign ephemeral event: {e}"));
    }

    let pubkey = keys.public_key();
    let max_iters: u64 = 1_500_000;
    for nonce in 0..max_iters {
        let candidate = base_builder
            .clone()
            .tag(Tag::pow(u128::from(nonce), capped))
            .finalize_unsigned(pubkey);
        let id = candidate.compute_id();
        if leading_pow_zero_bits_bytes(id.as_bytes()) >= capped {
            return candidate
                .finalize(keys)
                .map_err(|e| format!("Failed to finalize mined event: {e}"));
        }
    }
    // Fallback if cap exceeded: sign with whatever best nonce or unmined
    base_builder
        .finalize(keys)
        .map_err(|e| format!("Failed to sign ephemeral event: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::Kind;

    #[test]
    fn test_quotes_and_backlinks() {
        let refs = extract_quote_refs("Agree with >>a1b2c3d4 and >>DEADBEEF! Not >>123");
        assert_eq!(refs, vec!["a1b2c3d4", "deadbeef"]);

        let posts = vec![
            ("a1b2c3d400000000".into(), "Root OP".into()),
            ("deadbeef00000000".into(), ">>a1b2c3d4 nice!".into()),
            ("cafebabe00000000".into(), ">>a1b2c3d4 >>deadbeef".into()),
        ];
        let bl = build_backlinks_map(&posts);
        assert_eq!(bl["a1b2c3d4"], vec!["deadbeef", "cafebabe"]);
        assert_eq!(bl["deadbeef"], vec!["cafebabe"]);
    }

    #[test]
    fn test_tripcode_thread_isolation() {
        let (b1, _) = compute_tripcode_badge("aaaa", "thread-1");
        let (b2, _) = compute_tripcode_badge("aaaa", "thread-1");
        let (b3, _) = compute_tripcode_badge("aaaa", "thread-2");
        assert_eq!(b1, b2);
        assert_ne!(b1, b3);
        assert!(b1.starts_with("Anon #"));
    }

    #[test]
    fn test_ephemeral_nip13_pow_mining() {
        let keys = Keys::generate();
        let builder = EventBuilder::new(Kind::Custom(KIND_NIP7D_THREAD), "hello anon")
            .tag(Tag::custom("title", ["Test Thread"]))
            .tag(Tag::hashtag("nostr"));
        let ev = sign_ephemeral_with_pow(builder, &keys, 1_750_000_000, 8).unwrap();
        assert!(leading_pow_zero_bits(&ev.id.to_hex()) >= 8);
        assert_eq!(extract_nip7d_subject(&ev).as_deref(), Some("Test Thread"));
        assert_eq!(extract_nip7d_topic(&ev).as_deref(), Some("nostr"));
    }
}
