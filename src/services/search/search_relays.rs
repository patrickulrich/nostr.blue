//! Shared search relay connection caching
//!
//! Used by both content_search and profile_search to avoid duplicate connections.
//! Cache is keyed by pubkey to handle account switches properly.
use crate::stores::relay;
use nostr_sdk::prelude::*;
use std::collections::HashMap;
/// Cached search relays by pubkey (keyed to handle account switches)
/// Key is pubkey hex string, value is connected relay URLs
static SEARCH_RELAYS_CACHE: std::sync::OnceLock<tokio::sync::RwLock<HashMap<String, Vec<String>>>> =
    std::sync::OnceLock::new();
/// Invalidate the search relay cache (call on logout/relay-list updates)
pub async fn invalidate_search_relay_cache() {
    let lock = SEARCH_RELAYS_CACHE.get_or_init(|| tokio::sync::RwLock::new(HashMap::new()));
    let mut cache = lock.write().await;
    cache.clear();
    log::debug!("Search relay cache invalidated");
}
/// Get connected search relay URLs, ensuring they're in the pool first.
/// Returns empty vec if no search relays could be connected (will fallback to all relays).
/// Cache is keyed by current user's pubkey to handle account switches, and verified
/// against live pool membership so `GOSSIP`-only search relays evicted by
/// `cleanup_gossip_relays` self-heal transparently.
pub async fn get_connected_search_relays(client: &Client) -> Vec<String> {
    let lock = SEARCH_RELAYS_CACHE.get_or_init(|| tokio::sync::RwLock::new(HashMap::new()));
    let cache_key =
        crate::stores::auth_store::get_pubkey().unwrap_or_else(|| "anonymous".to_string());
    let cached_candidate = {
        let cached = lock.read().await;
        cached.get(&cache_key).cloned()
    };
    if let Some(relays) = cached_candidate
        && !relays.is_empty()
    {
        let pool_relays = client.relays().all().await;
        let all_live = relays.iter().all(|url_str| {
            RelayUrl::parse(url_str)
                .ok()
                .and_then(|u| pool_relays.get(&u))
                .is_some_and(|r| r.status().is_connected())
        });
        if all_live {
            return relays;
        }
        log::debug!("Cached search relays drifted from live pool; reconnecting");
    }
    let connected = relay::ensure_search_relays_connected(client).await;
    if !connected.is_empty() {
        let mut cached = lock.write().await;
        cached.insert(cache_key, connected.clone());
    }
    connected
}
