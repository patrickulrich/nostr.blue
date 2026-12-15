//! NIP-65: Relay List Metadata (kind 10002)
//! NIP-17: Private Direct Message Relay Lists (kind 10050)
//!
//! This module provides centralized relay management using Nostr-native relay lists.
//! It implements the Outbox model for intelligent relay routing.

#[cfg(feature = "web")]
use crate::platform::storage;
use crate::stores::nostr_client;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use futures::StreamExt;
use nostr_sdk::prelude::{
    Client, EventBuilder, Filter, FromBech32, Kind, PublicKey, RelayCapabilities, RelayUrl,
    SubscriptionId, Tag, };
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(all(feature = "native", not(feature = "web")))]
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use super::nip51_lists;
/// Configuration for a single relay with read/write permissions
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RelayConfig {
    pub url: String,
    pub read: bool,
    pub write: bool,
}
/// Complete relay metadata for a user (both kind 10002 and 10050)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RelayListMetadata {
    pub relays: Vec<RelayConfig>,
    pub dm_relays: Vec<String>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub dm_relays_updated_at: u64,
}
/// Current user's relay metadata
pub static USER_RELAY_METADATA: GlobalSignal<Option<RelayListMetadata>> = Signal::global(|| None);
/// Default NIP-65 relay URLs
pub const DEFAULT_NIP65_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.snort.social",
];
/// Default DM inbox relay URLs (NIP-17)
pub const DEFAULT_DM_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://auth.nostr1.com",
    "wss://relay.0xchat.com",
];
/// Default relays to use when no kind 10002 is found
pub fn default_relays() -> Vec<RelayConfig> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![RelayConfig {
            url: e2e_url,
            read: true,
            write: true,
        }];
    }
    DEFAULT_NIP65_RELAYS
        .iter()
        .map(|url| RelayConfig {
            url: url.to_string(),
            read: true,
            write: true,
        })
        .collect()
}
/// Default DM relays to use when no kind 10050 is found
pub fn default_dm_relays() -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![e2e_url];
    }
    DEFAULT_DM_RELAYS.iter().map(|s| s.to_string()).collect()
}
/// Search relays (NIP-51 kind 10007)
pub static SEARCH_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Blocked relays (NIP-51 kind 10006)
pub static BLOCKED_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Local relays (stored in browser, not published to Nostr)
pub static LOCAL_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Broadcast relays (stored locally, used for manual re-broadcasting only)
pub static BROADCAST_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Indexer relays (NIP-51 private list, kind 10086 — community convention) for
/// discovering user metadata. Private-by-default on publish; read merges
/// public tags with the NIP-44-encrypted `.content`.
pub static INDEXER_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Proxy relays (NIP-51 private list, kind 10087 — community convention) for
/// fallback when users lack NIP-65
pub static PROXY_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Trusted relays (NIP-51 private list, kind 10089 — community convention) for
/// sensitive operations
pub static TRUSTED_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Private outbox relays (kind 10013) for personal storage
pub static OUTBOX_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Favorite/feed relays (kind 10012) for feed aggregation
pub static FAVORITE_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
pub const DEFAULT_INDEXER_RELAYS: &[&str] = &[
    "wss://purplepag.es",
    "wss://indexer.coracle.social",
    "wss://user.kindpag.es",
    "wss://directory.yabu.me",
    "wss://profiles.nostr1.com",
    "wss://relay.nos.social",
];
pub const DEFAULT_FAVORITE_RELAYS: &[&str] = &[
    "wss://nostr.wine",
    "wss://news.utxo.one",
];
pub fn default_indexer_relays() -> Vec<String> {
    DEFAULT_INDEXER_RELAYS.iter().map(|s| s.to_string()).collect()
}
pub fn default_favorite_relays() -> Vec<String> {
    DEFAULT_FAVORITE_RELAYS.iter().map(|s| s.to_string()).collect()
}
pub fn get_indexer_relay_urls() -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![e2e_url];
    }
    let relays = INDEXER_RELAYS.peek().clone();
    if relays.is_empty() {
        default_indexer_relays()
    } else {
        relays
    }
}
/// Default search relay URLs (NIP-50 compatible). User kind-10007 lists take
/// priority over these when present.
pub const DEFAULT_SEARCH_RELAYS: &[&str] = &[
    "wss://relay.nostr.band",
    "wss://search.nos.today",
    "wss://nostr.wine",
    "wss://relay.noswhere.com",
    "wss://relay.ditto.pub",
];
/// Default search relays to use when no kind 10007 is found
pub fn default_search_relays() -> Vec<String> {
    DEFAULT_SEARCH_RELAYS
        .iter()
        .map(|s| s.to_string())
        .collect()
}
/// Reset general relays to defaults (local change only)
pub fn reset_general_relays_to_default() {
    let mut metadata = USER_RELAY_METADATA.write();
    match metadata.as_mut() {
        Some(m) => m.relays = default_relays(),
        None => {
            *metadata = Some(RelayListMetadata {
                relays: default_relays(),
                dm_relays: default_dm_relays(),
                updated_at: 0,
                dm_relays_updated_at: 0,
            });
        }
    }
}
/// Reset DM relays to defaults (local change only)
pub fn reset_dm_relays_to_default() {
    let mut metadata = USER_RELAY_METADATA.write();
    match metadata.as_mut() {
        Some(m) => m.dm_relays = default_dm_relays(),
        None => {
            *metadata = Some(RelayListMetadata {
                relays: default_relays(),
                dm_relays: default_dm_relays(),
                updated_at: 0,
                dm_relays_updated_at: 0,
            });
        }
    }
}
/// Get the user's read-enabled relays (for discovering content)
/// Returns relays from kind 10002 with read flag set, or defaults if none configured
/// Reserved for future outbox model optimization
pub fn get_read_relays() -> Vec<String> {
    let metadata = USER_RELAY_METADATA.read();
    match metadata.as_ref() {
        Some(m) => m
            .relays
            .iter()
            .filter(|r| r.read)
            .map(|r| r.url.clone())
            .collect(),
        None => DEFAULT_NIP65_RELAYS.iter().map(|s| s.to_string()).collect(),
    }
}
/// Get the user's write-enabled relays (for publishing content)
/// Returns relays from kind 10002 with write flag set, or defaults if none configured
pub fn get_write_relays() -> Vec<String> {
    let metadata = USER_RELAY_METADATA.read();
    match metadata.as_ref() {
        Some(m) => m
            .relays
            .iter()
            .filter(|r| r.write)
            .map(|r| r.url.clone())
            .collect(),
        None => DEFAULT_NIP65_RELAYS.iter().map(|s| s.to_string()).collect(),
    }
}

