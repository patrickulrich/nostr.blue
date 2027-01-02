//! BUD-03 / NIP-B7 user Blossom server list (`kind 10063`), pubkey-scoped
//! local cache with SWR relay refresh, live health + BUD-01 `OPTIONS` probing.

use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::IntoEventBuilder;
use nostr::nips::nipb7::BlossomServerList;
use nostr_blossom::client::{BlossomClient, BlossomServerCapabilities};
use nostr_sdk::prelude::{Filter, FromBech32, Kind, PublicKey, Url};
use serde::{Deserialize, Serialize};
use universal_time::Instant;

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::{auth_store, nostr_client};

/// Primary default Blossom server fallback.
pub const DEFAULT_SERVER: &str = "https://blossom.primal.net";

/// Resilient 2-server default list recommended during new-account onboarding
/// (primary + automatic mirror backup per BUD-03).
pub const RECOMMENDED_DEFAULT_SERVERS: &[&str] = &[
    "https://blossom.primal.net",
    "https://blossom.band",
];

/// Kind 10063 - User Blossom Server List (NIP-B7 / BUD-03).
pub const KIND_USER_BLOSSOM_SERVERS: u16 = 10063;

/// Legacy un-scoped local storage key (read as migration fallback only).
const LEGACY_BLOSSOM_SERVERS_STORAGE_KEY: &str = "nostr_blue_blossom_servers";

/// Neutral, hostname-labeled recommended public Blossom servers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlossomServerPreset {
    pub url: &'static str,
    pub host_label: &'static str,
    pub summary: &'static str,
}

pub const RECOMMENDED_SERVER_PRESETS: &[BlossomServerPreset] = &[
    BlossomServerPreset {
        url: "https://blossom.primal.net",
        host_label: "blossom.primal.net",
        summary: "High-availability public media host",
    },
    BlossomServerPreset {
        url: "https://blossom.band",
        host_label: "blossom.band",
        summary: "Community Blossom media & mirror host",
    },
    BlossomServerPreset {
        url: "https://cdn.satellite.earth",
        host_label: "cdn.satellite.earth",
        summary: "Paid & public CDN Blossom host (BUD-07)",
    },
    BlossomServerPreset {
        url: "https://nostr.download",
        host_label: "nostr.download",
        summary: "Public Blossom upload & mirror server",
    },
];

/// Reachability classification for a configured Blossom server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerHealth {
    #[default]
    Unknown,
    Checking,
    Online { rtt_ms: u32 },
    Slow { rtt_ms: u32 },
    Offline { reason: String },
}

/// Combined live health + BUD-01 `OPTIONS` capability summary for one server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerHealthInfo {
    pub url: String,
    pub health: ServerHealth,
    pub capabilities: BlossomServerCapabilities,
    pub checked_at: u64,
}

/// Fine-grained store for configured Blossom servers (ordered by BUD-03 priority).
#[derive(Clone, Debug, Default, Store)]
pub struct BlossomServersStore {
    pub data: Vec<String>,
}

pub static BLOSSOM_SERVERS: dioxus_stores::GlobalStore<BlossomServersStore> = Global::new(|| {
    BlossomServersStore {
        data: vec![DEFAULT_SERVER.to_string()],
    }
});

/// Whether `fetch_user_servers` has completed at least once this session.
pub static SERVERS_LOADED: GlobalSignal<bool> = Signal::global(|| false);

/// True ONLY when an actual published `kind 10063` event was found in DB or on
/// relays for the active account (false when running on fallback defaults).
pub static BLOSSOM_SERVERS_REMOTE_FOUND: GlobalSignal<bool> = Signal::global(|| false);

/// Per-server live health and BUD-01 `OPTIONS` capabilities keyed by normalized URL.
pub static SERVER_HEALTH: GlobalEntityStore<String, ServerHealthInfo> =
    Global::new(|| EntityMap::new(64));

