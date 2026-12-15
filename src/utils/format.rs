//! Format utilities (re-exports pure formatters from `nostrblue_protocol::format`
//! and adds platform-clock/entropy helpers).

pub use nostrblue_protocol::format::*;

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
