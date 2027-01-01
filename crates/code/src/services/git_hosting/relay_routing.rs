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

/// Maximum number of `wss://<origin>` lookup relays derived from non-major-forge
/// HTTPS `clone[]` URLs for a single repository announcement.
const MAX_DERIVED_CLONE_RELAYS: usize = 4;

/// Centralized / non-Nostr git forges whose HTTPS clone origins do not serve
/// NIP-34 Nostr relays and must not be dialed as derived `wss://<origin>` relays.
const NON_NOSTR_GIT_FORGE_HOSTS: &[&str] = &[
    "github.com",
    "gitlab.com",
    "codeberg.org",
    "bitbucket.org",
    "gitea.com",
    "sr.ht",
    "sourceforge.net",
    "launchpad.net",
    "googlesource.com",
    "dev.azure.com",
    "visualstudio.com",
    "radicle.xyz",
    "savannah.gnu.org",
    "savannah.nongnu.org",
    "git.kernel.org",
    "pagure.io",
    "notabug.org",
    "repo.or.cz",
    "gitee.com",
    "framagit.org",
    "salsa.debian.org",
    "invent.kde.org",
    "gitlab.gnome.org",
    "gitlab.freedesktop.org",
];

/// Returns `true` if the relay URL points at a public host using `wss://`
/// (or proxied `.onion` when a native Tor/SOCKS5 proxy is configured), rejecting
/// cleartext `ws://` on clearnet, embedded credentials, loopback, private LAN,
/// IPv4-mapped IPv6, trailing-dot local FQDNs, `0.0.0.0/8`, and Tailscale hosts.
pub fn is_public_relay_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let is_onion = crate::platform::http::is_onion_host(host);
    match parsed.scheme() {
        "wss" => {
            if is_onion && !crate::stores::nostr_client::is_native_proxy_configured() {
                return false;
            }
        }
        "ws" => {
            if !(is_onion && crate::stores::nostr_client::is_native_proxy_configured()) {
                return false;
            }
        }
        _ => return false,
    }
    !is_private_or_local_host(host) && nostrblue_protocol::validation::is_public_host(&parsed)
}

/// Returns `true` if `host` is private, loopback, link-local, unspecified,
/// reserved, IPv4-mapped private IPv6, `.local`/`.localhost`/`.internal`/`.ts.net`
/// (with or without trailing FQDN dot), or unparseable.
///
/// Delegates canonical IP/hostname SSRF checks to `nostrblue_protocol::validation`
/// so valid public domains starting with `fc*`/`fd*` (e.g. `fdroid.org`) are not
/// false-positive blocked.
pub fn is_private_or_local_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return true;
    }
    let unbracketed = if let Some(inner) = trimmed.strip_prefix('[') {
        let Some(inner) = inner.strip_suffix(']') else {
            return true;
        };
        inner
    } else if trimmed.ends_with(']') {
        return true;
    } else {
        trimmed
    };
    if unbracketed.is_empty() {
        return true;
    }
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        return !nostrblue_protocol::validation::is_public_ip(ip);
    }
    let probe_host = if unbracketed.contains(':') {
        format!("[{unbracketed}]")
    } else {
        unbracketed.to_string()
    };
    let Ok(parsed) = url::Url::parse(&format!("https://{probe_host}/")) else {
        return true;
    };
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return true;
    }
    if let Some(url::Host::Domain(domain)) = parsed.host() {
        let lower = domain.trim_end_matches('.').to_ascii_lowercase();
        if lower == "ts.net" || lower.ends_with(".ts.net") {
            return true;
        }
    }
    !nostrblue_protocol::validation::is_public_host(&parsed)
}

fn is_non_nostr_git_forge_host(host: &str) -> bool {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    NON_NOSTR_GIT_FORGE_HOSTS
        .iter()
        .any(|forge| lower == *forge || lower.ends_with(&format!(".{forge}")))
}

/// Derive bounded `wss://<origin>` lookup relays from non-major-forge HTTPS
/// `clone[]` URLs (never `web[]` links, never private/LAN/Tailscale hosts, and
/// never unproxied `.onion` endpoints).
pub fn derive_lookup_relays_from_clone_urls(clone_urls: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in clone_urls {
        if out.len() >= MAX_DERIVED_CLONE_RELAYS {
            break;
        }
        let trimmed = raw.trim();
        let Ok(parsed) = url::Url::parse(trimmed) else {
            continue;
        };
        if parsed.scheme() != "https"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            continue;
        }
        let Some(host) = parsed.host_str() else {
            continue;
        };
        if is_private_or_local_host(host)
            || !nostrblue_protocol::validation::is_public_host(&parsed)
            || is_non_nostr_git_forge_host(host)
        {
            continue;
        }
        if crate::platform::http::is_onion_host(host)
            && !crate::stores::nostr_client::is_native_proxy_configured()
        {
            continue;
        }
        let authority = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        let candidate = format!("wss://{authority}");
        if !is_public_relay_url(&candidate) {
            continue;
        }
        if let Ok(relay_url) = RelayUrl::parse(&candidate) {
            let normalized = relay_url.to_string();
            let key = normalized.trim_end_matches('/').to_ascii_lowercase();
            if seen.insert(key) {
                out.push(normalized);
            }
        }
    }
    out
}

