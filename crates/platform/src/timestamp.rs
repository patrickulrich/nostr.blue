//! Platform clock.
//!
//! The JS clock is used only when actually compiling for WASM. Selecting it
//! by the `web` *feature* alone made `cargo test` (web feature on a native
//! host) reach `js_sys` and panic, which pushed callers towards
//! `std::time::SystemTime` instead — and that panics in the browser. Keep
//! this module the one clock that is safe on every target and in tests.

/// Get the current time as seconds since Unix epoch.
#[allow(clippy::disallowed_methods, reason = "the platform clock split: this branch is cfg'd out of wasm32, which reads the JS clock")]
pub fn now_secs() -> u64 {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        (js_sys::Date::now() / 1000.0) as u64
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

/// Get the current time as milliseconds since Unix epoch.
#[allow(clippy::disallowed_methods, reason = "the platform clock split: this branch is cfg'd out of wasm32, which reads the JS clock")]
pub fn now_millis() -> u64 {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        js_sys::Date::now() as u64
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_is_usable_outside_the_browser() {
        // Host-target `cargo test` builds the `web` feature; the JS clock
        // must not be reached there (it panics off-wasm).
        let secs = now_secs();
        let millis = now_millis();
        assert!(secs > 1_600_000_000, "now_secs={secs}");
        assert!(millis / 1000 <= secs + 1 && millis / 1000 + 1 >= secs);
    }
}
