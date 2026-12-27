//! NIP-34 / Code Hosting Relay Routing & SDK 0.45 Facade Helpers
//!
//! Centralizes targeted relay reads, NIP-50 search relay routing, GRASP / repo
//! relay writes with `ALLOW_WRITE_FALLBACK`, NIP-09 / NIP-62 filtering, and
//! addressable `(pubkey, d-tag)` deduplication for the `/code` vertical.

use nostrblue_protocol::CompactSortExt;
use crate::stores::event_cache::{is_author_vanished_peek, is_event_deleted_peek};
use crate::stores::nostr_client::{
    self, fetch, fetch_with_client, get_client, FetchProfile, FetchTarget, HAS_SIGNER,
};
use crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::relay::{self, specialty};
use dioxus::signals::ReadableExt;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Returns `true` if the relay URL points at a public host (rejecting loopback,
/// RFC1918 private LAN, link-local, `.local` mDNS, and non-ws(s) schemes).
pub fn is_public_relay_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if !(trimmed.starts_with("wss://") || trimmed.starts_with("ws://")) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    !is_private_or_local_host(host)
}

/// Returns `true` if `host` looks like localhost, loopback, link-local,
/// RFC1918 private LAN, Tailscale CGNAT (`100.64.0.0/10`), or `.local`.
pub fn is_private_or_local_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if h.is_empty()
        || h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h == "::1"
        || h == "::"
        || h.starts_with("fe80:")
        || h.starts_with("fc")
        || h.starts_with("fd")
    {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                let o = v4.octets();
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_documentation()
                    // 100.64.0.0/10 (RFC 6598 CGNAT / Tailscale)
                    || (o[0] == 100 && (o[1] & 0xC0) == 0x40)
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_unique_local()
                    || v6.is_unicast_link_local()
            }
        };
    }
    false
}

/// Normalize a user-supplied relay string to `wss://...` (or `ws://...`).
pub fn normalize_relay_url(raw: &str) -> Option<String> {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix("https://") {
        s = format!("wss://{rest}");
    } else if let Some(rest) = s.strip_prefix("http://") {
        s = format!("ws://{rest}");
    } else if !s.starts_with("wss://") && !s.starts_with("ws://") {
        s = format!("wss://{s}");
    }
    if !is_public_relay_url(&s) {
        // Still allow the active E2E local relay during E2E test runs.
        if !crate::stores::relay::e2e_override::is_active_e2e_relay_url(&s) {
            return None;
        }
    }
    RelayUrl::parse(&s).ok().map(|u| u.to_string())
}

/// Remove events deleted via NIP-09 (`DELETED_EVENTS`) or vanished via NIP-62
/// (`VANISHED_AUTHORS`).
pub fn filter_live_events(events: Vec<Event>) -> Vec<Event> {
    events
        .into_iter()
        .filter(|ev| {
            !is_event_deleted_peek(&ev.id, &ev.pubkey)
                && !is_author_vanished_peek(&ev.pubkey, ev.created_at.as_secs())
        })
        .collect()
}

/// Deduplicate addressable events (`30000..=39999`) by `(kind, pubkey, d-tag)`,
/// keeping the newest `(created_at, Reverse(id))`. Non-addressable events are
/// deduplicated by `EventId`.
pub fn dedup_addressable_events(events: Vec<Event>) -> Vec<Event> {
    let mut best_addr: HashMap<(u16, PublicKey, String), Event> = HashMap::new();
    let mut regular: HashMap<EventId, Event> = HashMap::new();

    for ev in events {
        if ev.kind.is_addressable() {
            let d = ev.tags.identifier().unwrap_or_default().to_string();
            let key = (ev.kind.as_u16(), ev.pubkey, d);
            let replace = match best_addr.get(&key) {
                None => true,
                Some(prev) => {
                    ev.created_at > prev.created_at
                        || (ev.created_at == prev.created_at && ev.id < prev.id)
                }
            };
            if replace {
                best_addr.insert(key, ev);
            }
        } else {
            regular.entry(ev.id).or_insert(ev);
        }
    }

    let mut out: Vec<Event> = best_addr.into_values().chain(regular.into_values()).collect();
    out.sort_compact_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
    out
}