fn scoped_servers_storage_key() -> String {
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(pk) = auth_store::get_pubkey()
    {
        let norm = crate::utils::nips::nip19::normalize_pubkey(&pk)
            .unwrap_or(pk)
            .trim()
            .to_ascii_lowercase();
        if !norm.is_empty() {
            return format!("{LEGACY_BLOSSOM_SERVERS_STORAGE_KEY}/{norm}");
        }
    }
    LEGACY_BLOSSOM_SERVERS_STORAGE_KEY.to_string()
}

/// Save servers to pubkey-scoped local storage.
fn save_servers_to_storage(servers: &[String]) {
    let key = scoped_servers_storage_key();
    if let Err(e) = crate::platform::storage::set(&key, servers) {
        log::warn!("Failed to save blossom servers to local storage: {}", e);
    }
}

/// Load servers from pubkey-scoped local storage (falling back once to the
/// legacy un-scoped key for pre-upgrade continuity).
pub fn load_servers_from_storage() -> Option<Vec<String>> {
    let scoped = scoped_servers_storage_key();
    if let Ok(servers) = crate::platform::storage::get::<Vec<String>>(&scoped)
        && !servers.is_empty()
    {
        return Some(servers);
    }
    if scoped != LEGACY_BLOSSOM_SERVERS_STORAGE_KEY
        && let Ok(legacy) =
            crate::platform::storage::get::<Vec<String>>(LEGACY_BLOSSOM_SERVERS_STORAGE_KEY)
        && !legacy.is_empty()
    {
        save_servers_to_storage(&legacy);
        return Some(legacy);
    }
    None
}

/// Add a custom Blossom server (validated HTTPS-only).
pub fn add_server(url: String) -> Result<String, String> {
    let normalized = crate::utils::validation::validate_blossom_server_url(&url)?;
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut servers = data.write();
    if !servers.iter().any(|s| s.eq_ignore_ascii_case(&normalized)) {
        servers.push(normalized.clone());
        save_servers_to_storage(&servers);
    }
    Ok(normalized)
}

/// Remove a Blossom server.
pub fn remove_server(url: &str) {
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut servers = data.write();
    servers.retain(|s| !s.eq_ignore_ascii_case(url));
    if servers.is_empty() {
        servers.push(DEFAULT_SERVER.to_string());
    }
    save_servers_to_storage(&servers);
}

/// Get the first server from the list (primary upload target).
pub fn get_primary_server() -> String {
    BLOSSOM_SERVERS
        .resolve()
        .data()
        .read()
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_SERVER.to_string())
}

/// Get all configured Blossom servers in BUD-03 priority order.
pub fn get_servers() -> Vec<String> {
    BLOSSOM_SERVERS.resolve().data().read().clone()
}

/// Non-reactive snapshot of configured Blossom servers (safe in async/event handlers).
pub fn peek_servers() -> Vec<String> {
    if dioxus::core::Runtime::try_current().is_none() {
        return vec![DEFAULT_SERVER.to_string()];
    }
    BLOSSOM_SERVERS.resolve().data().peek().clone()
}

/// Move a server to the primary (index 0) slot.
pub fn set_as_preferred(url: &str) {
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut servers = data.write();
    if let Some(pos) = servers.iter().position(|s| s.eq_ignore_ascii_case(url)) {
        let server = servers.remove(pos);
        servers.insert(0, server);
        save_servers_to_storage(&servers);
    }
}

/// Move a server one slot higher in BUD-03 priority order.
pub fn move_server_up(url: &str) {
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut servers = data.write();
    if let Some(pos) = servers.iter().position(|s| s.eq_ignore_ascii_case(url))
        && pos > 0
    {
        servers.swap(pos, pos - 1);
        save_servers_to_storage(&servers);
    }
}

/// Move a server one slot lower in BUD-03 priority order.
pub fn move_server_down(url: &str) {
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut servers = data.write();
    if let Some(pos) = servers.iter().position(|s| s.eq_ignore_ascii_case(url))
        && pos + 1 < servers.len()
    {
        servers.swap(pos, pos + 1);
        save_servers_to_storage(&servers);
    }
}

