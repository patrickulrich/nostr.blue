//! NIP-5A / NIP-5D manifest discovery, DB-first SWR fetch, and thread-safe
//! active-site registry for the native WRY asynchronous custom protocol handler.

use nostrblue_protocol::CompactSortExt;
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, FromBech32, Kind, PublicKey};
use nostrblue_protocol::nsite::{
    self, NsiteManifest, NsiteTarget, DISCOVERABLE_SITE_KINDS,
};

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::{auth_store, nostr_client};

/// O(1) per-site manifest cache keyed by canonical `address_key`.
pub static NSITE_MANIFESTS: GlobalEntityStore<String, NsiteManifest> =
    Global::new(|| EntityMap::new(256));

/// Discovered public sites & napplets for `/sites` Explore.
pub static DISCOVERED_SITES: GlobalSignal<Vec<NsiteManifest>> = Signal::global(Vec::new);

/// Loading indicator for `/sites` discovery.
pub static SITES_LOADING: GlobalSignal<bool> = Signal::global(|| false);

/// Thread-safe snapshot of currently-mounted/opened site manifests keyed by
/// `site_key` (`s-<32 hex>`), readable directly from WRY's custom-protocol
/// callback off the Dioxus main thread without touching Dioxus signals.
#[cfg_attr(not(feature = "native"), allow(dead_code))]
#[derive(Clone, Debug)]
pub struct ActiveSiteEntry {
    pub manifest: NsiteManifest,
    pub fallback_blossom_servers: Vec<String>,
    pub account_partition: String,
    pub max_cache_bytes: u64,
    /// Ephemeral bridge handshake nonce injected as `<meta name="nb-nsite-nonce">`
    /// into HTML served for this site (avoiding URL query-string nonce leaks).
    pub bridge_nonce: Option<String>,
}

static ACTIVE_SITE_REGISTRY: LazyLock<RwLock<HashMap<String, ActiveSiteEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Register an opened site manifest so the native `nsite://` / `https://nsite.localhost/`
/// protocol handler and Web SW router can serve its verified files immediately.
pub fn register_active_site_manifest(manifest: NsiteManifest) {
    let site_key = manifest.site_key();
    let fallback_blossom_servers = crate::stores::media::blossom_store::get_servers();
    let account_partition = super::blob_cache::current_account_partition();
    let max_cache_bytes = super::pinned::NSITE_PREFS.peek().max_cache_bytes();

    if let Ok(mut reg) = ACTIVE_SITE_REGISTRY.write() {
        let existing_nonce = reg.get(&site_key).and_then(|e| e.bridge_nonce.clone());
        reg.insert(
            site_key,
            ActiveSiteEntry {
                manifest: manifest.clone(),
                fallback_blossom_servers,
                account_partition,
                max_cache_bytes,
                bridge_nonce: existing_nonce,
            },
        );
    }

    if dioxus::core::Runtime::try_current().is_some() {
        NSITE_MANIFESTS
            .resolve()
            .insert_entry(manifest.address_key(), manifest);
    }
}

/// Bind a fresh ephemeral bridge nonce to an active site so HTML responses
/// inject `<meta name="nb-nsite-nonce" ...>` instead of passing `?_nb_nonce=`.
pub fn set_active_site_bridge_nonce(site_key: &str, nonce: &str) {
    if let Ok(mut reg) = ACTIVE_SITE_REGISTRY.write()
        && let Some(entry) = reg.get_mut(site_key)
    {
        entry.bridge_nonce = Some(nonce.to_string());
    }
}

/// Read the active ephemeral bridge nonce for `site_key` (used by Web SW caching).
#[cfg_attr(not(feature = "web"), allow(dead_code))]
pub fn get_active_site_bridge_nonce(site_key: &str) -> Option<String> {
    ACTIVE_SITE_REGISTRY
        .read()
        .ok()
        .and_then(|reg| reg.get(site_key).and_then(|e| e.bridge_nonce.clone()))
}

/// Look up an active site entry by `site_key` (safe from any thread).
#[cfg_attr(not(feature = "native"), allow(dead_code))]
pub fn get_active_manifest_for_site_key(site_key: &str) -> Option<ActiveSiteEntry> {
    ACTIVE_SITE_REGISTRY
        .read()
        .ok()
        .and_then(|reg| reg.get(site_key).cloned())
}

