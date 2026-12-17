//! Relay pool management
//!
//! Functions for adding, removing, and managing relays in the pool.
//! All functions take `client: &Client` as parameter to avoid circular dependencies.
use super::signals::RelayPoolStoreStoreExt;
use super::signals::{RelayInfo, RelaySource, RelayStatus, RELAY_POOL, USER_RELAYS_APPLIED};
use crate::stores::relay::nip65::{DEFAULT_INDEXER_RELAYS, USER_RELAY_METADATA};
use dioxus::prelude::WritableExt;
use dioxus::signals::ReadableExt;
use nostr_sdk::prelude::*;
use std::sync::Arc;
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
/// Whether a pool relay survives a logout reset: the app's default relays,
/// the app's indexer defaults, and every DISCOVERY-capability relay. The
/// indexer directory serves every account and must stay connected, or the
/// next session's metadata and relay-list lookups (the only path to the
/// indexers) silently return nothing while logged out. Everything else —
/// the previous account's NIP-65, inbox, favorite and ephemeral relays — is
/// removed.
fn survives_reset(url: &str, is_discovery: bool) -> bool {
    if is_discovery {
        return true;
    }
    let normalized = url.trim_end_matches('/');
    DEFAULT_RELAYS
        .iter()
        .chain(DEFAULT_INDEXER_RELAYS.iter())
        .any(|d| d.trim_end_matches('/') == normalized)
}

/// Call this on logout to prevent relay accumulation across account switches.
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
    *USER_RELAY_METADATA.write() = None;
    let store = RELAY_POOL.resolve();
    let mut data = store.data();
    let mut pool = data.write();
    // The mirror applies the same exemption set so RELAY_POOL stays consistent
    // with the client pool.
    pool.retain(|r| kept.contains(r.url.trim_end_matches('/')));
    log::info!(
        "Reset relay pool to defaults: removed {} user relays, {} defaults and indexers remaining",
        removed_count,
        pool.len()
    );
}
/// Default relays to connect to
pub const DEFAULT_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.snort.social",
    "wss://nostr.wine",
    "wss://relay.primal.net",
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
    fn discovery_relays_survive_whatever_their_url() {
        assert!(survives_reset("wss://custom-indexer.example", true));
    }

    #[test]
    fn user_relays_are_removed() {
        assert!(!survives_reset("wss://user-relay.example", false));
        assert!(!survives_reset("wss://hint.example/path", false));
        assert!(!same_url("wss://user-relay.example", "wss://relay.damus.io"));
    }
}