/// Set all servers in memory (replaces existing list).
pub fn set_servers(servers: Vec<String>) {
    let store = BLOSSOM_SERVERS.resolve();
    let mut data = store.data();
    let mut current = data.write();
    current.clear();
    if servers.is_empty() {
        current.push(DEFAULT_SERVER.to_string());
    } else {
        current.extend(servers);
    }
}

/// Parse server tags from a `kind 10063` event with strict Blossom URL validation
/// (HTTPS-only, rejecting loopback/private hosts and embedded credentials).
pub fn parse_server_tags(tags: &nostr::event::Tags) -> Vec<String> {
    let mut out = Vec::new();
    for tag in tags.iter() {
        if tag.kind() == "server"
            && let Some(raw) = tag.content()
        {
            match crate::utils::validation::validate_blossom_server_url(raw) {
                Ok(normalized) => {
                    if !out.iter().any(|s: &String| s.eq_ignore_ascii_case(&normalized)) {
                        out.push(normalized);
                    }
                }
                Err(e) => {
                    log::warn!("Rejected unsafe Blossom server URL '{}': {}", raw, e);
                }
            }
        }
    }
    out
}

/// Fetch user's Blossom servers from `kind 10063` (NIP-B7 / BUD-03).
///
/// Uses stale-while-revalidate: hydrates immediately from pubkey-scoped local
/// storage or local DB so uploads work immediately, then ALWAYS checks relays
/// via `fetch_newest_with_quorum` to pick up remote updates made on other
/// devices and accurately record `BLOSSOM_SERVERS_REMOTE_FOUND`.
pub async fn fetch_user_servers() -> Result<Vec<String>, String> {
    let session_gen = auth_store::session_generation();
    let cached_local = load_servers_from_storage();
    if let Some(ref local) = cached_local {
        set_servers(local.clone());
    }

    let db_client = match nostr_client::get_client() {
        Some(c) => c,
        None => {
            *SERVERS_LOADED.write() = true;
            return Ok(cached_local.unwrap_or_else(|| vec![DEFAULT_SERVER.to_string()]));
        }
    };
    let Some(pubkey_str) = auth_store::get_pubkey() else {
        *SERVERS_LOADED.write() = true;
        return Ok(cached_local.unwrap_or_else(|| vec![DEFAULT_SERVER.to_string()]));
    };
    let pubkey = PublicKey::from_bech32(&pubkey_str)
        .or_else(|_| PublicKey::from_hex(&pubkey_str))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;

    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::BlossomServerList)
        .limit(1);

    let mut db_found_servers: Option<Vec<String>> = None;
    if let Ok(db_events) = db_client.database().query(filter.clone()).await
        && let Some(event) = db_events.into_iter().max_by_key(|e| e.created_at)
    {
        crate::stores::list_backup_guard::observe_inbound_event(&event, None);
        let servers = parse_server_tags(&event.tags);
        if !servers.is_empty() {
            if !auth_store::session_current(session_gen) {
                return Ok(servers);
            }
            set_servers(servers.clone());
            save_servers_to_storage(&servers);
            *BLOSSOM_SERVERS_REMOTE_FOUND.write() = true;
            db_found_servers = Some(servers);
        }
    }

    // Wait boundedly for NIP-65 outbox relays before querying relays for newer 10063.
    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(5),
        "blossom_store::fetch_user_servers",
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Ok(get_servers());
    }
    // Re-fetch `get_client()` AFTER `wait_for_user_relays` (R7) so a client
    // rebuild during the wait never leaves this fetch on a shut-down handle.
    let Some(client) = nostr_client::get_client() else {
        *SERVERS_LOADED.write() = true;
        return Ok(db_found_servers
            .or(cached_local)
            .unwrap_or_else(|| vec![DEFAULT_SERVER.to_string()]));
    };
    nostr_client::ensure_relays_ready(&client).await;
    if !auth_store::session_current(session_gen) {
        return Ok(get_servers());
    }

    match crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        Duration::from_secs(6),
    )
    .await
    {
        Ok(Some(event)) => {
            if !auth_store::session_current(session_gen) {
                return Ok(get_servers());
            }
            crate::stores::list_backup_guard::observe_inbound_event(&event, None);
            let servers = parse_server_tags(&event.tags);
            if !servers.is_empty() {
                set_servers(servers.clone());
                save_servers_to_storage(&servers);
                *BLOSSOM_SERVERS_REMOTE_FOUND.write() = true;
                *SERVERS_LOADED.write() = true;
                return Ok(servers);
            }
            *SERVERS_LOADED.write() = true;
            Ok(db_found_servers
                .or(cached_local)
                .unwrap_or_else(|| vec![DEFAULT_SERVER.to_string()]))
        }
        Ok(None) => {
            if !auth_store::session_current(session_gen) {
                return Ok(get_servers());
            }
            *SERVERS_LOADED.write() = true;
            Ok(db_found_servers
                .or(cached_local)
                .unwrap_or_else(|| vec![DEFAULT_SERVER.to_string()]))
        }
        Err(e) => {
            if !auth_store::session_current(session_gen) {
                return Ok(get_servers());
            }
            *SERVERS_LOADED.write() = true;
            if let Some(fallback) = db_found_servers.or(cached_local) {
                log::warn!("Relay fetch for kind 10063 failed ({e}); keeping cached servers");
                Ok(fallback)
            } else {
                Err(format!("Failed to fetch servers: {e}"))
            }
        }
    }
}

