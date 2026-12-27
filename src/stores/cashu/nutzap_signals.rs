//! Nutzap global signals (NIP-61)
//!
//! Global signal definitions for nutzap state management.
use super::nutzap::{NutzapInfo, PendingNutzap};
use dioxus::prelude::*;
use lru::LruCache;
use std::num::NonZeroUsize;
use std::sync::{LazyLock, RwLock};
/// My own nutzap info (kind:10019 data)
/// Contains P2PK pubkey, accepted mints, and delivery relays
pub static MY_NUTZAP_INFO: GlobalSignal<Option<NutzapInfo>> = Signal::global(|| None);
const MAX_NUTZAP_INFO_CACHE: usize = 1_000;
/// Bounded LRU cache of other users' nutzap info (pubkey -> NutzapInfo)
/// Used to look up recipient's accepted mints and P2PK pubkey.
pub static NUTZAP_INFO_CACHE: LazyLock<RwLock<LruCache<String, NutzapInfo>>> =
    LazyLock::new(|| {
        RwLock::new(LruCache::new(
            NonZeroUsize::new(MAX_NUTZAP_INFO_CACHE).expect("cap > 0"),
        ))
    });
/// Pending nutzaps awaiting redemption
pub static PENDING_NUTZAPS: GlobalSignal<Vec<PendingNutzap>> = Signal::global(Vec::new);
const LEGACY_AUTO_REDEEM_KEY: &str = "nostr_nutzap_auto_redeem";
const AUTO_REDEEM_KEY_PREFIX: &str = "nostr_nutzap_auto_redeem/";

fn scoped_auto_redeem_key() -> Option<String> {
    crate::stores::auth_store::get_pubkey()
        .map(|pk| format!("{AUTO_REDEEM_KEY_PREFIX}{}", pk.trim().to_ascii_lowercase()))
}

/// Load nutzap auto-redeem setting scoped to the active account (defaults to `true`).
fn load_nutzap_auto_redeem() -> bool {
    let Some(key) = scoped_auto_redeem_key() else {
        return true;
    };
    if let Ok(val) = crate::platform::storage::get::<bool>(&key) {
        return val;
    }
    // One-time migration from legacy unscoped key if present for this session.
    if let Ok(legacy) = crate::platform::storage::get::<bool>(LEGACY_AUTO_REDEEM_KEY) {
        let _ = crate::platform::storage::set(&key, &legacy);
        let _ = crate::platform::storage::delete(LEGACY_AUTO_REDEEM_KEY);
        return legacy;
    }
    true
}
/// Reload the pubkey-scoped auto-redeem preference into `NUTZAP_AUTO_REDEEM`.
pub fn reload_nutzap_auto_redeem() {
    *NUTZAP_AUTO_REDEEM.write() = load_nutzap_auto_redeem();
}
/// Update and persist the active account's nutzap auto-redeem preference.
pub fn set_nutzap_auto_redeem(enabled: bool) -> Result<(), String> {
    *NUTZAP_AUTO_REDEEM.write() = enabled;
    let key = scoped_auto_redeem_key()
        .ok_or_else(|| "Not authenticated — cannot save auto-redeem preference".to_string())?;
    crate::platform::storage::set(&key, &enabled)
}
/// Whether to automatically redeem incoming nutzaps
pub static NUTZAP_AUTO_REDEEM: GlobalSignal<bool> = Signal::global(load_nutzap_auto_redeem);
/// Whether nutzap subscription is currently active
pub static NUTZAP_SUBSCRIPTION_ACTIVE: GlobalSignal<bool> = Signal::global(|| false);
/// Whether nutzap receiving is enabled (kind:10019 published)
pub static NUTZAP_ENABLED: GlobalSignal<bool> = Signal::global(|| false);
/// Clear all nutzap state (for logout/reset)
pub fn clear_nutzap_state() {
    *MY_NUTZAP_INFO.write() = None;
    NUTZAP_INFO_CACHE
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    PENDING_NUTZAPS.write().clear();
    *NUTZAP_SUBSCRIPTION_ACTIVE.write() = false;
    *NUTZAP_ENABLED.write() = false;
    *NUTZAP_AUTO_REDEEM.write() = true;
    log::info!("Cleared nutzap state");
}

/// Add a nutzap info to the cache (LRU-bounded to [`MAX_NUTZAP_INFO_CACHE`]).
pub fn cache_nutzap_info(pubkey: String, info: NutzapInfo) {
    NUTZAP_INFO_CACHE
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .put(pubkey, info);
}

/// Trim the nutzap recipient info cache under memory pressure.
pub fn trim_nutzap_info_cache(max_entries: usize) {
    let mut cache = NUTZAP_INFO_CACHE.write().unwrap_or_else(|e| e.into_inner());
    if max_entries == 0 {
        cache.clear();
        return;
    }
    while cache.len() > max_entries {
        if cache.pop_lru().is_none() {
            break;
        }
    }
}
/// Get cached nutzap info for a pubkey
pub fn get_cached_nutzap_info(pubkey: &str) -> Option<NutzapInfo> {
    NUTZAP_INFO_CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .peek(pubkey)
        .cloned()
}
/// Add a pending nutzap
///
/// Returns `true` if the nutzap was added, `false` if it was a duplicate.
/// This allows callers to skip auto-redeem for duplicates.
pub fn add_pending_nutzap(nutzap: PendingNutzap) -> bool {
    let event_id = nutzap.event_id.clone();
    let mut pending = PENDING_NUTZAPS.write();
    if pending.iter().any(|n| n.event_id == event_id) {
        log::debug!("Skipped duplicate nutzap: {}", event_id);
        return false;
    }
    pending.push(nutzap);
    log::debug!("Added pending nutzap: {}", event_id);
    true
}
/// Remove a pending nutzap by event ID
pub fn remove_pending_nutzap(event_id: &str) {
    PENDING_NUTZAPS.write().retain(|n| n.event_id != event_id);
    log::debug!("Removed pending nutzap: {}", event_id);
}
/// Update a pending nutzap's status
pub fn update_pending_nutzap_status(event_id: &str, status: super::nutzap::NutzapStatus) {
    let mut pending = PENDING_NUTZAPS.write();
    if let Some(nutzap) = pending.iter_mut().find(|n| n.event_id == event_id) {
        nutzap.status = status;
        log::debug!("Updated nutzap {} status", event_id);
    }
}
/// Get current status of a pending nutzap (CDK pattern: read before write)
pub fn get_pending_nutzap_status(event_id: &str) -> Option<super::nutzap::NutzapStatus> {
    PENDING_NUTZAPS
        .read()
        .iter()
        .find(|n| n.event_id == event_id)
        .map(|n| n.status.clone())
}
/// Get count of pending nutzaps (only those with Pending status)
pub fn pending_nutzap_count() -> usize {
    PENDING_NUTZAPS
        .read()
        .iter()
        .filter(|n| matches!(n.status, super::nutzap::NutzapStatus::Pending))
        .count()
}
/// Get total value of pending nutzaps (only those with Pending status)
pub fn pending_nutzap_value() -> u64 {
    PENDING_NUTZAPS
        .read()
        .iter()
        .filter(|n| matches!(n.status, super::nutzap::NutzapStatus::Pending))
        .map(|n| n.amount)
        .sum()
}