/// Get only the user's kind 10050 DM relays (no fallback)
/// Used by ensure_dm_relays_connected for tiered fallback logic
pub fn get_dm_relays_10050_only() -> Vec<String> {
    let metadata = USER_RELAY_METADATA.read();
    match metadata.as_ref() {
        Some(m) if !m.dm_relays.is_empty() => m.dm_relays.clone(),
        _ => Vec::new(),
    }
}
/// Parse relay list from kind 10002 event
/// NIP-65 tag format:
/// - ["r", "wss://relay.url"] = both read and write
/// - ["r", "wss://relay.url", "read"] = read only
/// - ["r", "wss://relay.url", "write"] = write only
pub fn parse_relay_list_event(event: &nostr::event::Event) -> Vec<RelayConfig> {
    let mut relays = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("r") {
            continue;
        }
        let Some(url) = slice.get(1) else {
            continue;
        };
        let marker = slice.get(2).map(|s| s.as_str());
        let (read, write) = match marker {
            None => (true, true),
            Some("read") => (true, false),
            Some("write") => (false, true),
            Some(unknown) => {
                log::warn!("Unknown relay marker '{}' for {}, skipping", unknown, url);
                continue;
            }
        };
        log::debug!("Found relay tag: {} (read={}, write={})", url, read, write);
        relays.push(RelayConfig {
            url: crate::utils::relay::upgrade_to_secure_relay_url(url),
            read,
            write,
        });
    }
    if relays.is_empty() {
        // Events with no relay tags (common in coverage prefetch over users
        // without published lists) aren't worth INFO noise.
        log::debug!("Parsed 0 relays from event {}", event.id);
    } else {
        log::info!("Parsed {} relays from event", relays.len());
    }
    relays
}
/// Parse DM relay list from kind 10050 event
/// NIP-17 tag format: ["relay", "wss://relay.url"]
///
/// Events published by older clients may carry the NIP-65-style
/// `["r", "wss://relay.url"]` instead; both names are accepted (deduplicated,
/// in tag order) so an inbox is never missed because of the tag name.
pub fn parse_dm_relay_list(event: &nostr::event::Event) -> Vec<String> {
    let mut dm_relays: Vec<String> = Vec::new();
    for tag in event.tags.iter() {
        if (tag.kind() == "relay" || tag.kind() == "r")
            && let Some(content) = tag.content() {
                let url = crate::utils::relay::upgrade_to_secure_relay_url(content);
                if !dm_relays.contains(&url) {
                    dm_relays.push(url);
                }
            }
    }
    dm_relays
}
/// Fetch relay list (kind 10002) and DM relay list (kind 10050) for a user
///
/// # Arguments
/// * `pubkey` - The public key of the user to fetch relay lists for
/// * `client` - The Nostr client instance
pub async fn fetch_relay_list(
    pubkey: PublicKey,
    client: Arc<Client>,
) -> Result<RelayListMetadata, String> {
    // Attribution span: this loader interleaves fetch awaits with
    // USER_RELAY_METADATA writes — a borrow-aliasing suspect holder.
    let _span = crate::platform::perf::begin("nip65_fetch");
    log::info!("Fetching relay lists for {}", pubkey.to_hex());
    let filter_10002 = Filter::new().author(pubkey).kind(Kind::RelayList).limit(1);
    let filter_10050 = Filter::new()
        .author(pubkey)
        .kind(Kind::from(10050))
        .limit(1);
    let client_10002 = client.clone();
    let client_10050 = client.clone();
    let (result_10002, result_10050) = tokio::join!(
        client_10002
            .fetch_events(filter_10002)
            .timeout(Duration::from_secs(5)),
        client_10050
            .fetch_events(filter_10050)
            .timeout(Duration::from_secs(5))
    );
    let mut relays = Vec::new();
    let mut dm_relays = Vec::new();
    let mut updated_at = 0u64;
    let mut dm_relays_updated_at = 0u64;
    match result_10002 {
        Ok(events) => {
            let event_count = events.len();
            log::info!("Received {} kind 10002 events", event_count);
            if let Some(event) = events
                .into_iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            {
                log::info!("Parsing kind 10002 event with {} tags", event.tags.len());
                relays = parse_relay_list_event(&event);
                updated_at = event.created_at.as_secs();
                log::info!("Parsed {} general relays from kind 10002", relays.len());
                for relay in &relays {
                    log::debug!(
                        "  - {} (read: {}, write: {})",
                        relay.url,
                        relay.read,
                        relay.write
                    );
                }
            } else {
                log::warn!("No kind 10002 events found for user");
            }
        }
        Err(e) => {
            log::error!("Failed to fetch kind 10002: {}", e);
        }
    }
    match result_10050 {
        Ok(events) => {
            let event_count = events.len();
            log::info!("Received {} kind 10050 events", event_count);
            if let Some(event) = events
                .into_iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            {
                log::info!("Parsing kind 10050 event with {} tags", event.tags.len());
                dm_relays = parse_dm_relay_list(&event);
                dm_relays_updated_at = event.created_at.as_secs();
                log::info!("Parsed {} DM relays from kind 10050", dm_relays.len());
                for relay in &dm_relays {
                    log::debug!("  - {}", relay);
                }
            } else {
                log::warn!("No kind 10050 events found for user");
            }
        }
        Err(e) => {
            log::error!("Failed to fetch kind 10050: {}", e);
        }
    }
    if relays.is_empty() && dm_relays.is_empty() {
        return Err("No relay lists found".to_string());
    }
    Ok(RelayListMetadata {
        relays,
        dm_relays,
        updated_at,
        dm_relays_updated_at,
    })
}
/// Publish relay list (kind 10002) using rust-nostr's EventBuilder
///
/// # Arguments
/// * `relays` - List of relay configurations to publish
/// * `client` - The Nostr client instance
pub async fn publish_relay_list(
    relays: Vec<RelayConfig>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing relay list with {} relays", relays.len());
    let tags: Vec<Tag> = relays
        .into_iter()
        .filter_map(|r| {
            let marker = match (r.read, r.write) {
                (true, true) => vec![r.url],
                (true, false) => vec![r.url, "read".to_string()],
                (false, true) => vec![r.url, "write".to_string()],
                (false, false) => return None,
            };
            Some(Tag::custom("r", marker))
        })
        .collect();
    let builder = EventBuilder::new(Kind::RelayList, "").tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::RelayList,
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_hex();
    // Advertise the kind 10002 to indexer relays (NIP-65: spread to well-known
    // public indexers). Indexers are DISCOVERY-only and can't be reached via
    // the publish queue (which targets WRITE-flagged relays), so use the
    // dedicated ephemeral-publish helper.
    let _ = publish_event_to_indexers(&client, &event).await;
    Ok(event_id)
}
/// Publish DM relay list (kind 10050)
///
/// # Arguments
/// * `dm_relays` - List of DM inbox relay URLs to publish
/// * `client` - The Nostr client instance
pub async fn publish_dm_relay_list(
    dm_relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing DM relay list with {} relays", dm_relays.len());
    let tags: Vec<Tag> = dm_relays
        .into_iter()
        .map(|url| Tag::custom("relay", vec![url]))
        .collect();
    let builder = EventBuilder::new(Kind::from(10050), "").tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::RelayList,
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_hex();
    // Advertise kind 10050 to indexer relays so DM addressing can discover it.
    let _ = publish_event_to_indexers(&client, &event).await;
    Ok(event_id)
}
/// Map a NIP-65 `RelayConfig` to exact SDK `RelayCapabilities`.
pub fn capabilities_for_relay_config(cfg: &RelayConfig) -> RelayCapabilities {
    let mut caps = RelayCapabilities::NONE;
    if cfg.read {
        caps |= RelayCapabilities::READ;
    }
    if cfg.write {
        caps |= RelayCapabilities::WRITE;
    }
    caps
}

/// Add or update a NIP-65 relay in the pool with exact `READ`/`WRITE` capabilities.
///
/// Because `client.add_relay` only ORs capabilities on existing relays, this also
/// clears stale `READ` or `WRITE` bits when a relay switches to read-only or
/// write-only, preventing public broadcasts from leaking to read-only relays.
pub async fn apply_relay_with_capabilities(
    client: &Client,
    url: RelayUrl,
    caps: RelayCapabilities,
) -> Result<bool, nostr_sdk::error::Error> {
    if caps == RelayCapabilities::NONE {
        return Ok(false);
    }
    let added = client.add_relay(url.clone()).capabilities(caps).await?;
    if let Ok(Some(relay)) = client.relay(&url).await {
        let rc = relay.capabilities();
        if caps.has_any(RelayCapabilities::READ) {
            rc.add(RelayCapabilities::READ);
        } else {
            rc.remove(RelayCapabilities::READ);
        }
        if caps.has_any(RelayCapabilities::WRITE) {
            rc.add(RelayCapabilities::WRITE);
        } else {
            rc.remove(RelayCapabilities::WRITE);
        }
    }
    Ok(added)
}

/// Add a NIP-17 DM inbox relay (kind 10050) as `GOSSIP`-only so public
/// broadcast writes and untargeted REQs never touch dedicated DM relays.
pub async fn add_dm_relay_isolated(
    client: &Client,
    url: RelayUrl,
) -> Result<bool, nostr_sdk::error::Error> {
    client
        .add_relay(url)
        .capabilities(RelayCapabilities::GOSSIP)
        .await
}

/// Initialize relay lists for a read-only `npub` session (no signer attached).
pub async fn init_read_only_relay_lists(
    user_pubkey: PublicKey,
    client: Arc<Client>,
) -> Result<(), String> {
    init_relay_lists_for_pubkey(user_pubkey, client).await
}

/// Initialize relay lists for current user on startup
/// This is called once when the client starts up with a signer.
///
/// This fetches the user's own relay lists (kind 10002/10050) for Settings UI display.
/// The SDK's gossip feature handles staleness and routing automatically - this is just
/// for showing the user their current published relay configuration.
///
/// # Arguments
/// * `client` - The Nostr client instance
pub async fn init_user_relay_lists(client: Arc<Client>) -> Result<(), String> {
    let user_pubkey = nostr_client::get_cached_pubkey().map_err(|_| "No signer attached")?;
    init_relay_lists_for_pubkey(user_pubkey, client).await
}

