//! Mostro opt-in push notification registration and peer wake.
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
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use universal_time::Instant;

use crate::platform::storage;

const PUSH_TOKEN_KEY: &str = "mostro_push_token";
const PUSH_REGISTERED_TRADE_KEYS: &str = "mostro_push_registered_keys";
const NOTIFY_DEBOUNCE: Duration = Duration::from_secs(10);

fn last_notify() -> &'static Mutex<HashMap<String, Instant>> {
    static LAST: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(HashMap::new()))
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

pub async fn acquire_push_token() -> Option<String> {
    let _server = push_server_url()?;
    if let Ok(Some(token)) = storage::get::<Option<String>>(PUSH_TOKEN_KEY)
        && !token.is_empty()
    {
        return Some(token);
    }
    None
}

/// Register a trade pubkey's push token with the user-configured push server.
pub async fn register_token(trade_pubkey_hex: &str, mostro_pubkey_hex: &str) {
    let Some(server_url) = push_server_url() else {
        return;
    };
    let Some(token) = acquire_push_token().await else {
        return;
    };

    let platform = platform_name();
    let url = format!("{server_url}/api/register");
    let body = serde_json::json!({
        "trade_pubkey": trade_pubkey_hex,
        "token": token,
        "platform": platform,
        "mostro_pubkey": mostro_pubkey_hex,
    });

    let client = match crate::platform::http::http_client() {
        Ok(c) => c,
        Err(_) => return,
    };
    match crate::platform::http::send_with_timeout(
        client.post(&url).json(&body),
        "register Mostro push token",
    )
    .await
    {
        Ok(resp) if resp.status().is_success() => {
            log::debug!("Push token registered for {trade_pubkey_hex}");
            mark_registered(trade_pubkey_hex);
        }
        Ok(resp) => {
            log::debug!(
                "Push registration HTTP {} for {trade_pubkey_hex}",
                resp.status()
            );
        }
        Err(e) => {
            log::debug!("Push registration failed (non-fatal): {e}");
        }
    }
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
        if !notify_allowed(last.get(&pubkey).copied(), now) {
            return;
        }
        last.insert(pubkey.clone(), now);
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

/// Register push tokens for active trades belonging ONLY to the active daemon (opt-in only).
pub async fn register_all_active_trades() {
    if push_server_url().is_none() {
        return;
    }
    let trades = crate::stores::mostro::trade_store::active_trades_for_daemon();
    let mostro_pk = match crate::stores::mostro::try_get_node_config() {
        Some(c) => c.pubkey,
        None => return,
    };

    for trade in &trades {
        if let Some(ref tpk) = trade.my_trade_pubkey
            && !is_registered(tpk)
        {
            register_token(tpk, &mostro_pk).await;
        }
    }
}

fn scoped_registered_keys_storage_key() -> String {
    match crate::stores::auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        Some(pk) => format!("{PUSH_REGISTERED_TRADE_KEYS}_{pk}"),
        None => PUSH_REGISTERED_TRADE_KEYS.to_string(),
    }
}

/// Clear locally tracked registered push trade keys on logout / account switch.
pub fn clear_registered_keys() {
    let scoped = scoped_registered_keys_storage_key();
    let _ = storage::delete(&scoped);
    let _ = storage::delete(PUSH_REGISTERED_TRADE_KEYS);
}

fn platform_name() -> &'static str {
    #[cfg(feature = "web")]
    {
        "web"
    }
    #[cfg(all(feature = "mobile_platform", not(feature = "web")))]
    {
        "android"
    }
    #[cfg(all(not(feature = "web"), not(feature = "mobile_platform")))]
    {
        "desktop"
    }
}

fn is_registered(trade_pubkey_hex: &str) -> bool {
    let key = scoped_registered_keys_storage_key();
    storage::get::<Vec<String>>(&key)
        .unwrap_or_default()
        .iter()
        .any(|k| k == trade_pubkey_hex)
}

fn mark_registered(trade_pubkey_hex: &str) {
    let key = scoped_registered_keys_storage_key();
    let mut keys = storage::get::<Vec<String>>(&key).unwrap_or_default();
    if !keys.iter().any(|k| k == trade_pubkey_hex) {
        keys.push(trade_pubkey_hex.to_string());
        let _ = storage::set(&key, &keys);
    }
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
}
