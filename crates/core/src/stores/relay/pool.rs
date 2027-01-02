//! Relay pool management
//!
//! Functions for adding, removing, and managing relays in the pool.
//! All functions take `client: &Client` as parameter to avoid circular dependencies.
use super::signals::RelayPoolStoreStoreExt;
use super::signals::{RelayInfo, RelaySource, RelayStatus, RELAY_POOL};
use crate::stores::relay::nip65::{DEFAULT_INDEXER_RELAYS, USER_RELAY_METADATA};
use dioxus::prelude::WritableExt;
use dioxus::signals::ReadableExt;
use nostr_sdk::prelude::*;
/// Check if a relay URL is in the blocked list
pub fn is_relay_blocked(url: &str) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    let blocked = super::nip65::BLOCKED_RELAYS.peek();
    let normalized = url.trim_end_matches('/');
    blocked
        .iter()
        .any(|blocked_url| blocked_url.trim_end_matches('/') == normalized)
}
/// Remove any connected relays that are in the blocked list
/// Call this after NIP-51 blocked relay list is loaded to clean up
/// any relays that were added before the blocked list was available.
pub async fn remove_blocked_relays_from_pool(client: &Client) {
    let blocked = super::nip65::BLOCKED_RELAYS.peek().clone();
    if blocked.is_empty() {
        return;
    }
    // Use relays().all() instead of the default relays() snapshot — the
    // latter only returns READ|WRITE capability relays, missing DISCOVERY-only
    // and GOSSIP-only entries that should also be checked against the
    // blocked list.
    let relays = client.relays().all().await;
    for (url, _) in relays {
        let url_str = url.to_string();
        let normalized = url_str.trim_end_matches('/');
        if blocked
            .iter()
            .any(|b| b.trim_end_matches('/') == normalized)
        {
            log::info!("Removing blocked relay from pool: {}", url_str);
            // Force removal: a blocked relay may be a "persistent" pool
            // member, which the SDK would otherwise keep.
            let _ = client.remove_relay(url).force().await;
        }
    }
    let store = RELAY_POOL.resolve();
    let mut data = store.data();
    let mut relays = data.write();
    relays.retain(|r| {
        let normalized = r.url.trim_end_matches('/');
        !blocked
            .iter()
            .any(|b| b.trim_end_matches('/') == normalized)
    });
    log::debug!(
        "Pruned blocked relays from RELAY_POOL, {} remaining",
        relays.len()
    );
}
/// Reset relay pool to default relays only, removing all user-specific relays.
/// Whether a pool relay survives a logout reset: ONLY the active E2E relay
/// override (when enabled), the app's `DEFAULT_RELAYS`, and the app's
/// `DEFAULT_INDEXER_RELAYS`. Custom per-account `DISCOVERY` relays (kind 10086)
/// MUST NOT survive logout or account switches.
fn survives_reset(url: &str, _is_discovery: bool) -> bool {
    if super::e2e_override::is_active_e2e_relay_url(url) {
        return true;
    }
    let normalized = url.trim_end_matches('/');
    DEFAULT_RELAYS
        .iter()
        .chain(DEFAULT_INDEXER_RELAYS.iter())
        .any(|d| d.trim_end_matches('/') == normalized)
}