/// Collect connected user READ relays + connected NIP-34 discovery + repo/GRASP
/// relays for a targeted code read.
async fn collect_code_read_relays(
    client: &Client,
    repo_relays: &[String],
) -> Vec<RelayUrl> {
    let mut extras: Vec<String> = Vec::new();
    for r in repo_relays {
        if let Some(norm) = normalize_relay_url(r) {
            extras.push(norm);
        }
    }
    // Include user-configured GRASP servers (Kind 10317) as wss:// relays.
    for domain in crate::stores::grasp_servers::get_user_grasp_relays() {
        if let Some(norm) = normalize_relay_url(&domain) {
            extras.push(norm);
        }
    }

    let mut out: Vec<RelayUrl> =
        specialty::ensure_code_discovery_relays_connected(client, &extras, RELAY_CONNECT_TIMEOUT)
            .await;
    let mut seen: HashSet<RelayUrl> = out.iter().cloned().collect();

    // Include connected pool READ relays so user/NIP-65 relays are always queried.
    for (url, relay) in client.relays().await {
        if relay.status() == RelayStatus::Connected && seen.insert(url.clone()) {
            out.push(url);
        }
    }
    out
}

/// Fetch code-domain events across user READ relays + NIP-34 discovery relays +
/// optional repository/naddr relay hints using the SDK 0.45 facade.
pub async fn fetch_code_events(
    filter: Filter,
    repo_relays: &[String],
    profile: FetchProfile,
) -> Result<Vec<Event>, String> {
    fetch_code_events_multi(vec![filter], repo_relays, profile).await
}

/// Multi-filter version of [`fetch_code_events`].
pub async fn fetch_code_events_multi(
    filters: Vec<Filter>,
    repo_relays: &[String],
    profile: FetchProfile,
) -> Result<Vec<Event>, String> {
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    relay::wait_for_user_relays(Duration::from_secs(5), "code_fetch").await;
    let client = get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let relays = collect_code_read_relays(&client, repo_relays).await;

    let events = if relays.is_empty() {
        fetch(FetchTarget::Auto(filters.clone()), profile).await?
    } else {
        let targets: Vec<(RelayUrl, Vec<Filter>)> = relays
            .into_iter()
            .map(|url| (url, filters.clone()))
            .collect();
        fetch_with_client(&client, FetchTarget::Targeted(targets), profile).await?
    };

    Ok(filter_live_events(events))
}

/// Direct relay fetch that ALSO merges local DB entries for offline resilience
/// without returning early on a partial DB hit.
pub async fn fetch_code_events_with_db_merge(
    filter: Filter,
    repo_relays: &[String],
    profile: FetchProfile,
) -> Result<Vec<Event>, String> {
    let db_events = nostr_client::query_db(filter.clone())
        .await
        .unwrap_or_default();
    let net_res = fetch_code_events(filter, repo_relays, profile).await;
    match net_res {
        Ok(mut net) => {
            let mut seen: HashSet<EventId> = net.iter().map(|e| e.id).collect();
            for ev in db_events {
                if seen.insert(ev.id) {
                    net.push(ev);
                }
            }
            Ok(filter_live_events(net))
        }
        Err(e) => {
            if !db_events.is_empty() {
                Ok(filter_live_events(db_events))
            } else {
                Err(e)
            }
        }
    }
}

/// Fetch fresh events strictly from relays (bypassing DB-only short-circuit)
/// — required for financial idempotency guards such as bounty payment checks.
pub async fn fetch_code_events_fresh(
    filter: Filter,
    repo_relays: &[String],
    profile: FetchProfile,
) -> Result<Vec<Event>, String> {
    fetch_code_events(filter, repo_relays, profile).await
}

