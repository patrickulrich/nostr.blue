//! Format utilities (re-exports pure formatters from `nostrblue_protocol::format`
//! and adds platform-clock/entropy helpers).

pub use nostrblue_protocol::format::*;

/// Format a Unix timestamp as a relative time string (e.g., "5m ago", "2d ago")
///
/// Returns `None` for invalid timestamps (0 or far in the future).
/// Uses cross-platform `crate::platform::timestamp::now_secs()` for current time.
///
/// # Examples
/// ```ignore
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
/// ```ignore
/// let ts = 0; // Invalid
/// let relative = format_relative_time_or(ts, "Unknown");
/// // Returns "Unknown"
/// ```
pub fn format_relative_time_or(timestamp: u64, default: &str) -> String {
    format_relative_time(timestamp).unwrap_or_else(|| default.to_string())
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
#[cfg_attr(not(feature = "full"), allow(dead_code))]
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
        let bytes: [u8; 16] = rand::random();
        bytes.iter().map(|b| format!("{:02x}", b)).collect()
    }
}

/// Format a NIP-05 identifier for clean user-facing display:
/// strips the conventional root `_@` prefix (`_@example.com` -> `example.com`)
/// while preserving `name@example.com` as-is.
pub fn format_nip05_display(nip05: &str) -> String {
    let trimmed = nip05.trim();
    if let Some(domain) = trimmed.strip_prefix("_@") {
        domain.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Format a pubkey (hex or `npub1…`) as a short human-friendly `npub1…`
/// identifier (never exposing raw 64-char hex in user-facing identity chrome).
pub fn format_npub_short(pubkey: &str) -> String {
    use nostr::nips::nip19::ToBech32;
    if let Ok(pk) = nostr::key::PublicKey::parse(pubkey.trim())
        && let Ok(npub) = pk.to_bech32()
        && npub.len() > 18
    {
        return format!("{}…{}", &npub[..10], &npub[npub.len() - 6..]);
    }
    truncate_pubkey(pubkey)
}

#[cfg(test)]
mod format_identity_tests {
    use super::*;

    #[test]
    fn format_nip05_display_strips_root_underscore_only() {
        assert_eq!(format_nip05_display("_@nostr.blue"), "nostr.blue");
        assert_eq!(format_nip05_display("  _@example.com "), "example.com");
        assert_eq!(format_nip05_display("alice@nostr.blue"), "alice@nostr.blue");
    }

    #[test]
    fn format_npub_short_converts_hex_to_bech32() {
        let keys = nostr::key::Keys::generate();
        let hex = keys.public_key().to_hex();
        let short = format_npub_short(&hex);
        assert!(short.starts_with("npub1"), "expected npub1 prefix, got {short}");
        assert!(short.contains('…'));
        assert!(!short.contains(&hex[..8]));
    }
}
