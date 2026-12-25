//! Compile-time-gated local relay override for automated browser E2E tests.
//!
//! **Security invariant:** When the opt-in `e2e` Cargo feature is disabled
//! (the default for all production builds — web, desktop, mobile, playstore),
//! [`active_e2e_relay`] compiles to a constant `None` and no loopback/cleartext
//! relay URL is ever accepted.

#[cfg(any(feature = "e2e", test))]
pub(crate) fn validate_e2e_relay_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "ws" {
        return None;
    }
    let host = parsed.host_str()?;
    if host != "127.0.0.1" && host != "localhost" {
        return None;
    }
    let port = parsed.port()?;
    Some(format!("ws://{host}:{port}"))
}

#[cfg(feature = "e2e")]
static CAPTURED_E2E_RELAY: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Capture `?e2e_relay=...` from `window.location.search` early in `main()`
/// BEFORE Dioxus `Router` normalizes the URL or removes query parameters.
#[cfg(all(feature = "web", not(feature = "e2e")))]
#[inline]
pub fn init_from_location() {}

#[cfg(all(feature = "web", feature = "e2e"))]
pub fn init_from_location() {
    let _ = active_e2e_relay();
}

/// Active loopback E2E relay URL (`ws://127.0.0.1:<port>` or `ws://localhost:<port>`),
/// read from `?e2e_relay=...` (persisted in `sessionStorage` across SPA
/// navigations) or compile-time `NOSTR_BLUE_E2E_RELAY`. Always `None` when the
/// `e2e` feature is disabled.
#[cfg(not(feature = "e2e"))]
#[inline]
pub fn active_e2e_relay() -> Option<String> {
    None
}

#[cfg(feature = "e2e")]
pub fn active_e2e_relay() -> Option<String> {
    CAPTURED_E2E_RELAY
        .get_or_init(|| {
            #[cfg(all(feature = "web", target_arch = "wasm32"))]
            {
                const SESSION_KEY: &str = "nostr_blue_e2e_relay";
                if let Some(window) = web_sys::window() {
                    if let Ok(search) = window.location().search() {
                        let query = search.trim_start_matches('?');
                        for pair in query.split('&') {
                            if let Some((k, v)) = pair.split_once('=') {
                                if k == "e2e_relay" {
                                    if let Ok(decoded) = urlencoding::decode(v) {
                                        if let Some(valid) = validate_e2e_relay_url(&decoded) {
                                            if let Ok(Some(ss)) = window.session_storage() {
                                                let _ = ss.set_item(SESSION_KEY, &valid);
                                            }
                                            return Some(valid);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Ok(Some(ss)) = window.session_storage() {
                        if let Ok(Some(stored)) = ss.get_item(SESSION_KEY) {
                            if let Some(valid) = validate_e2e_relay_url(&stored) {
                                return Some(valid);
                            }
                        }
                    }
                }
            }
            option_env!("NOSTR_BLUE_E2E_RELAY").and_then(validate_e2e_relay_url)
        })
        .clone()
}

/// Returns `true` only when the `e2e` feature is enabled, an active local E2E
/// relay is configured, and `url` normalizes to that exact relay.
pub fn is_active_e2e_relay_url(url: &str) -> bool {
    let Some(active) = active_e2e_relay() else {
        return false;
    };
    let normalize = |u: &str| u.trim().trim_end_matches('/').to_ascii_lowercase();
    normalize(url) == normalize(&active)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validator_accepts_only_loopback_ws_with_explicit_port() {
        assert_eq!(
            validate_e2e_relay_url("ws://127.0.0.1:4321").as_deref(),
            Some("ws://127.0.0.1:4321")
        );
        assert_eq!(
            validate_e2e_relay_url("ws://localhost:8080/").as_deref(),
            Some("ws://localhost:8080")
        );
        for rejected in [
            "wss://127.0.0.1:4321",
            "ws://127.0.0.1",
            "ws://192.168.1.5:8080",
            "ws://relay.example.com:443",
            "http://127.0.0.1:8080",
            "ws://[::1]:8080",
            "javascript:alert(1)",
        ] {
            assert!(
                validate_e2e_relay_url(rejected).is_none(),
                "{rejected} must be rejected"
            );
        }
    }

    #[cfg(not(feature = "e2e"))]
    #[test]
    fn production_builds_never_allow_e2e_loopback_relays() {
        assert!(active_e2e_relay().is_none());
        assert!(!is_active_e2e_relay_url("ws://127.0.0.1:4321"));
        assert!(!crate::stores::relay::coverage::is_connectable_relay_url(
            "ws://127.0.0.1:4321"
        ));
        assert!(!crate::utils::relay::is_public_relay_url(
            "ws://127.0.0.1:4321"
        ));
    }
}