/// Apply a parsed `RelayListMetadata` (general NIP-65 relays + DM inbox relays)
/// to `client`, pruning bootstrap `DEFAULT_RELAYS` that are not part of the
/// user's own list (except non-default specialty/Mostro relays).
async fn apply_metadata_relays_to_pool(client: &Client, metadata: &RelayListMetadata) {
    let blocked = BLOCKED_RELAYS.peek().clone();
    for relay_config in &metadata.relays {
        let normalized = relay_config.url.trim_end_matches('/');
        if blocked
            .iter()
            .any(|b| b.trim_end_matches('/') == normalized)
        {
            log::info!("Skipping blocked NIP-65 relay: {}", relay_config.url);
            continue;
        }
        if !super::coverage::is_connectable_relay_url(&relay_config.url) {
            log::warn!(
                "Skipping unconnectable NIP-65 relay (own relay list, nip65 apply): {}",
                relay_config.url
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(&relay_config.url) {
            let caps = capabilities_for_relay_config(relay_config);
            match apply_relay_with_capabilities(client, url, caps).await {
                Ok(added) => {
                    log::info!(
                        "NIP-65 relay {} (new={}, read={}, write={})",
                        relay_config.url,
                        added,
                        relay_config.read,
                        relay_config.write
                    )
                }
                Err(e) => {
                    log::debug!("NIP-65 relay {} skipped: {}", relay_config.url, e)
                }
            }
        }
    }
    // Demote / prune bootstrap DEFAULT_RELAYS that are not part of the
    // user's NIP-65 list so public writes and reads honor the user's
    // kind-10002 declaration instead of leaking to hardcoded defaults.
    if !metadata.relays.is_empty() {
        let user_urls: std::collections::HashSet<String> = metadata
            .relays
            .iter()
            .map(|r| r.url.trim_end_matches('/').to_string())
            .collect();
        let dm_urls: std::collections::HashSet<String> = metadata
            .dm_relays
            .iter()
            .map(|u| u.trim_end_matches('/').to_string())
            .collect();
        for default_url in super::DEFAULT_RELAYS {
            let norm = default_url.trim_end_matches('/');
            if user_urls.contains(norm) {
                continue;
            }
            if let Ok(parsed) = RelayUrl::parse(default_url) {
                if dm_urls.contains(norm) {
                    if let Ok(Some(relay)) = client.relay(&parsed).await {
                        relay.capabilities().remove(RelayCapabilities::READ);
                        relay.capabilities().remove(RelayCapabilities::WRITE);
                        relay.capabilities().add(RelayCapabilities::GOSSIP);
                    }
                } else if !is_non_default_persistent_relay(&parsed) {
                    log::info!(
                        "Pruning unused default relay not in user NIP-65 list: {}",
                        default_url
                    );
                    let _ = client.remove_relay(parsed).force().await;
                }
            }
        }
    }
    for dm_relay in &metadata.dm_relays {
        let normalized = dm_relay.trim_end_matches('/');
        if blocked
            .iter()
            .any(|b| b.trim_end_matches('/') == normalized)
        {
            log::info!("Skipping blocked DM relay: {}", dm_relay);
            continue;
        }
        if !super::coverage::is_connectable_relay_url(dm_relay) {
            log::warn!(
                "Skipping unconnectable DM relay (own relay list, nip65 apply): {}",
                dm_relay
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(dm_relay) {
            match add_dm_relay_isolated(client, url).await {
                Ok(added) => log::info!("DM relay {} (new={}, isolated=GOSSIP)", dm_relay, added),
                Err(e) => log::debug!("DM relay {} skipped: {}", dm_relay, e),
            }
        }
    }
}

/// Re-apply cached NIP-65, DM, local, and indexer relays onto a freshly rebuilt
/// client (e.g. after a native SOCKS5/Tor proxy change) and restart the live
/// relay-list subscription on the new client.
pub async fn reapply_cached_relays_to_client(client: Arc<Client>) {
    crate::services::admission_policy::refresh_relay_mirrors();
    let cached_metadata = USER_RELAY_METADATA.peek().clone();
    if let Some(metadata) = cached_metadata {
        apply_metadata_relays_to_pool(&client, &metadata).await;
    }
    apply_local_relays_to_client(client.clone()).await;
    reconcile_indexer_pool(client.clone()).await;
    client.connect().await;
    if crate::stores::auth_store::is_authenticated() {
        stop_relay_list_subscription().await;
        start_relay_list_subscription().await;
    }
}

async fn init_relay_lists_for_pubkey(
    user_pubkey: PublicKey,
    client: Arc<Client>,
) -> Result<(), String> {
    log::info!(
        "Loading relay lists for Settings UI for {}",
        user_pubkey.to_hex()
    );
    match fetch_relay_list(user_pubkey, client.clone()).await {
        Ok(metadata) => {
            log::info!(
                "Loaded {} general relays and {} DM relays",
                metadata.relays.len(),
                metadata.dm_relays.len()
            );
            // Update the signal and AUTH mirror BEFORE adding/connecting the
            // newly discovered user relays so early NIP-42 AUTH challenges on
            // newly added relays immediately see Tier 1 approval.
            {
                let _span = crate::platform::perf::begin("sigwrite:USER_RELAY_METADATA_apply");
                *USER_RELAY_METADATA.write() = Some(metadata.clone());
            }
            crate::services::admission_policy::refresh_relay_mirrors();
            apply_metadata_relays_to_pool(&client, &metadata).await;
            crate::services::search_relays::invalidate_search_relay_cache().await;
            log::debug!("Invalidated search relay cache after NIP-65 update");
            Ok(())
        }
        Err(e) => {
            log::warn!("No relay lists found: {}, using defaults", e);

            let blocked = BLOCKED_RELAYS.peek().clone();
            for dm_relay_url in default_dm_relays() {
                let normalized = dm_relay_url.trim_end_matches('/');
                if blocked
                    .iter()
                    .any(|b| b.trim_end_matches('/') == normalized)
                {
                    continue;
                }
                if !super::coverage::is_connectable_relay_url(&dm_relay_url) {
                    log::warn!(
                        "Skipping unconnectable DM relay (default fallback, nip65 apply): {}",
                        dm_relay_url
                    );
                    continue;
                }
                if let Ok(url) = RelayUrl::parse(&dm_relay_url) {
                    let _ = add_dm_relay_isolated(&client, url).await;
                }
            }

            let default = RelayListMetadata {
                relays: default_relays(),
                dm_relays: default_dm_relays(),
                updated_at: 0,
                dm_relays_updated_at: 0,
            };
            // v3 tripwire (see the Ok arm above).
            {
                let _span = crate::platform::perf::begin("sigwrite:USER_RELAY_METADATA_default");
                *USER_RELAY_METADATA.write() = Some(default);
            }
            crate::services::search_relays::invalidate_search_relay_cache().await;
            log::debug!("Invalidated search relay cache after NIP-65 fallback");
            log::info!(
                "Using default relays. User can configure and publish their relay lists."
            );
            Ok(())
        }
    }
}
/// Publish search relays (kind 10007) as a NIP-51 private list.
///
/// Relay URLs are NIP-44-encrypted into `.content` (private-by-default,
/// per the community convention — other clients default these lists to private). Readers
/// still merge any legacy public-tag lists, so previously-published public
/// lists remain readable everywhere.
pub async fn publish_search_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing search relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(Kind::SearchRelays, relays, client, "Search relay list")
        .await
}
/// Publish blocked relays (kind 10006) as a NIP-51 private list
/// (NIP-44-encrypted content; see `publish_search_relays`).
pub async fn publish_blocked_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing blocked relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::BlockedRelays,
        relays,
        client,
        "Blocked relay list",
    )
    .await
}
/// Publish private outbox relays (kind 10013, NIP-37) as a NIP-51 private
/// list (NIP-44-encrypted content).
pub async fn publish_outbox_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing outbox relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10013),
        relays,
        client,
        "Private outbox relay list",
    )
    .await
}
/// Publish favorite/feed relays (kind 10012) as a NIP-51 private list
/// (NIP-44-encrypted content).
pub async fn publish_favorite_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing favorite relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10012),
        relays,
        client,
        "Favorite relay list",
    )
    .await
}
/// Publish indexer relays (kind 10086, community convention) as a NIP-51
/// private list (NIP-44-encrypted content).
///
/// Historically this gift-wrapped a rumor (NIP-59), which no standard client
/// could read; it now uses the same plain replaceable + encrypted-content
/// community shape.
pub async fn publish_indexer_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing indexer relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10086),
        relays,
        client,
        "Indexer relay list",
    )
    .await
}
/// Publish proxy relays (kind 10087, community convention) as a NIP-51
/// private list (NIP-44-encrypted content).
pub async fn publish_proxy_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing proxy relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10087),
        relays,
        client,
        "Proxy relay list",
    )
    .await
}
/// Publish broadcast relays (kind 10088, community convention) as a NIP-51
/// private list (NIP-44-encrypted content). The effective broadcast set is
/// the union of this list and the locally-stored broadcast relays.
pub async fn publish_broadcast_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing broadcast relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10088),
        relays,
        client,
        "Broadcast relay list",
    )
    .await
}
/// Publish trusted relays (kind 10089, community convention) as a NIP-51
/// private list (NIP-44-encrypted content).
pub async fn publish_trusted_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing trusted relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10089),
        relays,
        client,
        "Trusted relay list",
    )
    .await
}
/// Version guard for the unified own-lists loader: the `created_at` of the
/// newest list event applied per kind this session. Prevents a stale copy
/// (e.g. an indexer backup lagging the user's own relays) from regressing a
/// fresher signal write.
static OWN_LIST_APPLIED_AT: GlobalSignal<HashMap<u16, u64>> = Signal::global(HashMap::new);

/// Forget the per-kind "newest applied" timestamps. Account-scoped: after an
/// account switch the guard must not compare the next account's lists
/// against the previous account's (an older list would be skipped as
/// stale). Called from the central logout registry.
pub fn reset_own_list_guard() {
    OWN_LIST_APPLIED_AT.write().clear();
}

/// Write an own-list value with partial-read safety: authoritative
/// (complete) reads always win — including a legitimate empty clear; partial
/// reads (decrypt failed, e.g. an extension without NIP-44 support) only
/// seed an empty signal and never clobber disk-seeded state. Returns `true`
/// when the signal was written.
fn write_own_list(
    signal: &GlobalSignal<Vec<String>>,
    urls: Vec<String>,
    complete: bool,
) -> bool {
    if complete || (signal.peek().is_empty() && !urls.is_empty()) {
        *signal.write() = urls;
        true
    } else {
        false
    }
}