/// Publish user's Blossom servers as `kind 10063` (NIP-B7 / BUD-03) using
/// `nostr::nips::nipb7::BlossomServerList` and unified `BlueSigner`.
pub async fn publish_user_servers() -> Result<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    let servers = get_servers();
    let parsed_urls: Vec<Url> = servers
        .iter()
        .filter_map(|raw| {
            let valid = crate::utils::validation::validate_blossom_server_url(raw).ok()?;
            Url::parse(&valid).ok()
        })
        .collect();
    if parsed_urls.is_empty() {
        return Err("At least one valid HTTPS Blossom server is required".to_string());
    }
    log::info!(
        "Publishing {} Blossom servers to kind 10063 via NIP-B7",
        parsed_urls.len()
    );
    let builder = BlossomServerList::new(parsed_urls).into_event_builder();
    let event = super::auth::sign_event_with_active_signer(builder).await?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Media,
        None,
        std::collections::HashMap::new(),
    )
    .await;
    save_servers_to_storage(&servers);
    *BLOSSOM_SERVERS_REMOTE_FOUND.write() = true;
    Ok(event_id)
}

/// Probe a single Blossom server for live RTT health + BUD-01 `OPTIONS` capabilities.
pub async fn probe_server(server_url: &str) -> ServerHealthInfo {
    let normalized = match crate::utils::validation::validate_blossom_server_url(server_url) {
        Ok(valid) => valid,
        Err(reason) => {
            let trimmed = server_url.trim().trim_end_matches('/').to_string();
            let key = trimmed.to_ascii_lowercase();
            let info = ServerHealthInfo {
                url: trimmed,
                health: ServerHealth::Offline {
                    reason: format!("Invalid Blossom server URL: {reason}"),
                },
                capabilities: BlossomServerCapabilities::default(),
                checked_at: crate::platform::timestamp::now_secs(),
            };
            SERVER_HEALTH.resolve().insert_entry(key, info.clone());
            return info;
        }
    };
    let key = normalized.to_ascii_lowercase();

    SERVER_HEALTH.resolve().insert_entry(
        key.clone(),
        ServerHealthInfo {
            url: normalized.clone(),
            health: ServerHealth::Checking,
            capabilities: BlossomServerCapabilities::default(),
            checked_at: crate::platform::timestamp::now_secs(),
        },
    );

    let parsed = match Url::parse(&normalized) {
        Ok(u) => u,
        Err(e) => {
            let info = ServerHealthInfo {
                url: normalized,
                health: ServerHealth::Offline {
                    reason: format!("Invalid URL: {e}"),
                },
                capabilities: BlossomServerCapabilities::default(),
                checked_at: crate::platform::timestamp::now_secs(),
            };
            SERVER_HEALTH.resolve().insert_entry(key, info.clone());
            return info;
        }
    };

    let http = match crate::platform::http::http_client_cloned() {
        Ok(c) => c,
        Err(e) => {
            let info = ServerHealthInfo {
                url: normalized,
                health: ServerHealth::Offline { reason: e },
                capabilities: BlossomServerCapabilities::default(),
                checked_at: crate::platform::timestamp::now_secs(),
            };
            SERVER_HEALTH.resolve().insert_entry(key, info.clone());
            return info;
        }
    };

    let pubkey = auth_store::get_pubkey().and_then(|pk| {
        PublicKey::from_bech32(&pk)
            .or_else(|_| PublicKey::from_hex(&pk))
            .ok()
    });

    let start = Instant::now();
    let client = BlossomClient::with_client(parsed, http);
    let caps = client.probe_capabilities(pubkey.as_ref()).await;
    let rtt_ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;

    let health = if !caps.reachable {
        ServerHealth::Offline {
            reason: "Unreachable or blocked".to_string(),
        }
    } else if rtt_ms > 1_500 {
        ServerHealth::Slow { rtt_ms }
    } else {
        ServerHealth::Online { rtt_ms }
    };

    let info = ServerHealthInfo {
        url: normalized,
        health,
        capabilities: caps,
        checked_at: crate::platform::timestamp::now_secs(),
    };
    SERVER_HEALTH.resolve().insert_entry(key, info.clone());
    info
}