pub(crate) fn clear_active_site_registry() {
    if let Ok(mut reg) = ACTIVE_SITE_REGISTRY.write() {
        reg.clear();
    }
}

/// Parse an Nsite manifest event and reject it if its optional `x` aggregate
/// SHA-256 hash does not match the manifest's declared `(path, hash)` table.
fn parse_verified_manifest(ev: &Event) -> Option<NsiteManifest> {
    let manifest = nsite::parse_manifest_event(ev)?;
    if !manifest.verify_aggregate_hash() {
        log::warn!(
            "Rejecting NIP-5A/5D manifest {} (kind {}): aggregate x-tag hash mismatch",
            manifest.event_id,
            manifest.kind
        );
        return None;
    }
    Some(manifest)
}

/// Fetch a specific NIP-5A/5D manifest (DB-first, then relays).
pub async fn fetch_manifest(target: &NsiteTarget) -> Result<NsiteManifest, String> {
    let key = target.address_key();
    if let Some(cached) = NSITE_MANIFESTS.resolve().peek_entry(&key) {
        register_active_site_manifest(cached.clone());
        // Spawn background refresh for replaceable/addressable manifests.
        if !nsite::is_versioned_kind(target.kind) {
            let target_bg = target.clone();
            let session_gen = auth_store::session_generation();
            crate::platform::spawn::spawn_forever_catch_unwind("nsite_manifest_swr", async move {
                if let Ok(fresh) = fetch_manifest_network_only(&target_bg).await
                    && auth_store::session_current(session_gen)
                {
                    register_active_site_manifest(fresh);
                }
            });
        }
        return Ok(cached);
    }

    let filter = build_target_filter(target)?;

    // 1. Local Nostr DB instant lookup
    if let Some(client) = nostr_client::get_client()
        && let Ok(events) = client.database().query(filter.clone()).await
        && let Some(ev) = events.into_iter().max_by_key(|e| e.created_at)
        && let Some(manifest) = parse_verified_manifest(&ev)
    {
        register_active_site_manifest(manifest.clone());
        return Ok(manifest);
    }

    // 2. Relay fetch
    let manifest = fetch_manifest_network_only(target).await?;
    register_active_site_manifest(manifest.clone());
    Ok(manifest)
}

