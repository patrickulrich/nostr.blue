//! Mostro opt-in outbound peer wake helper.
//!
//! Inbound WebPush / UnifiedPush token registration is intentionally deferred
//! (device-local OS alerts + Android `NotificationRelayService` handle local
//! alerts). Only opt-in outbound peer wake (`POST /api/notify`) is retained.
//!
//! Privacy-by-default:
//! - Disabled unless the user explicitly configures a push server URL in
//!   Settings → Mostro (`MOSTRO_SETTINGS.push_server_url`).
//! - Never fires when a full SOCKS5 proxy is active (avoids leaking clearnet IP).
//! - Debounced to at most one wake per recipient pubkey every 10 seconds
//!   (using `universal_time::Instant` for WASM compatibility).
//! - Uses the spec-conformant JSON field `{"trade_pubkey": ...}` on
//!   `POST /api/notify`.

use dioxus::prelude::ReadableExt;
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use universal_time::Instant;

use crate::platform::storage;

const LEGACY_PUSH_TOKEN_KEY: &str = "mostro_push_token";
const LEGACY_PUSH_REGISTERED_TRADE_KEYS: &str = "mostro_push_registered_keys";
const NOTIFY_DEBOUNCE: Duration = Duration::from_secs(10);
const MAX_LAST_NOTIFY_ENTRIES: usize = 512;

fn last_notify() -> &'static Mutex<lru::LruCache<String, Instant>> {
    static LAST: OnceLock<Mutex<lru::LruCache<String, Instant>>> = OnceLock::new();
    LAST.get_or_init(|| {
        Mutex::new(lru::LruCache::new(
            NonZeroUsize::new(MAX_LAST_NOTIFY_ENTRIES)
                .expect("MAX_LAST_NOTIFY_ENTRIES > 0"),
        ))
    })
}

fn record_notify_if_allowed(
    cache: &mut lru::LruCache<String, Instant>,
    pubkey: &str,
    now: Instant,
) -> bool {
    if !notify_allowed(cache.peek(pubkey).copied(), now) {
        return false;
    }
    if cache.len() >= cache.cap().get() {
        while let Some((_, ts)) = cache.peek_lru() {
            if notify_allowed(Some(*ts), now) {
                cache.pop_lru();
            } else {
                break;
            }
        }
    }
    cache.put(pubkey.to_string(), now);
    true
}

/// Pure, unit-testable debounce check.
pub fn notify_allowed(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|t| now.duration_since(t) >= NOTIFY_DEBOUNCE)
}

/// Return the validated, user-configured opt-in push server URL, or `None`
/// when disabled or when a full proxy is active.
fn push_server_url() -> Option<String> {
    if crate::platform::http::is_full_proxy_active() {
        return None;
    }
    let raw = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS
        .peek()
        .push_server_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let validated = match crate::platform::http::validate_outbound_url(&raw, true) {
        Ok(u) => u,
        Err(reason) => {
            log::warn!("Rejected unsafe Mostro push server URL '{raw}': {reason}");
            return None;
        }
    };
    Some(validated.as_str().trim_end_matches('/').to_string())
}

/// Wake the peer's device after a chat event is accepted by relays.
///
/// Sends `POST /api/notify` with `{"trade_pubkey": <64-hex>}` when opt-in push
/// is configured and the 10-second per-pubkey debounce allows it.
pub async fn notify_peer(peer_pubkey_hex: &str) {
    let Some(server_url) = push_server_url() else {
        return;
    };
    let pubkey = peer_pubkey_hex.trim().to_ascii_lowercase();
    if pubkey.len() != 64 || !pubkey.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    {
        let mut last = last_notify().lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if !record_notify_if_allowed(&mut last, &pubkey, now) {
            return;
        }
    }

    let url = format!("{server_url}/api/notify");
    let body = serde_json::json!({
        "trade_pubkey": pubkey,
    });

    let client = match crate::platform::http::http_client() {
        Ok(c) => c,
        Err(_) => return,
    };
    let _ = crate::platform::http::send_with_timeout(
        client.post(&url).json(&body),
        "notify Mostro push peer",
    )
    .await;
}

/// Clear in-memory outbound peer-wake debounce state (pure memory — called on
/// logout, account switch, and Web Vault lock).
pub fn clear_session_state() {
    last_notify()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Scrub any legacy persisted push-registration keys for `account_pubkey` and
/// clear in-memory debounce state.
pub fn clear_for_account(account_pubkey: Option<&str>) {
    let resolved = account_pubkey
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            crate::stores::auth_store::get_pubkey()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
        });
    if let Some(pk) = resolved {
        let _ = storage::delete(&format!("{LEGACY_PUSH_REGISTERED_TRADE_KEYS}_{pk}"));
    }
    let _ = storage::delete(LEGACY_PUSH_REGISTERED_TRADE_KEYS);
    let _ = storage::delete(LEGACY_PUSH_TOKEN_KEY);
    clear_session_state();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_notify_allowed_debounce_window() {
        let t0 = Instant::now();
        assert!(notify_allowed(None, t0));
        assert!(!notify_allowed(Some(t0), t0 + Duration::from_secs(5)));
        assert!(notify_allowed(Some(t0), t0 + Duration::from_secs(10)));
        assert!(notify_allowed(Some(t0), t0 + Duration::from_secs(11)));
    }

    #[test]
    fn test_record_notify_bounds_capacity_and_prunes_expired() {
        let mut cache = lru::LruCache::new(NonZeroUsize::new(2).unwrap());
        let t0 = Instant::now();
        assert!(record_notify_if_allowed(&mut cache, "pk1", t0));
        assert!(!record_notify_if_allowed(
            &mut cache,
            "pk1",
            t0 + Duration::from_secs(3)
        ));
        assert!(record_notify_if_allowed(
            &mut cache,
            "pk2",
            t0 + Duration::from_secs(1)
        ));
        // Inserting a third key within the debounce window evicts oldest (pk1) and stays capped.
        assert!(record_notify_if_allowed(
            &mut cache,
            "pk3",
            t0 + Duration::from_secs(2)
        ));
        assert_eq!(cache.len(), 2);
        assert!(cache.peek("pk1").is_none());
        assert!(cache.peek("pk2").is_some());
        assert!(cache.peek("pk3").is_some());

        // After the debounce window expires, expired LRU entries are pruned on next insert.
        let t_later = t0 + Duration::from_secs(20);
        assert!(record_notify_if_allowed(&mut cache, "pk4", t_later));
        assert_eq!(cache.len(), 1);
        assert!(cache.peek("pk4").is_some());
    }
}
