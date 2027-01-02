//! GRASP Server Registry & NIP-34 Kind 10317 User GRASP List
//!
//! Global registry of known & user-configured GRASP (Git Repositories Announced
//! on Servers with Protocol) servers. Hardened against untrusted announcement
//! poisoning so centralized non-CORS forges (GitHub, GitLab, Codeberg, etc.)
//! and private LAN hosts can never bypass CORS proxy routing.

use crate::stores::auth_store;
use crate::stores::nostr_client::{FetchProfile, HAS_SIGNER};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::HashSet;

const DEFAULT_GRASP_DOMAINS: &[&str] = &[
    "relay.ngit.dev",
    "gitnostr.com",
    "ngit.danconwaydev.com",
    "git.shakespeare.diy",
    "git-01.uid.ovh",
    "git-02.uid.ovh",
    "git.jb55.com",
];

/// Centralized git forges that do NOT serve CORS headers for browser git HTTP
/// clones and must never be added to `GRASP_SERVERS` via untrusted Kind 30617 tags.
const NON_GRASP_FORGE_HOSTS: &[&str] = &[
    "github.com",
    "gitlab.com",
    "codeberg.org",
    "bitbucket.org",
    "gitea.com",
    "sr.ht",
    "git.sr.ht",
];

fn default_grasp_set() -> HashSet<String> {
    DEFAULT_GRASP_DOMAINS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Returns `true` if `domain` is eligible to be treated as a GRASP host.
pub fn is_valid_grasp_domain(domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    if d.is_empty() || !d.contains('.') || d.contains('/') || d.contains(':') {
        return false;
    }
    if NON_GRASP_FORGE_HOSTS
        .iter()
        .any(|f| d == *f || d.ends_with(&format!(".{f}")))
    {
        return false;
    }
    if crate::services::git_hosting::relay_routing::is_private_or_local_host(&d) {
        return false;
    }
    true
}

/// Upper bound on session-discovered GRASP domains to prevent unbounded memory growth.
const MAX_GRASP_SERVERS: usize = 256;

/// Global GRASP server registry (domains without scheme).
static GRASP_SERVERS: GlobalSignal<HashSet<String>> = Signal::global(default_grasp_set);

/// Authenticated user's preferred GRASP server URLs from NIP-34 Kind `10317`
/// (`GitUserGraspList`, `g` tags as `wss://...`).
pub static USER_GRASP_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);

/// Add a discovered GRASP server domain (ignoring centralized non-CORS forges,
/// private/LAN hosts, and excess untrusted entries past `MAX_GRASP_SERVERS`).
pub fn add_grasp_server(domain: &str) {
    let normalized = domain.trim().to_ascii_lowercase();
    if !is_valid_grasp_domain(&normalized) {
        return;
    }
    let mut servers = GRASP_SERVERS.write();
    if servers.contains(&normalized) {
        return;
    }
    if servers.len() >= MAX_GRASP_SERVERS {
        return;
    }
    if servers.insert(normalized.clone()) {
        log::debug!("Discovered new GRASP server: {}", normalized);
    }
}

/// Get all known GRASP server domains.
#[allow(dead_code)]
pub fn get_grasp_servers() -> Vec<String> {
    GRASP_SERVERS.read().iter().cloned().collect()
}

/// Check if a domain is a known GRASP server (for CORS proxy decision).
pub fn is_grasp_server(domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    GRASP_SERVERS.read().contains(&d)
}

/// Return the user's preferred GRASP server WebSocket URLs (`wss://...`) from
/// Kind `10317`.
pub fn get_user_grasp_relays() -> Vec<String> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    USER_GRASP_RELAYS.read().clone()
}

/// Reset GRASP state on logout (clears user Kind 10317 list and strips any
/// untrusted session-discovered domains back to built-in defaults).
pub fn reset_grasp_servers() {
    *GRASP_SERVERS.write() = default_grasp_set();
    USER_GRASP_RELAYS.write().clear();
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    if crate::services::git_worker::GitWorkerManager::is_initialized() {
        crate::services::git_worker::GitWorkerManager::update_grasp_servers();
    }
}