/// Apply a batch of the user's own NIP-51 relay-list events to the global
/// signals.
///
/// Collect phase (awaits): newest-wins fold per kind, then decrypt+merge each
/// winner through the shared codec. Write phase: a synchronous burst of
/// signal writes — a `GlobalSignal::write()` guard must never be held across
/// a yield point (Dioxus `BorrowMutError`).
async fn apply_own_nip51_lists(events: Vec<nostr::event::Event>) {
    let newest = nip51_lists::fold_newest_per_kind(events);
    let mut to_apply: Vec<(u16, u64, nip51_lists::MergedRelayList)> = Vec::new();
    for (kind, event) in newest {
        if !nip51_lists::OWN_RELAY_LIST_KINDS.iter().any(|k| k.as_u16() == kind) {
            continue;
        }
        let created_at = event.created_at.as_secs();
        let applied_at = OWN_LIST_APPLIED_AT.peek().get(&kind).copied().unwrap_or(0);
        if created_at < applied_at {
            log::debug!(
                "Skipping stale own relay list kind {kind} ({created_at} < {applied_at})"
            );
            continue;
        }
        let merged = nip51_lists::merge_relay_list_event(&event).await;
        to_apply.push((kind, created_at, merged));
    }

    for (kind, created_at, merged) in to_apply {
        let urls = merged.urls().to_vec();
        let complete = merged.is_complete();
        let written = match kind {
            10086 => write_own_list(&INDEXER_RELAYS, urls, complete),
            10087 => write_own_list(&PROXY_RELAYS, urls, complete),
            10089 => write_own_list(&TRUSTED_RELAYS, urls, complete),
            10006 => write_own_list(&BLOCKED_RELAYS, urls, complete),
            10013 => write_own_list(&OUTBOX_RELAYS, urls, complete),
            // Search/favorites: an authoritative empty clear falls back to
            // the defaults below (the app cannot search/browse with zero
            // relays — "never empty" accessor semantics).
            10007 => {
                let written = write_own_list(&SEARCH_RELAYS, urls, complete);
                if SEARCH_RELAYS.peek().is_empty() {
                    *SEARCH_RELAYS.write() = default_search_relays();
                }
                written
            }
            10012 => {
                let written = write_own_list(&FAVORITE_RELAYS, urls, complete);
                if FAVORITE_RELAYS.peek().is_empty() {
                    *FAVORITE_RELAYS.write() = default_favorite_relays();
                }
                written
            }
            // Broadcast: the signal is the union of the local (browser)
            // list and the Nostr kind 10088 list. Only the Nostr portion is
            // mirrored per-pubkey so local-only entries never leak into it.
            10088
                if (complete || (BROADCAST_RELAYS.peek().is_empty() && !urls.is_empty())) =>
            {
                let union =
                    nip51_lists::merge_urls(BROADCAST_RELAYS.peek().clone(), urls.clone());
                *BROADCAST_RELAYS.write() = union;
                if let Ok(pk) = nostr_client::get_cached_pubkey() {
                    super::persistence::persist_list_mirror(&pk, "broadcast", &urls);
                }
                true
            }
            _ => false,
        };
        if written {
            OWN_LIST_APPLIED_AT.write().insert(kind, created_at);
        }
    }

    // Defaults-if-unseeded for kinds that ship defaults and produced no
    // event this pass (a disk-seeded custom list must survive an empty or
    // failed network fetch — see `apply_defaults_if_unseeded`).
    apply_defaults_if_unseeded(Ok(Vec::new()), &SEARCH_RELAYS, default_search_relays, "search");
    apply_defaults_if_unseeded(
        Ok(Vec::new()),
        &FAVORITE_RELAYS,
        default_favorite_relays,
        "favorite",
    );
}

/// Shared post-apply steps: persist the mirror, make the user's indexer list
/// authoritative in the pool, and re-enable profile fetches that were marked
/// exhausted while the (possibly wrong, default or dead) indexer set was in
/// use (issue #374).
async fn finalize_own_lists_applied(client: Arc<Client>) {
    super::persistence::persist_public_relay_lists();
    reconcile_indexer_pool(client).await;
    crate::stores::profiles::reset_profile_exhaustion();
}