/// Concurrently probe all configured Blossom servers.
pub async fn probe_all_servers() -> Vec<ServerHealthInfo> {
    let servers = get_servers();
    let futs = servers.iter().map(|s| probe_server(s));
    futures::future::join_all(futs).await
}

/// Look up cached health/capabilities for a server URL (reactively tracks only this server).
pub fn get_server_health(server_url: &str) -> Option<ServerHealthInfo> {
    let key = server_url.trim().trim_end_matches('/').to_ascii_lowercase();
    SERVER_HEALTH.resolve().get_tracked(&key)
}

/// Untracked lookup of cached health/capabilities for a server URL.
pub fn peek_server_health(server_url: &str) -> Option<ServerHealthInfo> {
    dioxus::core::Runtime::try_current()?;
    let key = server_url.trim().trim_end_matches('/').to_ascii_lowercase();
    SERVER_HEALTH.resolve().peek_entry(&key)
}

/// Promote a server's health to `Online`/`Slow` after a live `/list` request
/// succeeds, without clobbering any previously probed `OPTIONS` capabilities.
pub(crate) fn mark_server_online_from_list(server_url: &str, rtt_ms: u32) {
    let normalized = crate::utils::validation::validate_blossom_server_url(server_url)
        .unwrap_or_else(|_| server_url.trim().trim_end_matches('/').to_string());
    let key = normalized.to_ascii_lowercase();
    let mut caps = peek_server_health(&normalized)
        .map(|h| h.capabilities)
        .unwrap_or_default();
    caps.reachable = true;
    caps.get = true;
    caps.bud12_list = true;
    let health = if rtt_ms > 1_500 {
        ServerHealth::Slow { rtt_ms }
    } else {
        ServerHealth::Online { rtt_ms }
    };
    SERVER_HEALTH.resolve().insert_entry(
        key,
        ServerHealthInfo {
            url: normalized,
            health,
            capabilities: caps,
            checked_at: crate::platform::timestamp::now_secs(),
        },
    );
}

/// True if the server is known to be `Offline` from a recent probe.
pub fn is_server_known_offline(server_url: &str) -> bool {
    peek_server_health(server_url)
        .is_some_and(|info| matches!(info.health, ServerHealth::Offline { .. }))
}