/// Load the user's NIP-34 Kind `10317` (`GitUserGraspList`) from relays and
/// hydrate both `USER_GRASP_RELAYS` and `GRASP_SERVERS`.
pub async fn load_user_grasp_list(pubkey: &PublicKey) -> Result<Vec<String>, String> {
    let generation = auth_store::session_generation();
    let filter = Filter::new()
        .kind(Kind::GitUserGraspList)
        .author(*pubkey)
        .limit(5);
    let events = crate::services::git_hosting::relay_routing::fetch_code_events_with_db_merge(
        filter,
        &[],
        FetchProfile::Std,
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Ok(Vec::new());
    }

    let mut urls: Vec<String> = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    if let Some(latest) = events
        .into_iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    {
        for tag in latest.tags.iter() {
            if let Ok(Nip34Tag::Grasp(relay_url)) = Nip34Tag::try_from(tag) {
                let s = relay_url.to_string();
                if let Ok(parsed) = url::Url::parse(&s)
                    && let Some(host) = parsed.host_str()
                    && is_valid_grasp_domain(host)
                {
                    hosts.push(host.to_string());
                    if !urls.contains(&s) {
                        urls.push(s);
                    }
                }
            } else if tag.kind() == "g"
                && let Some(raw) = tag.content()
                && let Some(norm) =
                    crate::services::git_hosting::relay_routing::normalize_relay_url(raw)
                && let Ok(parsed) = url::Url::parse(&norm)
                && let Some(host) = parsed.host_str()
                && is_valid_grasp_domain(host)
            {
                hosts.push(host.to_string());
                if !urls.contains(&norm) {
                    urls.push(norm);
                }
            }
        }
    }

    if !auth_store::session_current(generation) {
        return Ok(Vec::new());
    }
    for host in &hosts {
        add_grasp_server(host);
    }
    *USER_GRASP_RELAYS.write() = urls.clone();
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    if crate::services::git_worker::GitWorkerManager::is_initialized() {
        crate::services::git_worker::GitWorkerManager::update_grasp_servers();
    }
    Ok(urls)
}

/// Publish the user's NIP-34 Kind `10317` (`GitUserGraspList`) to relays.
pub async fn publish_user_grasp_list(raw_urls: &[String]) -> Result<EventId, String> {
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish GRASP list.".to_string());
    }
    let generation = auth_store::session_generation();
    let mut parsed_relays: Vec<RelayUrl> = Vec::new();
    let mut normalized_strings: Vec<String> = Vec::new();
    let mut valid_hosts: Vec<String> = Vec::new();
    for raw in raw_urls {
        let Some(norm) = crate::services::git_hosting::relay_routing::normalize_relay_url(raw)
        else {
            continue;
        };
        let Ok(url) = url::Url::parse(&norm) else {
            continue;
        };
        let Some(host) = url.host_str() else {
            continue;
        };
        if !is_valid_grasp_domain(host) {
            continue;
        }
        if let Ok(relay_url) = RelayUrl::parse(&norm)
            && !normalized_strings.contains(&norm)
        {
            valid_hosts.push(host.to_string());
            normalized_strings.push(norm);
            parsed_relays.push(relay_url);
        }
    }

    let list = nostr::nips::nip34::GitUserGraspList {
        grasp_servers: parsed_relays,
    };
    let builder = list.into_event_builder();
    let event = crate::services::git_hosting::relay_routing::publish_code_event(
        builder,
        &normalized_strings,
        crate::stores::publish_queue::types::QueueEventType::GitHosting,
    )
    .await?;

    if auth_store::session_current(generation) {
        for host in &valid_hosts {
            add_grasp_server(host);
        }
        *USER_GRASP_RELAYS.write() = normalized_strings;
        #[cfg(all(feature = "web", target_arch = "wasm32"))]
        if crate::services::git_worker::GitWorkerManager::is_initialized() {
            crate::services::git_worker::GitWorkerManager::update_grasp_servers();
        }
    }
    Ok(event.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_centralized_forges_and_private_hosts() {
        assert!(!is_valid_grasp_domain("github.com"));
        assert!(!is_valid_grasp_domain("api.github.com"));
        assert!(!is_valid_grasp_domain("gitlab.com"));
        assert!(!is_valid_grasp_domain("codeberg.org"));
        assert!(!is_valid_grasp_domain("localhost"));
        assert!(!is_valid_grasp_domain("127.0.0.1"));
        assert!(!is_valid_grasp_domain("192.168.1.5"));
        assert!(!is_valid_grasp_domain("mybox.local"));
        assert!(is_valid_grasp_domain("relay.ngit.dev"));
        assert!(is_valid_grasp_domain("git.shakespeare.diy"));
    }
}