/// Call this on logout to prevent relay accumulation across account switches
/// and guarantee default relays + default indexers are always present for
/// logged-out / read-only discovery.
pub async fn reset_pool_to_defaults(client: &Client) {
    // Use relays().all() instead of the default relays() snapshot — the
    // latter only returns READ|WRITE capability relays, missing DISCOVERY-only
    // and GOSSIP-only entries that leak across logout/relogin cycles,
    // consuming pool slots.
    let relays = client.relays().all().await;
    let mut removed_count = 0usize;
    let mut kept: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (url, relay) in relays {
        let url_str = url.to_string();
        if survives_reset(&url_str, relay.capabilities().has_discovery()) {
            kept.insert(url_str.trim_end_matches('/').to_string());
            continue;
        }
        log::debug!("Removing user relay on logout: {}", url_str);
        let _ = client.remove_relay(url).force().await;
        removed_count += 1;
    }

    // Re-add any missing defaults / default indexers (e.g. defaults that the
    // departing account had blocked or pruned) so logged-out discovery always
    // has working indexers and read/write relays.
    let mut added_any = false;
    let mut added_ui_infos: Vec<RelayInfo> = Vec::new();
    if let Some(e2e_url) = super::e2e_override::active_e2e_relay() {
        let norm = e2e_url.trim_end_matches('/').to_string();
        if !kept.contains(&norm)
            && client
                .add_relay(&e2e_url)
                .max_avg_latency(crate::stores::nostr_client::active_max_avg_latency())
                .verify_subscriptions(true)
                .ban_relay_on_mismatch(false)
                .adjust_retry_interval(true)
                .capabilities(
                    RelayCapabilities::READ | RelayCapabilities::WRITE | RelayCapabilities::DISCOVERY,
                )
                .await
                .is_ok()
        {
            kept.insert(norm);
            added_ui_infos.push(RelayInfo::new(e2e_url, RelayStatus::Connecting));
            added_any = true;
        }
    } else {
        for default_url in DEFAULT_RELAYS {
            let norm = default_url.trim_end_matches('/').to_string();
            if !kept.contains(&norm)
                && client
                    .add_relay(*default_url)
                    .max_avg_latency(crate::stores::nostr_client::active_max_avg_latency())
                    .verify_subscriptions(true)
                    .ban_relay_on_mismatch(false)
                    .adjust_retry_interval(true)
                    .await
                    .is_ok()
            {
                kept.insert(norm);
                added_ui_infos.push(RelayInfo::new(
                    default_url.to_string(),
                    RelayStatus::Connecting,
                ));
                added_any = true;
            }
        }
        for indexer_url in DEFAULT_INDEXER_RELAYS {
            let norm = indexer_url.trim_end_matches('/').to_string();
            if !kept.contains(&norm)
                && client
                    .add_relay(*indexer_url)
                    .capabilities(RelayCapabilities::DISCOVERY)
                    .await
                    .is_ok()
            {
                kept.insert(norm);
                added_any = true;
            }
        }
    }
    if added_any {
        client.connect().await;
    }

    if dioxus::core::Runtime::try_current().is_some() {
        *USER_RELAY_METADATA.write() = None;
        let store = RELAY_POOL.resolve();
        let mut data = store.data();
        let mut pool = data.write();
        // The mirror applies the same exemption set so RELAY_POOL stays consistent
        // with the client pool.
        pool.retain(|r| kept.contains(r.url.trim_end_matches('/')));
        for info in added_ui_infos {
            let norm = info.url.trim_end_matches('/');
            if !pool.iter().any(|r| r.url.trim_end_matches('/') == norm) {
                pool.push(info);
            }
        }
        log::info!(
            "Reset relay pool to defaults: removed {} user relays, {} defaults and indexers remaining",
            removed_count,
            pool.len()
        );
    } else {
        log::info!(
            "Reset relay pool to defaults: removed {} user relays, {} defaults and indexers remaining",
            removed_count,
            kept.len()
        );
    }
}
/// Default relays to connect to (public, free-write, reliable relays)
pub const DEFAULT_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.primal.net",
    "wss://relay.nostr.band",
];
/// Add a custom relay to the pool
///
/// # Arguments
/// * `client` - The Nostr client instance
/// * `relay_url` - URL of the relay to add
///
/// IMPORTANT: Takes client as parameter to avoid circular dependency
pub async fn add_relay(client: &Client, relay_url: &str) -> std::result::Result<(), String> {
    if is_relay_blocked(relay_url) {
        log::info!("Skipping blocked relay: {}", relay_url);
        return Ok(());
    }
    // Round 4 sweep: uniform unconnectable filter + attribution WARN (see
    // coverage::is_connectable_relay_url — mirrors the SDK gossip rule).
    if !super::coverage::is_connectable_relay_url(relay_url) {
        log::warn!(
            "Skipping unconnectable relay (pool::add_relay): {}",
            relay_url
        );
        return Ok(());
    }
    let url = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {}", e))?;
    client.add_relay(url).await.map_err(|e| e.to_string())?;
    let store = RELAY_POOL.resolve();
    let mut data = store.data();
    let mut relays = data.write();
    let normalized_url = relay_url.trim_end_matches('/');
    let exists = relays
        .iter()
        .any(|r| r.url.trim_end_matches('/') == normalized_url);
    if !exists {
        relays.push(RelayInfo::with_flags(
            relay_url.to_string(),
            RelayStatus::Connecting,
            true,
            true,
            RelaySource::Manual,
        ));
    }
    log::info!("Added relay: {}", relay_url);
    Ok(())
}

#[cfg(test)]
mod reset_exemption_tests {
    use super::*;

    fn same_url(a: &str, b: &str) -> bool {
        a.trim_end_matches('/') == b.trim_end_matches('/')
    }

    #[test]
    fn defaults_and_indexers_survive_a_reset() {
        for url in DEFAULT_RELAYS.iter().chain(DEFAULT_INDEXER_RELAYS.iter()) {
            assert!(survives_reset(url, false), "{url}");
            assert!(survives_reset(&format!("{url}/"), false), "trailing slash: {url}");
        }
    }

    #[test]
    fn custom_discovery_relays_do_not_survive_reset() {
        assert!(
            !survives_reset("wss://private-indexer.a", true),
            "Account A's custom DISCOVERY indexer must be evicted on reset"
        );
        assert!(survives_reset(DEFAULT_INDEXER_RELAYS[0], true));
    }

    #[test]
    fn user_relays_are_removed() {
        assert!(!survives_reset("wss://user-relay.example", false));
        assert!(!survives_reset("wss://hint.example/path", false));
        assert!(!same_url("wss://user-relay.example", "wss://relay.damus.io"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn reset_pool_to_defaults_evicts_custom_indexers_and_restores_defaults() {
        let client = Client::default();
        client
            .add_relay("wss://private-indexer.a")
            .capabilities(RelayCapabilities::DISCOVERY)
            .await
            .unwrap();
        client
            .add_relay("wss://user-only.example")
            .capabilities(RelayCapabilities::READ | RelayCapabilities::WRITE)
            .await
            .unwrap();

        reset_pool_to_defaults(&client).await;

        let all = client.relays().all().await;
        let urls: std::collections::HashSet<String> = all
            .keys()
            .map(|u| u.as_str().trim_end_matches('/').to_string())
            .collect();
        assert!(
            !urls.contains("wss://private-indexer.a"),
            "custom Account A indexer must be removed from live pool"
        );
        assert!(!urls.contains("wss://user-only.example"));
        for expected in DEFAULT_RELAYS.iter().chain(DEFAULT_INDEXER_RELAYS.iter()) {
            assert!(
                urls.contains(expected.trim_end_matches('/')),
                "default/indexer relay {expected} must be restored in pool"
            );
        }
        client.shutdown().await;
    }
}