/// Search code events using NIP-50 `GOSSIP` search relays when `filter.search` is
/// set, or NIP-34 discovery relays for filter-only queries.
pub async fn search_code_events(filter: Filter) -> Result<Vec<Event>, String> {
    relay::wait_for_user_relays(Duration::from_secs(5), "code_search").await;
    let client = get_client().ok_or_else(|| "Client not initialized".to_string())?;

    if filter.search.is_some() {
        let search_urls = specialty::ensure_search_relays_connected(&client).await;
        let relay_urls: Vec<RelayUrl> = search_urls
            .iter()
            .filter_map(|u| RelayUrl::parse(u).ok())
            .collect();
        if !relay_urls.is_empty() {
            let targets: Vec<(RelayUrl, Vec<Filter>)> = relay_urls
                .into_iter()
                .map(|url| (url, vec![filter.clone()]))
                .collect();
            let mut results =
                fetch_with_client(&client, FetchTarget::Targeted(targets), FetchProfile::Search)
                    .await
                    .unwrap_or_default();
            // Also merge local DB matches for offline/cached discovery.
            if let Ok(db) = nostr_client::query_db(filter.clone()).await {
                let mut seen: HashSet<EventId> = results.iter().map(|e| e.id).collect();
                for ev in db {
                    if seen.insert(ev.id) {
                        results.push(ev);
                    }
                }
            }
            return Ok(filter_live_events(results));
        }
    }

    fetch_code_events_with_db_merge(filter, &[], FetchProfile::Discovery).await
}

/// Sign `builder` with the attached signer and enqueue it to repository relays +
/// user GRASP relays + NIP-65 WRITE relays (`ALLOW_WRITE_FALLBACK`).
///
/// Returns the signed [`Event`] immediately so callers can cache it synchronously
/// instead of doing a fragile 2-second post-publish refetch.
pub async fn publish_code_event(
    builder: EventBuilder,
    repo_relays: &[String],
    queue_type: QueueEventType,
) -> Result<Event, String> {
    let _client = get_client().ok_or_else(|| "Client not initialized".to_string())?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }

    let session_gen = crate::stores::auth_store::session_generation();
    let expected_pk = crate::stores::auth_store::get_pubkey()
        .and_then(|pk| PublicKey::parse(&pk).ok());
    let event = crate::stores::publish_queue::signing::sign_event_builder_for_session(
        builder,
        expected_pk,
        Some(session_gen),
    )
    .await
    .map_err(|e| format!("Failed to sign: {e}"))?;

    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Session changed before enqueueing signed event".to_string());
    }

    let mut targets: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for r in repo_relays
        .iter()
        .cloned()
        .chain(crate::stores::grasp_servers::get_user_grasp_relays())
    {
        if let Some(norm) = normalize_relay_url(&r)
            && seen.insert(norm.to_ascii_lowercase())
        {
            targets.push(norm);
        }
    }

    let mut metadata = HashMap::new();
    let target_opt = if targets.is_empty() {
        None
    } else {
        metadata.insert(ALLOW_WRITE_FALLBACK.to_string(), "1".to_string());
        Some(targets)
    };

    crate::stores::publish_queue::enqueue(event.clone(), queue_type, target_opt, metadata).await;
    Ok(event)
}

/// Resolve cached repository relay hints for a given coordinate string
/// (`"30617:<hex>:<d>"`) or bech32 `naddr`.
pub fn repo_relays_for_naddr(naddr: &str) -> Vec<String> {
    let mut relays = Vec::new();
    if let Ok(parsed) = crate::utils::nips::nip19::parse_naddr(naddr) {
        relays.extend(parsed.relay_hints);
        let coord_key = format!("{}:{}:{}", parsed.kind, parsed.pubkey, parsed.identifier);
        if let Some(repo) = crate::stores::code_store::get_cached_repo(&coord_key) {
            relays.extend(repo.relays);
        }
    }
    relays
}

/// Resolve cached repository relay hints from a `Coordinate`.
pub fn repo_relays_for_coordinate(coord: &Coordinate) -> Vec<String> {
    let key = format!(
        "{}:{}:{}",
        coord.kind.as_u16(),
        coord.public_key.to_hex(),
        coord.identifier
    );
    crate::stores::code_store::get_cached_repo(&key)
        .map(|r| r.relays)
        .unwrap_or_default()
}