/// Initialize all own NIP-51 relay lists for the current user.
///
/// One REQ for kinds 10006/10007/10012/10013/10086/10087/10088/10089 against
/// the user's relays (`client.fetch_events` targets READ-flagged members,
/// which include the user's full kind 10002 set once `USER_RELAYS_APPLIED`
/// is true). Each kind folds newest-wins, then merges the public `relay`
/// tags with the NIP-44-encrypted `.content` (legacy NIP-04 fallback per
/// NIP-51's compatibility clause). On fetch error the disk-seeded values are
/// kept untouched (the caller logs and moves on).
///
/// This replaces the old split `init_nip51_relay_lists` (public-tags-only
/// parse via four separate REQs) and `init_private_relay_lists` (a
/// gift-wrap query that could not reach the NIP-17 inbox relays where gift
/// wraps actually live, silently pinning defaults for the session).
pub async fn init_own_relay_lists(client: Arc<Client>) -> Result<(), String> {
    let pubkey = nostr_client::get_cached_pubkey().map_err(|_| "No signer attached")?;
    log::info!("Fetching own NIP-51 relay lists for {}", pubkey.to_hex());
    let filter = Filter::new()
        .author(pubkey)
        .kinds(nip51_lists::OWN_RELAY_LIST_KINDS.to_vec())
        .limit(64);
    let events = client
        .fetch_events(filter)
        .timeout(Duration::from_secs(10))
        .await
        .map_err(|e| e.to_string())?;
    apply_own_nip51_lists(events.into_iter().collect()).await;
    finalize_own_lists_applied(client).await;
    Ok(())
}
/// Add indexer relays to the pool as DISCOVERY-only.
///
/// DISCOVERY-only relays are available for `fetch_events_from` but are
/// invisible to broadcast subscriptions (no READ flag). They are evictable
/// by `cleanup_gossip_relays` after inactivity.
///
/// Previously this triple-added each URL, upgrading indexers to
/// READ+WRITE+DISCOVERY, causing every broadcast subscription to fan out
/// to all 6 indexers unnecessarily.
pub async fn add_indexer_relays_to_client(client: Arc<Client>) {
    // Use get_indexer_relay_urls() (falls back to DEFAULT_INDEXER_RELAYS when the
    // user hasn't published or mirrored a custom kind 10086). Reading
    // INDEXER_RELAYS directly may return empty at startup — before the mirror
    // seed or `init_own_relay_lists` populates the signal — so the pool would
    // contain zero indexers and metadata fetches fail.
    let indexer_urls = get_indexer_relay_urls();
    if indexer_urls.is_empty() {
        return;
    }
    log::info!("Adding {} indexer relays as DISCOVERY-only", indexer_urls.len());
    for url_str in &indexer_urls {
        if !super::coverage::is_connectable_relay_url(url_str) {
            log::warn!(
                "Skipping unconnectable indexer relay (kind 10086, add_indexer_relays): {}",
                url_str
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(url_str) {
            let _ = client
                .add_relay(url)
                .capabilities(RelayCapabilities::DISCOVERY)
                .await;
        }
    }
}

/// Make the user's kind 10086 indexer list authoritative in the relay pool.
///
/// Adds the effective indexer set as DISCOVERY-only members and — only when a
/// user list is actually known (`INDEXER_RELAYS` non-empty) — removes the
/// default indexers that the user's list excludes, so "Settings → Relays"
/// reflects the user's configuration instead of keeping six defaults
/// connected forever (issue #374).
///
/// Removal is guarded: only pool members serving **no** other purpose
/// (neither a READ nor a WRITE capability) are removed, so a relay that
/// also carries general traffic (e.g. damus.io is both a default general
/// relay and a boot discovery relay) is never touched. This is safe
/// because indexers are DISCOVERY-only: no READ/WRITE subscription can
/// be disrupted.
pub async fn reconcile_indexer_pool(client: Arc<Client>) {
    let effective = get_indexer_relay_urls();
    if effective.is_empty() {
        return;
    }
    for url in &effective {
        if !super::coverage::is_connectable_relay_url(url) {
            log::warn!(
                "Skipping unconnectable indexer relay (kind 10086, reconcile_indexer_pool): {}",
                url
            );
            continue;
        }
        if let Ok(u) = RelayUrl::parse(url) {
            let _ = client
                .add_relay(u)
                .capabilities(RelayCapabilities::DISCOVERY)
                .await;
        }
    }
    // No published/mirrored user list -> the defaults ARE the effective set;
    // nothing is stale. Keep the historical add-only behavior.
    if INDEXER_RELAYS.peek().is_empty() {
        return;
    }
    let effective_set: HashSet<RelayUrl> = effective
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .collect();
    let stale_candidates: Vec<RelayUrl> = DEFAULT_INDEXER_RELAYS
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .filter(|u| !effective_set.contains(u))
        .collect();
    if stale_candidates.is_empty() {
        return;
    }
    // `relays().all()` includes DISCOVERY-only members (unlike the default
    // `client.relays()` which filters to READ|WRITE).
    let all_relays = client.relays().all().await;
    for url in stale_candidates {
        let removable = all_relays
            .get(&url)
            .map(|relay| {
                let caps = relay.capabilities();
                !caps.has_any(RelayCapabilities::READ)
                    && !caps.has_any(RelayCapabilities::WRITE)
            })
            .unwrap_or(false);
        if removable {
            log::info!(
                "Removing default indexer {} not in the user's kind 10086 list",
                url.as_str()
            );
            let _ = client.remove_relay(url).force().await;
        }
    }
    // Connect any indexers newly added above (`pool.connect()` is a no-op for
    // already-connected members).
    client.connect().await;
}

/// Set when an indexer fetch found no connected indexer. The next successful
/// pass clears it and resets profile exhaustion, so pubkeys marked missing
/// during the disconnected window are retried once the indexers are actually
/// reachable (issue #374: `PROFILE_EXHAUSTED` used to suppress feed-mention
/// retries for 5 minutes even after the right relays connected).
static INDEXERS_EVER_DOWN: AtomicBool = AtomicBool::new(false);

/// Error returned by [`fetch_events_from_indexers`] when indexers are
/// configured but none is connected yet (a cold start racing the TLS
/// handshakes). Public so callers — notably the profile batch fetcher — can
/// distinguish "wait briefly and retry" from hard failures.
pub const INDEXERS_NOT_CONNECTED_ERR: &str = "No indexer relays connected yet";

/// Fetch events from the indexer relays.
///
/// Indexer relays are DISCOVERY-only pool members. `can_read()` includes the
/// DISCOVERY capability (`RelayCapabilities::can_read` = READ | GOSSIP |
/// DISCOVERY), so a targeted `fetch_events` (which sends REQ messages) is
/// permitted on them even though they have no READ capability. This keeps
/// them invisible to broadcast `subscribe`/`fetch_events` calls (which only
/// target READ-capability relays), avoiding fan-out on every subscription
/// while still allowing targeted metadata/relay-list queries.
///
/// **Resilience:** only indexers that are pool members **and currently
/// connected** are targeted. This is essential because the SDK's targeted
/// fetch returns `Ok(empty)` — not an `Err` — when every target relay is
/// still `NotReady`/unconnected (it just logs each relay and skips
/// it). If we passed all indexer URLs blindly, a cold start (indexers still
/// handshaking) would yield `Ok(empty)`, which the profile-exhaustion logic
/// would misread as "genuinely no metadata" and mark every pubkey exhausted —
/// poisoning retries for 5 minutes. By returning a clear `Err` when no indexer
/// is connected yet, the exhaustion logic keeps those pubkeys retryable.
///
/// This is the **only sanctioned way** to read from indexer relays. Never use
/// `client.fetch_events()` for metadata/relay-list discovery — it targets only
/// READ-flagged relays and will silently miss every indexer.
pub async fn fetch_events_from_indexers(
    client: &Client,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let indexer_urls: Vec<RelayUrl> = get_indexer_relay_urls()
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .collect();
    if indexer_urls.is_empty() {
        return Err("No indexer relays configured".to_string());
    }
    // `relays().all()` includes DISCOVERY-only relays (unlike the default
    // `client.relays()` which filters to READ|WRITE). Filter to indexers that
    // are actually connected so the fetch can't silently return empty.
    let all_relays = client.relays().all().await;
    let connected: Vec<RelayUrl> = indexer_urls
        .iter()
        .filter(|url| {
            all_relays
                .get(*url)
                .map(|r| r.status().is_connected())
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    if connected.is_empty() {
        INDEXERS_EVER_DOWN.store(true, Ordering::SeqCst);
        return Err(INDEXERS_NOT_CONNECTED_ERR.to_string());
    }
    // Indexers (re)connected after a disconnected window: pubkeys marked
    // exhausted during that window were likely misses against the wrong or
    // dead relay set, not genuinely missing metadata — retry them, along
    // with any profile fetches that errored outright during the window.
    if INDEXERS_EVER_DOWN.swap(false, Ordering::SeqCst) {
        crate::stores::profiles::reset_profile_exhaustion();
        crate::stores::profiles::retry_profile_fetch_errors();
    }
    let reached = connected.len();
    let targets: Vec<(RelayUrl, Vec<Filter>)> = connected
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    // Stream incrementally with quorum-EOSE early exit instead of waiting for
    // ALL indexers to EOSE: one sluggish indexer can no longer stall past the
    // caller's budget and discard fast results from the other 5 indexers.
    let mut notifications = client.notifications();
    let sub_id = SubscriptionId::generate();
    if let Err(e) = client
        .subscribe(targets)
        .with_id(sub_id.clone())
        .close_on(
            nostr_sdk::prelude::SubscribeAutoCloseOptions::default()
                .exit_policy(nostr_sdk::prelude::ReqExitPolicy::ExitOnEOSE),
        )
        .await
    {
        log::warn!("Indexer fetch subscribe failed: {e}");
        return Err(format!("Indexer fetch failed: {e}"));
    }

    // RAII cancellation guard: if an outer `select!` budget cancels this future
    // mid-flight, send `CLOSE` on the root scope so indexers never leak zombie REQs.
    struct UnsubscribeOnDrop {
        client: Client,
        sub_id: SubscriptionId,
        armed: bool,
    }
    impl Drop for UnsubscribeOnDrop {
        fn drop(&mut self) {
            if !self.armed || std::thread::panicking() {
                return;
            }
            let client = self.client.clone();
            let sub_id = self.sub_id.clone();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "indexer_unsub_drop",
                async move {
                    let _ = client.unsubscribe(&sub_id).await;
                },
            );
        }
    }
    let mut unsub_guard = UnsubscribeOnDrop {
        client: client.clone(),
        sub_id: sub_id.clone(),
        armed: true,
    };
    let quorum = crate::stores::nostr_client::eose::fetch_quorum_threshold(reached).max(1);
    const INDEXER_GRACE: Duration = Duration::from_millis(400);
    let mut events_by_id: HashMap<nostr::event::EventId, nostr::event::Event> = HashMap::new();
    let mut answered: HashSet<RelayUrl> = HashSet::new();
    let mut quorum_hit_at: Option<instant::Instant> = None;
    let deadline = crate::platform::timer::sleep(timeout);
    tokio::pin!(deadline);
    loop {
        let grace_fut = async {
            if let Some(hit) = quorum_hit_at {
                let remaining = INDEXER_GRACE.saturating_sub(hit.elapsed());
                crate::platform::timer::sleep(remaining).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = &mut deadline => break,
            _ = grace_fut => break,
            notif = notifications.next() => {
                match notif {
                    Some(nostr_sdk::client::ClientNotification::Event {
                        subscription_id,
                        event,
                        ..
                    }) if subscription_id == sub_id => {
                        events_by_id.entry(event.id).or_insert(*event);
                    }
                    Some(nostr_sdk::client::ClientNotification::Message { relay_url, message }) => {
                        match message.as_ref() {
                            nostr::message::relay::RelayMessage::Event { subscription_id, event }
                                if subscription_id.as_ref() == &sub_id =>
                            {
                                events_by_id
                                    .entry(event.id)
                                    .or_insert_with(|| (**event).clone());
                            }
                            nostr::message::relay::RelayMessage::EndOfStoredEvents(id)
                                if id.as_ref() == &sub_id =>
                            {
                                answered.insert(relay_url);
                                if answered.len() >= reached {
                                    break;
                                }
                                if answered.len() >= quorum && quorum_hit_at.is_none() {
                                    quorum_hit_at = Some(instant::Instant::now());
                                }
                            }
                            nostr::message::relay::RelayMessage::Closed { subscription_id, .. }
                                if subscription_id.as_ref() == &sub_id =>
                            {
                                answered.insert(relay_url);
                                if answered.len() >= reached {
                                    break;
                                }
                                if answered.len() >= quorum && quorum_hit_at.is_none() {
                                    quorum_hit_at = Some(instant::Instant::now());
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(nostr_sdk::client::ClientNotification::Shutdown) | None => break,
                    Some(_) => {}
                }
            }
        }
    }
    unsub_guard.armed = false;
    let _ = client.unsubscribe(&sub_id).await;
    Ok(events_by_id.into_values().collect())
}

/// Wait until at least one indexer relay is connected, or `timeout` elapses.
///
/// Event-driven via `nostr_sdk::monitor::Monitor` (zero 500ms polling).
/// Returns `true` if an indexer connected within the timeout, `false` otherwise.
pub async fn wait_for_indexer_connected(client: &Client, timeout: Duration) -> bool {
    use futures::FutureExt;
    use nostr_sdk::monitor::MonitorNotification;
    use nostr_sdk::relay::RelayStatus;

    let indexer_urls: std::collections::HashSet<RelayUrl> = get_indexer_relay_urls()
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .collect();
    if indexer_urls.is_empty() {
        return false;
    }

    // Subscribe BEFORE checking current state so no transition is missed.
    let mut monitor_rx = crate::stores::nostr_client::subscribe_monitor();

    let is_any_indexer_connected =
        |all_relays: &std::collections::HashMap<RelayUrl, nostr_sdk::relay::Relay>| {
        indexer_urls
            .iter()
            .any(|url| all_relays.get(url).is_some_and(|r| r.status().is_connected()))
    };

    if is_any_indexer_connected(&client.relays().all().await) {
        return true;
    }

    let start = instant::Instant::now();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            log::warn!(
                "wait_for_indexer_connected: no indexer connected after {:?}",
                timeout
            );
            return false;
        }
        let remaining_ms = timeout
            .saturating_sub(elapsed)
            .as_millis()
            .max(1)
            .min(u32::MAX as u128) as u32;

        if monitor_rx.is_some() {
            let event = {
                let rx = monitor_rx.as_mut().expect("checked is_some");
                let recv_fut = rx.recv().fuse();
                let timer_fut = crate::platform::timer::sleep_ms(remaining_ms).fuse();
                futures::pin_mut!(recv_fut, timer_fut);
                futures::select! {
                    ev = recv_fut => Some(ev),
                    _ = timer_fut => None,
                }
            };
            match event {
                Some(Ok(MonitorNotification::StatusChanged {
                    relay_url,
                    status: RelayStatus::Connected,
                })) if indexer_urls.contains(&relay_url) => return true,
                Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    if is_any_indexer_connected(&client.relays().all().await) {
                        return true;
                    }
                }
                Some(Ok(_)) => continue,
                Some(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    monitor_rx = None;
                }
                None => {
                    log::warn!(
                        "wait_for_indexer_connected: no indexer connected after {:?}",
                        timeout
                    );
                    return false;
                }
            }
        } else {
            let step_ms = remaining_ms.min(500);
            crate::platform::timer::sleep_ms(step_ms).await;
            if is_any_indexer_connected(&client.relays().all().await) {
                return true;
            }
        }
    }
}

/// Publish one of the user's own "discovery" events to the indexer relays.
///
/// The user's own kind 0 (metadata), kind 10002 (relay list) and kind 10050
/// (DM inbox relays) events MUST be advertised to the well-known public
/// indexers so other clients can discover the user (NIP-65: "Clients SHOULD
/// spread an author's kind:10002 event to... well-known public indexers").
///
/// Indexer relays are DISCOVERY-only, and `can_write()` does NOT include
/// DISCOVERY (`RelayCapabilities::can_write` = WRITE | GOSSIP), so a
/// targeted send on a DISCOVERY relay is rejected. We therefore
/// open a short-lived ephemeral connection (default capabilities grant
/// READ+WRITE) for the
/// single publish, which idles out afterwards. This is acceptable because
/// self-data publishes are infrequent (profile/relay edits), unlike the
/// constant metadata-fetch path which must never use ephemeral connections
/// (those would grant READ+WRITE and cause broadcast fan-out).
///
/// Self-data advertisement pattern: connect ephemerally only when the
/// relay isn't already connected.
pub async fn publish_event_to_indexers(
    client: &Client,
    event: &nostr::event::Event,
) -> std::result::Result<usize, String> {
    let indexer_urls = get_indexer_relay_urls();
    if indexer_urls.is_empty() {
        return Ok(0);
    }
    let ephemeral =
        crate::stores::relay::coverage::connect_ephemeral_relays_guarded(client, &indexer_urls)
            .await;
    if ephemeral.connected.is_empty() {
        ephemeral.cleanup().await;
        log::warn!("Could not connect to any indexer relay for self-data publish");
        return Ok(0);
    }
    let urls: Vec<RelayUrl> = ephemeral
        .connected
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .collect();
    // Boot-added DISCOVERY-only indexers already sit in the pool without
    // WRITE or GOSSIP, so `send_event().to(...)` rejects them with
    // `write_disabled`. Temporarily grant `GOSSIP` for this single publish
    // (preserving existing TCP/TLS connections and native SOCKS5 proxy) and
    // restore immediately afterwards.
    let mut temp_promoted: Vec<RelayUrl> = Vec::new();
    for url in &urls {
        if let Ok(Some(relay)) = client.relay(url).await
            && !relay.capabilities().load().can_write() {
                relay.capabilities().add(RelayCapabilities::GOSSIP);
                temp_promoted.push(url.clone());
            }
    }
    let send_res = client.send_event(event).to(urls).await;
    for url in &temp_promoted {
        if let Ok(Some(relay)) = client.relay(url).await {
            relay.capabilities().remove(RelayCapabilities::GOSSIP);
        }
    }
    ephemeral.cleanup().await;
    match send_res {
        Ok(output) => {
            let ok = output.success.len();
            if !output.failed.is_empty() {
                log::warn!(
                    "Self-data publish to indexers: {ok} ok, {} failed: {:?}",
                    output.failed.len(),
                    output.failed.keys().collect::<Vec<_>>()
                );
            } else {
                log::info!("Self-data event advertised to {ok} indexer relay(s)");
            }
            Ok(ok)
        }
        Err(e) => {
            log::warn!("Failed to advertise self-data to indexers: {e}");
            Err(format!("Indexer publish failed: {e}"))
        }
    }
}
/// Backup pass: fetch all of the user's own relay lists from the indexer
/// relays.
///
/// Kinds 10002/10050 keep the timestamp-gated backup-fill below; the NIP-51
/// private kinds re-run the unified apply (`apply_own_nip51_lists`), which
/// merges public tags with the encrypted `.content` and is version-guarded
/// so a stale indexer copy can never regress a fresher list already read
/// from the user's own relays. Routed through `fetch_events_from_indexers`
/// (connected-filter) instead of a raw `fetch_events_from`, so a cold start
/// can't silently yield an empty result.
pub async fn fetch_own_lists_from_indexers(client: Arc<Client>) {
    // Attribution span: interleaves indexer fetch awaits with
    // USER_RELAY_METADATA / own-list signal writes.
    let _span = crate::platform::perf::begin("nip65_backup");
    let my_pubkey = match crate::stores::nostr_client::get_cached_pubkey() {
        Ok(pk) => pk,
        Err(_) => return,
    };
    log::info!("Fetching own relay lists from indexer relays as backup");
    let mut kinds: Vec<Kind> = vec![Kind::RelayList, Kind::InboxRelays];
    kinds.extend(nip51_lists::OWN_RELAY_LIST_KINDS);
    let filter = Filter::new()
        .author(my_pubkey)
        .kinds(kinds)
        .limit(40);
    let events = match fetch_events_from_indexers(&client, filter, Duration::from_secs(8)).await {
        Ok(events) => events,
        Err(e) => {
            log::warn!("Failed to fetch own lists from indexers: {}", e);
            return;
        }
    };
    let (public_events, private_events): (Vec<&nostr::event::Event>, Vec<&nostr::event::Event>) = events
        .iter()
        .partition(|e| matches!(e.kind.as_u16(), 10002 | 10050));
    apply_own_nip51_lists(private_events.into_iter().cloned().collect()).await;
    let mut best_10002: Option<&nostr::event::Event> = None;
    let mut best_10050: Option<&nostr::event::Event> = None;
    for event in public_events {
        let slot = match event.kind.as_u16() {
            10002 => &mut best_10002,
            10050 => &mut best_10050,
            _ => continue,
        };
        let replace = match slot {
            None => true,
            Some(prev) => {
                event.created_at > prev.created_at
                    || (event.created_at == prev.created_at && event.id < prev.id)
            }
        };
        if replace {
            *slot = Some(event);
        }
    }
    let found_relay_list = best_10002.is_some();
    let found_inbox = best_10050.is_some();
    let mut updated_metadata: Option<RelayListMetadata> = None;
    if let Some(event) = best_10002 {
        let parsed = parse_relay_list_event(event);
        if !parsed.is_empty() {
            let current = USER_RELAY_METADATA.read().clone();
            let event_ts = event.created_at.as_secs();
            let current_ts = current.as_ref().map(|m| m.updated_at).unwrap_or(0);
            if event_ts > current_ts {
                let mut metadata = current.unwrap_or_default();
                metadata.relays = parsed;
                metadata.updated_at = event_ts;
                updated_metadata = Some(metadata.clone());
                *USER_RELAY_METADATA.write() = Some(metadata);
                log::info!("Updated relay list from indexer backup");
            }
        }
    }
    if let Some(event) = best_10050 {
        // Same parser as the primary path: NIP-17 `relay` tags plus legacy `r`
        // tags, gated on its own `dm_relays_updated_at` timestamp.
        let dm_relays = parse_dm_relay_list(event);
        if !dm_relays.is_empty() {
            let current = USER_RELAY_METADATA.read().clone();
            let event_ts = event.created_at.as_secs();
            let current_dm_ts = current
                .as_ref()
                .map(|m| m.dm_relays_updated_at)
                .unwrap_or(0);
            let current_dm_empty = current
                .as_ref()
                .map(|m| m.dm_relays.is_empty())
                .unwrap_or(true);
            if current_dm_empty || event_ts > current_dm_ts {
                let mut metadata = current.unwrap_or_default();
                metadata.dm_relays = dm_relays;
                metadata.dm_relays_updated_at = event_ts;
                updated_metadata = Some(metadata.clone());
                *USER_RELAY_METADATA.write() = Some(metadata);
                log::info!("Updated DM relays from indexer backup");
            }
        }
    }
    if let Some(ref metadata) = updated_metadata {
        crate::services::admission_policy::refresh_relay_mirrors();
        apply_metadata_relays_to_pool(&client, metadata).await;
        client.connect().await;
    }
    log::info!(
        "Indexer backup fetch complete: relay_list={} inbox={}",
        found_relay_list, found_inbox
    );
    finalize_own_lists_applied(client).await;
}
const LOCAL_RELAYS_KEY: &str = "nostr_blue_local_relays";
const BROADCAST_RELAYS_KEY: &str = "nostr_blue_broadcast_relays";
/// Load local relays from storage (web uses LocalStorage, native uses filesystem)
#[cfg(feature = "web")]
pub fn load_local_relays() -> Vec<String> {
    match storage::get::<Vec<String>>(LOCAL_RELAYS_KEY) {
        Ok(relays) => relays,
        Err(e) => {
            let lower = e.to_lowercase();
            if lower.contains("not found") || lower.contains("missing") || lower.contains("no key")
            {
                return Vec::new();
            }
            log::error!(
                "Failed to load local relays from storage: {}, key: {}",
                e,
                LOCAL_RELAYS_KEY
            );
            Vec::new()
        }
    }
}
/// Load broadcast relays from storage (web uses LocalStorage, native uses filesystem)
#[cfg(feature = "web")]
pub fn load_broadcast_relays() -> Vec<String> {
    match storage::get::<Vec<String>>(BROADCAST_RELAYS_KEY) {
        Ok(relays) => relays,
        Err(e) => {
            let lower = e.to_lowercase();
            if lower.contains("not found") || lower.contains("missing") || lower.contains("no key")
            {
                return Vec::new();
            }
            log::error!(
                "Failed to load broadcast relays from storage: {}, key: {}",
                e,
                BROADCAST_RELAYS_KEY
            );
            Vec::new()
        }
    }
}
#[cfg(feature = "native")]
pub fn load_local_relays() -> Vec<String> {
    let path = dirs::config_dir().map(|p| {
        p.join("nostr_blue")
            .join(format!("{}.json", LOCAL_RELAYS_KEY))
    });
    match path {
        Some(p) if p.exists() => match fs::read_to_string(&p) {
            Ok(json) => match serde_json::from_str(&json) {
                Ok(relays) => relays,
                Err(e) => {
                    log::error!("Failed to parse local relays JSON from {:?}: {}", p, e);
                    Vec::new()
                }
            },
            Err(e) => {
                log::error!("Failed to read local relays file {:?}: {}", p, e);
                Vec::new()
            }
        },
        _ => Vec::new(),
    }
}
#[cfg(feature = "native")]
pub fn load_broadcast_relays() -> Vec<String> {
    let path = dirs::config_dir().map(|p| {
        p.join("nostr_blue")
            .join(format!("{}.json", BROADCAST_RELAYS_KEY))
    });
    match path {
        Some(p) if p.exists() => match fs::read_to_string(&p) {
            Ok(json) => match serde_json::from_str(&json) {
                Ok(relays) => relays,
                Err(e) => {
                    log::error!("Failed to parse broadcast relays JSON from {:?}: {}", p, e);
                    Vec::new()
                }
            },
            Err(e) => {
                log::error!("Failed to read broadcast relays file {:?}: {}", p, e);
                Vec::new()
            }
        },
        _ => Vec::new(),
    }
}
/// Save local relays to browser LocalStorage (web-only)
#[cfg(feature = "web")]
pub fn save_local_relays(relays: &[String]) {
    if let Err(e) = storage::set(LOCAL_RELAYS_KEY, &relays) {
        log::error!("Failed to save local relays: {}", e);
    }
}
/// Save broadcast relays to browser LocalStorage (web-only)
#[cfg(feature = "web")]
pub fn save_broadcast_relays(relays: &[String]) -> Result<(), String> {
    storage::set(BROADCAST_RELAYS_KEY, &relays)
        .map_err(|e| format!("Failed to save broadcast relays: {}", e))
}
#[cfg(feature = "native")]
pub fn save_local_relays(relays: &[String]) {
    let Some(config_dir) = dirs::config_dir().map(|p| p.join("nostr_blue")) else {
        log::error!("Could not determine config directory for local relays");
        return;
    };
    if let Err(e) = fs::create_dir_all(&config_dir) {
        log::error!("Failed to create config directory {:?}: {}", config_dir, e);
        return;
    }
    let path = config_dir.join(format!("{}.json", LOCAL_RELAYS_KEY));
    let temp_path = config_dir.join(format!("{}.json.tmp", LOCAL_RELAYS_KEY));
    match serde_json::to_string(relays) {
        Ok(json) => {
            if let Err(e) = fs::write(&temp_path, &json) {
                log::error!(
                    "Failed to write local relays temp file {:?}: {}",
                    temp_path,
                    e
                );
                let _ = fs::remove_file(&temp_path);
                return;
            }
            if let Err(e) = fs::rename(&temp_path, &path) {
                log::error!(
                    "Failed to atomically replace local relays {:?} with {:?}: {}",
                    path,
                    temp_path,
                    e
                );
                let _ = fs::remove_file(&temp_path);
            }
        }
        Err(e) => {
            log::error!("Failed to serialize local relays: {}", e);
        }
    }
}
#[cfg(feature = "native")]
pub fn save_broadcast_relays(relays: &[String]) -> Result<(), String> {
    let Some(config_dir) = dirs::config_dir().map(|p| p.join("nostr_blue")) else {
        return Err("Could not determine config directory for broadcast relays".to_string());
    };
    if let Err(e) = fs::create_dir_all(&config_dir) {
        return Err(format!(
            "Failed to create config directory {:?} for broadcast relays: {}",
            config_dir, e
        ));
    }
    let path = config_dir.join(format!("{}.json", BROADCAST_RELAYS_KEY));
    let temp_path = config_dir.join(format!("{}.json.tmp", BROADCAST_RELAYS_KEY));
    match serde_json::to_string(relays) {
        Ok(json) => {
            if let Err(e) = fs::write(&temp_path, &json) {
                let _ = fs::remove_file(&temp_path);
                return Err(format!(
                    "Failed to write broadcast relays temp file {:?}: {}",
                    temp_path, e
                ));
            }
            if let Err(e) = fs::rename(&temp_path, &path) {
                let _ = fs::remove_file(&temp_path);
                return Err(format!(
                    "Failed to atomically replace broadcast relays {:?} with {:?}: {}",
                    path, temp_path, e
                ));
            }
            Ok(())
        }
        Err(e) => Err(format!("Failed to serialize broadcast relays: {}", e)),
    }
}
/// Initialize local relays from cache
/// Call during app init BEFORE async client init
pub fn init_local_relays_from_cache() {
    let relays = load_local_relays();
    if !relays.is_empty() {
        log::info!("Loaded {} local relays from cache", relays.len());
        *LOCAL_RELAYS.write() = relays;
    }
    let broadcast_relays = load_broadcast_relays();
    if !broadcast_relays.is_empty() {
        log::info!(
            "Loaded {} broadcast relays from cache",
            broadcast_relays.len()
        );
        *BROADCAST_RELAYS.write() = broadcast_relays;
    }
}
/// Add local relays to the client connection pool
/// Called after client init to merge local relays with other sources
pub async fn apply_local_relays_to_client(client: Arc<Client>) {
    let local_relays = LOCAL_RELAYS.peek().clone();
    if local_relays.is_empty() {
        return;
    }
    let blocked_relays = BLOCKED_RELAYS.peek().clone();
    log::info!("Adding {} local relays to client pool", local_relays.len());
    for relay_url in local_relays {
        let normalized = relay_url.trim_end_matches('/');
        if blocked_relays
            .iter()
            .any(|b| b.trim_end_matches('/') == normalized)
        {
            log::info!("Skipping blocked local relay: {}", relay_url);
            continue;
        }
        if !super::coverage::is_connectable_relay_url(&relay_url) {
            log::warn!(
                "Skipping unconnectable local relay (LOCAL_RELAYS, apply_local_relays): {}",
                relay_url
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(&relay_url) {
            match client.add_relay(url.clone()).await {
                Ok(_) => log::info!("Added local relay: {}", relay_url),
                Err(e) => log::warn!("Failed to add local relay {}: {}", relay_url, e),
            }
        }
    }
}

/// Apply an optional NIP-51 list fetch result with defaults-if-unseeded
/// semantics: a non-empty result always wins; an empty result or an error
/// writes the defaults ONLY when the signal holds nothing (no custom list
/// was seeded from disk). A disk-seeded custom list must survive an
/// empty/failed network refresh — `persist_public_relay_lists` mirrors
/// the signal right after `init_own_relay_lists`, so clobbering it here
/// would durably replace the user's list with defaults across sessions
/// (one offline boot = defaults forever).
pub(crate) fn apply_defaults_if_unseeded(
    result: Result<Vec<String>, String>,
    signal: &GlobalSignal<Vec<String>>,
    defaults: fn() -> Vec<String>,
    label: &str,
) {
    match result {
        Ok(relays) if !relays.is_empty() => {
            log::info!("Loaded {} {} relays from Nostr", relays.len(), label);
            *signal.write() = relays;
        }
        outcome => {
            if signal.read().is_empty() {
                match outcome {
                    Err(ref e) => log::warn!("Failed to fetch {label} relays: {e}, using defaults"),
                    Ok(_) => log::info!("No {label} relays found, using defaults"),
                }
                *signal.write() = defaults();
            } else {
                match outcome {
                    Err(ref e) => {
                        log::warn!("Failed to fetch {label} relays: {e}, keeping seeded list")
                    }
                    Ok(_) => log::info!("No {label} relays found, keeping seeded list"),
                }
            }
        }
    }
}
/// Track the current real-time subscription ID for NIP-65 updates
pub static RELAY_LIST_SUBSCRIPTION_ID: GlobalSignal<Option<SubscriptionId>> =
    Signal::global(|| None);
static RELAY_LIST_SUBSCRIPTION: std::sync::LazyLock<
    std::sync::Mutex<Option<crate::stores::subscription_manager::SpawnedSubscription>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

/// Non-default persistent relay sets (Mostro P2P and specialty relays).
/// Used when pruning unused `DEFAULT_RELAYS` after applying a user's NIP-65 list.
fn is_non_default_persistent_relay(url: &RelayUrl) -> bool {
    use crate::stores::relay::specialty::p2p_urls::MOSTRO_DEFAULT_RELAYS;
    use crate::stores::relay::specialty::urls::{GIF, LIVELIER, RADIO, RADIO_FALLBACK, VIDEO};

    let specialty = [VIDEO, GIF, RADIO, RADIO_FALLBACK, LIVELIER];
    MOSTRO_DEFAULT_RELAYS
        .iter()
        .copied()
        .chain(specialty.iter().copied())
        .any(|p| RelayUrl::parse(p).map(|parsed| &parsed == url).unwrap_or(false))
}

/// Returns true if `url` is one of the app's persistent relay sets (defaults,
/// Mostro P2P, or specialty relays for video/GIF/radio).
fn is_persistent_relay(url: &RelayUrl) -> bool {
    use crate::stores::relay::pool::DEFAULT_RELAYS;

    DEFAULT_RELAYS
        .iter()
        .copied()
        .any(|p| RelayUrl::parse(p).map(|parsed| &parsed == url).unwrap_or(false))
        || is_non_default_persistent_relay(url)
}

pub async fn start_relay_list_subscription() {
    let _span = crate::platform::perf::begin("nip65_sub");
    if RELAY_LIST_SUBSCRIPTION_ID.read().is_some() {
        log::debug!("Relay list subscription already active");
        return;
    }
    let old_sub = RELAY_LIST_SUBSCRIPTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(old_sub) = old_sub {
        old_sub.shutdown().await;
    }
    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => {
            log::warn!("Cannot start relay list subscription: no client");
            return;
        }
    };
    let my_pubkey_str = match crate::stores::auth_store::get_pubkey() {
        Some(pk) => pk,
        None => {
            log::warn!("Cannot start relay list subscription: not authenticated");
            return;
        }
    };
    let my_pubkey = match PublicKey::from_bech32(&my_pubkey_str)
        .or_else(|_| PublicKey::from_hex(&my_pubkey_str))
    {
        Ok(pk) => pk,
        Err(e) => {
            log::error!("Invalid pubkey for relay list subscription: {}", e);
            return;
        }
    };
    let session_gen = crate::stores::auth_store::session_generation();
    let filter = Filter::new()
        .author(my_pubkey)
        .kind(Kind::RelayList)
        .limit(1);
    let client_for_cb = client.clone();
    #[allow(clippy::arc_with_non_send_sync)]
    let is_stale: crate::stores::subscription_manager::StaleCheck = Arc::new(std::sync::Mutex::new(
        Box::new(move || !crate::stores::auth_store::session_current(session_gen)),
    ));
    #[allow(clippy::arc_with_non_send_sync)]
    let on_event: crate::stores::subscription_manager::OnEvent = Arc::new(std::sync::Mutex::new(
        Box::new(move |event: &nostr::event::Event| {
            if !crate::stores::auth_store::session_current(session_gen)
                || event.pubkey != my_pubkey
            {
                return;
            }
            let event_ts = event.created_at.as_secs();
            let current_ts = USER_RELAY_METADATA
                .peek()
                .as_ref()
                .map(|m| m.updated_at)
                .unwrap_or(0);
            if event_ts <= current_ts {
                return;
            }
            let new_relays = parse_relay_list_event(event);
            if new_relays.is_empty() {
                return;
            }
            let client = client_for_cb.clone();
            crate::platform::spawn::spawn_forever_catch_unwind("nip65_live_apply", async move {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                log::info!("Received newer NIP-65 relay list update (kind 10002, ts={event_ts})");
                let old_urls: HashSet<RelayUrl> = USER_RELAY_METADATA
                    .peek()
                    .clone()
                    .unwrap_or_default()
                    .relays
                    .iter()
                    .filter_map(|r| RelayUrl::parse(&r.url).ok())
                    .collect();
                let new_urls: HashSet<RelayUrl> = new_relays
                    .iter()
                    .filter_map(|r| RelayUrl::parse(&r.url).ok())
                    .collect();

                let blocked = BLOCKED_RELAYS.peek().clone();
                for relay_config in &new_relays {
                    let normalized = relay_config.url.trim_end_matches('/');
                    if blocked
                        .iter()
                        .any(|b| b.trim_end_matches('/') == normalized)
                    {
                        continue;
                    }
                    if !super::coverage::is_connectable_relay_url(&relay_config.url) {
                        log::warn!(
                            "Skipping unconnectable relay (live relay-list update, nip65 handler): {}",
                            relay_config.url
                        );
                        continue;
                    }
                    if let Ok(url) = RelayUrl::parse(&relay_config.url) {
                        let caps = capabilities_for_relay_config(relay_config);
                        let _ = apply_relay_with_capabilities(&client, url, caps).await;
                    }
                }

                let to_remove: Vec<RelayUrl> = old_urls.difference(&new_urls).cloned().collect();
                for url in to_remove {
                    if is_persistent_relay(&url) {
                        continue;
                    }
                    log::info!(
                        "Removing relay no longer in NIP-65 list: {}",
                        url.as_str()
                    );
                    let _ = client.remove_relay(url).force().await;
                }

                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                let mut metadata = USER_RELAY_METADATA.peek().clone().unwrap_or_default();
                if event_ts <= metadata.updated_at {
                    return;
                }
                metadata.relays = new_relays;
                metadata.updated_at = event_ts;
                {
                    let _span = crate::platform::perf::begin("sigwrite:USER_RELAY_METADATA_live");
                    *USER_RELAY_METADATA.write() = Some(metadata);
                }
                crate::services::admission_policy::refresh_relay_mirrors();
                client.connect().await;
                super::persistence::persist_public_relay_lists();
                crate::services::search_relays::invalidate_search_relay_cache().await;
                log::info!("Invalidated search relay cache after NIP-65 update");
            });
        }),
    ));
    match crate::stores::subscription_manager::spawn_subscription_forever(
        client,
        crate::stores::subscription_manager::SubTarget::Auto(filter),
        None,
        is_stale,
        on_event,
    )
    .await
    {
        Ok(sub) => {
            let sub_id = sub.id().clone();
            *RELAY_LIST_SUBSCRIPTION_ID.write() = Some(sub_id.clone());
            *RELAY_LIST_SUBSCRIPTION
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(sub);
            log::info!("Started relay list subscription: {:?}", sub_id);
        }
        Err(e) => {
            log::error!("Failed to start relay list subscription: {}", e);
        }
    }
}

pub async fn stop_relay_list_subscription() {
    let sub = RELAY_LIST_SUBSCRIPTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(sub) = sub {
        log::info!("Stopping relay list subscription: {:?}", sub.id());
        sub.shutdown().await;
    } else {
        let existing_id = RELAY_LIST_SUBSCRIPTION_ID.peek().clone();
        if let Some(id) = existing_id
            && let Some(client) = crate::stores::nostr_client::get_client() {
                log::info!("Stopping relay list subscription: {:?}", id);
                crate::stores::subscription_manager::unsubscribe(&client, &id).await;
            }
    }
    *RELAY_LIST_SUBSCRIPTION_ID.write() = None;
}

#[cfg(test)]
mod defaults_if_unseeded_tests {
    use super::*;
    use dioxus::prelude::*;

    /// The defaults-if-unseeded guard: an empty or failed NIP-51 fetch must
    /// keep a custom list that was seeded from disk (otherwise the mirror
    /// persist right after would durably replace the user's list with
    /// defaults), while an unconfigured (empty) signal still receives the
    /// defaults.
    #[test]
    fn empty_or_failed_fetch_keeps_seeded_list() {
        // GlobalSignal access needs a Dioxus runtime on this thread.
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus_core::RuntimeGuard::new(vdom.runtime());

        let custom = vec!["wss://custom.example".to_string()];
        let defaults = || vec!["wss://default.example".to_string()];

        // Seeded custom list + Err -> kept.
        *SEARCH_RELAYS.write() = custom.clone();
        apply_defaults_if_unseeded(Err("offline".into()), &SEARCH_RELAYS, defaults, "search");
        assert_eq!(*SEARCH_RELAYS.read(), custom);

        // Seeded custom list + Ok(empty) -> kept.
        apply_defaults_if_unseeded(Ok(Vec::new()), &SEARCH_RELAYS, defaults, "search");
        assert_eq!(*SEARCH_RELAYS.read(), custom);

        // Unconfigured + Err -> defaults.
        *FAVORITE_RELAYS.write() = Vec::new();
        apply_defaults_if_unseeded(Err("offline".into()), &FAVORITE_RELAYS, defaults, "favorite");
        assert_eq!(*FAVORITE_RELAYS.read(), defaults());

        // Network result always wins over both.
        *SEARCH_RELAYS.write() = Vec::new();
        let fetched = vec!["wss://fetched.example".to_string()];
        apply_defaults_if_unseeded(Ok(fetched.clone()), &SEARCH_RELAYS, defaults, "search");
        assert_eq!(*SEARCH_RELAYS.read(), fetched);

        // Reset globals for other tests in the process.
        *SEARCH_RELAYS.write() = Vec::new();
        *FAVORITE_RELAYS.write() = Vec::new();
    }
}

#[cfg(test)]
mod dm_relay_list_parser_tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    fn inbox_event(tags: &[&[&str]]) -> nostr::event::Event {
        let keys = nostr::key::Keys::generate();
        let tags: Vec<nostr::event::Tag> = tags
            .iter()
            .map(|t| nostr::event::Tag::parse(t.iter().copied()).unwrap())
            .collect();
        nostr::event::EventBuilder::new(Kind::InboxRelays, "")
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    #[test]
    fn parse_dm_relay_list_accepts_nip17_relay_tags() {
        let event = inbox_event(&[&["relay", "wss://inbox.example"], &["relay", "wss://second.example"]]);
        assert_eq!(
            parse_dm_relay_list(&event),
            vec!["wss://inbox.example".to_string(), "wss://second.example".to_string()]
        );
    }

    #[test]
    fn parse_dm_relay_list_accepts_legacy_r_tags() {
        // Older clients published the NIP-65-style tag name in kind 10050.
        let event = inbox_event(&[&["r", "wss://legacy.example"]]);
        assert_eq!(parse_dm_relay_list(&event), vec!["wss://legacy.example".to_string()]);
    }

    #[test]
    fn parse_dm_relay_list_merges_and_deduplicates_both_names() {
        let event = inbox_event(&[
            &["relay", "wss://inbox.example"],
            &["r", "wss://inbox.example"],
            &["r", "ws://plain.example"],
            &["p", "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a"],
        ]);
        // Unrelated tags are ignored; `ws://` is upgraded; the duplicate is dropped.
        assert_eq!(
            parse_dm_relay_list(&event),
            vec!["wss://inbox.example".to_string(), "wss://plain.example".to_string()]
        );
    }

    #[test]
    fn parse_dm_relay_list_ignores_other_kinds_content() {
        let event = inbox_event(&[]);
        assert!(parse_dm_relay_list(&event).is_empty());
    }
}