async fn fetch_manifest_network_only(target: &NsiteTarget) -> Result<NsiteManifest, String> {
    if !target.relays.is_empty() {
        crate::stores::relay::hint_index::record_coordinate_hints(
            &target.address_key(),
            &target.relays,
        );
    }
    let filter = build_target_filter(target)?;
    let fetched = nostr_client::fetch(filter, nostr_client::FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed to fetch site manifest: {e}"))?;

    fetched
        .into_iter()
        .max_by_key(|e| e.created_at)
        .and_then(|e| parse_verified_manifest(&e))
        .ok_or_else(|| "Site manifest not found on connected relays".to_string())
}

fn build_target_filter(target: &NsiteTarget) -> Result<Filter, String> {
    if nsite::is_versioned_kind(target.kind)
        && let Some(ref eid_hex) = target.event_id
    {
        let eid = EventId::from_hex(eid_hex).map_err(|e| format!("Invalid event ID: {e}"))?;
        return Ok(Filter::new().id(eid).limit(1));
    }
    let pk = PublicKey::from_hex(&target.pubkey)
        .or_else(|_| PublicKey::from_bech32(&target.pubkey))
        .map_err(|e| format!("Invalid site author pubkey: {e}"))?;
    let mut filter = Filter::new()
        .author(pk)
        .kind(Kind::from(target.kind))
        .limit(5);
    if nsite::is_named_kind(target.kind)
        && let Some(ref d) = target.d_tag
    {
        filter = filter.identifier(d.clone());
    }
    Ok(filter)
}

/// Discover public NIP-5A sites and NIP-5D napplets across connected relays.
pub async fn discover_sites(limit: usize) -> Result<Vec<NsiteManifest>, String> {
    *SITES_LOADING.write() = true;
    let kinds: Vec<Kind> = DISCOVERABLE_SITE_KINDS
        .iter()
        .copied()
        .map(Kind::from)
        .collect();
    let filter = Filter::new().kinds(kinds).limit(limit.max(20));

    let mut merged: HashMap<String, NsiteManifest> = HashMap::new();

    // Seed from local DB immediately
    if let Some(client) = nostr_client::get_client()
        && let Ok(db_events) = client.database().query(filter.clone()).await
    {
        for ev in db_events {
            if let Some(m) = parse_verified_manifest(&ev)
                && !m.paths.is_empty()
            {
                let key = m.address_key();
                if merged
                    .get(&key)
                    .is_none_or(|prev| m.created_at > prev.created_at)
                {
                    merged.insert(key, m);
                }
            }
        }
    }

    if let Ok(events) = nostr_client::fetch(filter, nostr_client::FetchProfile::Discovery).await {
        for ev in events {
            if let Some(m) = parse_verified_manifest(&ev)
                && !m.paths.is_empty()
            {
                let key = m.address_key();
                if merged
                    .get(&key)
                    .is_none_or(|prev| m.created_at > prev.created_at)
                {
                    merged.insert(key, m);
                }
            }
        }
    }

    let mut list: Vec<NsiteManifest> = merged.into_values().collect();
    list.sort_compact_by_key(|m| std::cmp::Reverse(m.created_at));
    for m in &list {
        NSITE_MANIFESTS
            .resolve()
            .insert_entry(m.address_key(), m.clone());
    }
    *DISCOVERED_SITES.write() = list.clone();
    *SITES_LOADING.write() = false;
    Ok(list)
}

/// Fetch all NIP-5A sites & NIP-5D napplets authored by `pubkey_hex`.
pub async fn fetch_author_sites(pubkey_str: &str) -> Result<Vec<NsiteManifest>, String> {
    let pk = PublicKey::from_bech32(pubkey_str)
        .or_else(|_| PublicKey::from_hex(pubkey_str))
        .map_err(|e| format!("Invalid pubkey: {e}"))?;
    let kinds: Vec<Kind> = DISCOVERABLE_SITE_KINDS
        .iter()
        .copied()
        .map(Kind::from)
        .collect();
    let filter = Filter::new().author(pk).kinds(kinds).limit(50);

    let mut merged: HashMap<String, NsiteManifest> = HashMap::new();
    if let Some(client) = nostr_client::get_client()
        && let Ok(db_events) = client.database().query(filter.clone()).await
    {
        for ev in db_events {
            if let Some(m) = parse_verified_manifest(&ev)
                && !m.paths.is_empty()
            {
                let key = m.address_key();
                if merged
                    .get(&key)
                    .is_none_or(|prev| m.created_at > prev.created_at)
                {
                    merged.insert(key, m);
                }
            }
        }
    }
    if let Ok(events) = nostr_client::fetch(filter, nostr_client::FetchProfile::Fast).await {
        for ev in events {
            if let Some(m) = parse_verified_manifest(&ev)
                && !m.paths.is_empty()
            {
                let key = m.address_key();
                if merged
                    .get(&key)
                    .is_none_or(|prev| m.created_at > prev.created_at)
                {
                    merged.insert(key, m);
                }
            }
        }
    }

    let mut list: Vec<NsiteManifest> = merged.into_values().collect();
    list.sort_compact_by_key(|m| std::cmp::Reverse(m.created_at));
    for m in &list {
        NSITE_MANIFESTS
            .resolve()
            .insert_entry(m.address_key(), m.clone());
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr_sdk::prelude::{EventBuilder, FinalizeEvent, Keys, Tag};

    #[test]
    fn parse_verified_manifest_rejects_tampered_aggregate_hash() {
        let keys = Keys::generate();
        let file_hash = "a".repeat(64);
        let paths = vec![("/index.html".to_string(), file_hash.clone())];
        let good_x = nsite::compute_paths_aggregate_hash(&paths);
        let bad_x = "f".repeat(64);

        let valid_ev = EventBuilder::new(Kind::from(nsite::KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", file_hash.as_str()]))
            .tag(Tag::custom("x", [good_x.as_str(), "aggregate"]))
            .finalize(&keys)
            .unwrap();
        assert!(parse_verified_manifest(&valid_ev).is_some());

        let tampered_ev = EventBuilder::new(Kind::from(nsite::KIND_NSITE_ROOT), "")
            .tag(Tag::custom("path", ["/index.html", file_hash.as_str()]))
            .tag(Tag::custom("x", [bad_x.as_str(), "aggregate"]))
            .finalize(&keys)
            .unwrap();
        assert!(parse_verified_manifest(&tampered_ev).is_none());
    }
}
