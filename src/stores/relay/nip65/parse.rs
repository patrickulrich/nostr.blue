#![allow(unused_imports)]
use super::super::nip51_lists;
use super::*;
#[cfg(feature = "web")]
use crate::platform::storage;
use crate::stores::nostr_client;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use futures::StreamExt;
use nostr_sdk::prelude::{
    Client, EventBuilder, Filter, FromBech32, Kind, PublicKey, RelayCapabilities, RelayUrl,
    SubscriptionId, Tag,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
#[cfg(all(feature = "native", not(feature = "web")))]
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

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
/// Fetch relay list (kind 10002) and DM relay list (kind 10050) for a user.
///
/// Queries connected READ relays AND DISCOVERY-only indexer relays in parallel
/// (merging the union per kind by `(created_at, Reverse(id))`), because newly
/// logged-in users whose NIP-65/10050 events are not on bootstrap defaults
/// still publish them to indexers (`purplepag.es`, `indexer.coracle.social`, …).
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
    let indexer_filter = Filter::new()
        .author(pubkey)
        .kinds([Kind::RelayList, Kind::from(10050)])
        .limit(10);
    let client_10002 = client.clone();
    let client_10050 = client.clone();
    let client_indexers = client.clone();
    let (result_10002, result_10050, result_indexers) = tokio::join!(
        client_10002
            .fetch_events(filter_10002)
            .timeout(Duration::from_secs(5)),
        client_10050
            .fetch_events(filter_10050)
            .timeout(Duration::from_secs(5)),
        super::indexers::fetch_events_from_indexers(
            &client_indexers,
            indexer_filter,
            Duration::from_secs(5),
        )
    );

    let mut events_10002: Vec<nostr::event::Event> = Vec::new();
    let mut events_10050: Vec<nostr::event::Event> = Vec::new();

    match result_10002 {
        Ok(events) => {
            log::info!("Received {} kind 10002 events from READ relays", events.len());
            events_10002.extend(events);
        }
        Err(e) => {
            log::warn!("Failed to fetch kind 10002 from READ relays: {}", e);
        }
    }
    match result_10050 {
        Ok(events) => {
            log::info!("Received {} kind 10050 events from READ relays", events.len());
            events_10050.extend(events);
        }
        Err(e) => {
            log::warn!("Failed to fetch kind 10050 from READ relays: {}", e);
        }
    }
    match result_indexers {
        Ok(events) => {
            log::info!(
                "Received {} relay-list events from indexers",
                events.len()
            );
            for ev in events {
                if ev.kind == Kind::RelayList {
                    events_10002.push(ev);
                } else if ev.kind == Kind::from(10050) {
                    events_10050.push(ev);
                }
            }
        }
        Err(e) => {
            log::debug!("Indexer fetch for kind 10002/10050 unavailable: {}", e);
        }
    }

    let mut relays = Vec::new();
    let mut dm_relays = Vec::new();
    let mut updated_at = 0u64;
    let mut dm_relays_updated_at = 0u64;

    if let Some(event) = events_10002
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

    if let Some(event) = events_10050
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
    let path = crate::platform::storage::config_dir().map(|p| {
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
    let path = crate::platform::storage::config_dir().map(|p| {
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
    let Some(config_dir) = crate::platform::storage::config_dir().map(|p| p.join("nostr_blue"))
    else {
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
    let Some(config_dir) = crate::platform::storage::config_dir().map(|p| p.join("nostr_blue"))
    else {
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