/// Merge explicit repository `relays[]` with `wss://<origin>` lookup relays
/// derived from non-major-forge HTTPS `clone[]` URLs, deduplicated in order.
pub fn lookup_relays_from_repo_remotes(
    relays: &[String],
    clone_urls: &[String],
) -> Vec<String> {
    let mut out = Vec::with_capacity(relays.len() + MAX_DERIVED_CLONE_RELAYS);
    let mut seen: HashSet<String> = HashSet::new();
    for r in relays {
        let trimmed = r.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.trim_end_matches('/').to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    for derived in derive_lookup_relays_from_clone_urls(clone_urls) {
        let key = derived.trim_end_matches('/').to_ascii_lowercase();
        if seen.insert(key) {
            out.push(derived);
        }
    }
    out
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
    if !*HAS_SIGNER.peek() {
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
/// (`"30617:<hex>:<d>"`) or bech32 `naddr`, including `wss://<origin>` lookup
/// relays derived from non-major-forge HTTPS `clone[]` URLs.
pub fn repo_relays_for_naddr(naddr: &str) -> Vec<String> {
    let mut relays = Vec::new();
    let mut clone_urls = Vec::new();
    if let Ok(parsed) = crate::utils::nips::nip19::parse_naddr(naddr) {
        relays.extend(parsed.relay_hints);
        let coord_key = format!("{}:{}:{}", parsed.kind, parsed.pubkey, parsed.identifier);
        if let Some(repo) = crate::stores::code_store::get_cached_repo(&coord_key) {
            relays.extend(repo.relays);
            clone_urls = repo.clone;
        }
    }
    lookup_relays_from_repo_remotes(&relays, &clone_urls)
}

/// Resolve cached repository relay hints from a `Coordinate`, including
/// `wss://<origin>` lookup relays derived from non-major-forge HTTPS `clone[]` URLs.
pub fn repo_relays_for_coordinate(coord: &Coordinate) -> Vec<String> {
    let key = format!(
        "{}:{}:{}",
        coord.kind.as_u16(),
        coord.public_key.to_hex(),
        coord.identifier
    );
    crate::stores::code_store::get_cached_repo(&key)
        .map(|r| lookup_relays_from_repo_remotes(&r.relays, &r.clone))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_private_or_local_host_delegates_to_protocol_validation() {
        for blocked in [
            "",
            "localhost",
            "localhost.",
            "printer.local",
            "printer.local.",
            "meta.internal",
            "meta.internal.",
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "127.1",
            "10.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "224.0.0.1",
            "::1",
            "[::1]",
            "[::ffff:127.0.0.1]",
            "[::ffff:169.254.169.254]",
            "[::ffff:10.0.0.1]",
            "::ffff:127.0.0.1",
            "[fc00::1]",
            "[fd12:3456:789a::1]",
            "node.tail51469b.ts.net",
            "node.tail51469b.ts.net.",
        ] {
            assert!(
                is_private_or_local_host(blocked),
                "{blocked} must be treated as private/local"
            );
        }

        // Public domains starting with `fc`/`fd` must NOT be false-positive blocked.
        for allowed in [
            "fdroid.org",
            "fc-git.example.com",
            "relay.ngit.dev",
            "93.184.216.34",
            "[2606:4700::6810:84e5]",
        ] {
            assert!(
                !is_private_or_local_host(allowed),
                "{allowed} must be treated as public"
            );
        }
    }

    #[test]
    fn test_is_public_relay_url_blocks_ssrf_and_clearnet_ws() {
        assert!(is_public_relay_url("wss://fdroid.org"));
        assert!(is_public_relay_url("wss://fc-git.example.com/relay"));
        assert!(is_public_relay_url("wss://relay.ngit.dev"));

        for rejected in [
            "ws://public.example.com",
            "ws://relay.ngit.dev",
            "https://relay.ngit.dev",
            "wss://user:pass@relay.ngit.dev",
            "wss://[::ffff:127.0.0.1]",
            "wss://[::ffff:169.254.169.254]",
            "wss://localhost.",
            "wss://printer.local.",
            "wss://0.1.2.3",
            "wss://node.tail51469b.ts.net",
        ] {
            assert!(
                !is_public_relay_url(rejected),
                "{rejected} must be rejected"
            );
        }
    }

    #[test]
    fn test_derive_lookup_relays_from_clone_urls_filters_forges_and_private_hosts() {
        let clones = vec![
            "https://github.com/org/repo.git".to_string(),
            "https://gitlab.com/org/repo.git".to_string(),
            "https://codeberg.org/org/repo.git".to_string(),
            "https://relay.ngit.dev/npub1abc/repo.git".to_string(),
            "https://git.shakespeare.diy:8443/npub1abc/repo.git".to_string(),
            "https://fdroid.org/git/repo.git".to_string(),
            "http://insecure.example.com/repo.git".to_string(),
            "git@relay.example.com:org/repo.git".to_string(),
            "https://192.168.1.50/org/repo.git".to_string(),
            "https://[::ffff:127.0.0.1]/org/repo.git".to_string(),
            "https://node.tail51469b.ts.net/org/repo.git".to_string(),
            "https://user:token@private.example.com/org/repo.git".to_string(),
        ];

        let derived = derive_lookup_relays_from_clone_urls(&clones);
        assert_eq!(
            derived,
            vec![
                "wss://relay.ngit.dev".to_string(),
                "wss://git.shakespeare.diy:8443".to_string(),
                "wss://fdroid.org".to_string(),
            ]
        );

        let merged = lookup_relays_from_repo_remotes(
            &["wss://relay.ngit.dev/".to_string()],
            &clones,
        );
        assert_eq!(
            merged,
            vec![
                "wss://relay.ngit.dev/".to_string(),
                "wss://git.shakespeare.diy:8443".to_string(),
                "wss://fdroid.org".to_string(),
            ]
        );
    }
}
