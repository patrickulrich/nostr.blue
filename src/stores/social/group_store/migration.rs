//! NIP-29 Group Migration & Fork Detector.
//!
//! Tracks verified admin pubkeys per `(relay_url, group_id)` in a bounded
//! persisted cache (max 256 groups) so when a community relocates or forks to
//! another NIP-29 relay, users opening the old group receive a calm, actionable
//! banner pointing to the active group on the new relay.

use nostrblue_protocol::CompactSortExt;
use super::{group_id_from_parts, Group};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

#[cfg(not(test))]
const ADMIN_CACHE_STORAGE_PREFIX: &str = "nostr_blue_group_admins_v2_";
const MAX_ADMIN_CACHE_GROUPS: usize = 256;

#[cfg(not(test))]
fn current_admin_cache_storage_key() -> String {
    let scope = crate::stores::auth_store::get_pubkey()
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
        .unwrap_or_else(|| "anon".to_string());
    format!("{ADMIN_CACHE_STORAGE_PREFIX}{scope}")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CachedGroupAdminsEntry {
    pub relay_url: String,
    pub group_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub admins: Vec<String>,
    /// Admin pubkeys with direct Schnorr-signed activity observed on this
    /// `(relay_url, group_id)` (prevents malicious relays from forging `39001`
    /// admin lists to trigger cross-relay migration phishing banners).
    #[serde(default)]
    pub admin_signed_evidence: HashSet<String>,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedAdminCache {
    #[serde(default)]
    entries: HashMap<String, CachedGroupAdminsEntry>,
}

struct ScopedAdminCache {
    scope_key: Option<String>,
    cache: PersistedAdminCache,
}

static ADMIN_CACHE: LazyLock<Mutex<ScopedAdminCache>> = LazyLock::new(|| {
    Mutex::new(ScopedAdminCache {
        scope_key: None,
        cache: PersistedAdminCache::default(),
    })
});

fn with_admin_cache<R>(f: impl FnOnce(&mut PersistedAdminCache, &str) -> R) -> R {
    let mut guard = ADMIN_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(not(test))]
    let key = current_admin_cache_storage_key();
    #[cfg(test)]
    let key = "test".to_string();
    if guard.scope_key.as_deref() != Some(key.as_str()) {
        #[cfg(not(test))]
        {
            guard.cache = crate::platform::storage::get::<PersistedAdminCache>(&key)
                .unwrap_or_default();
        }
        #[cfg(test)]
        {
            guard.cache = PersistedAdminCache::default();
        }
        guard.scope_key = Some(key.clone());
    }
    f(&mut guard.cache, &key)
}

/// Clear in-memory admin cache on logout / account switch so private group
/// identities and admin sets never leak across accounts.
pub fn reset_admin_cache() {
    let mut guard = ADMIN_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    guard.scope_key = None;
    guard.cache.entries.clear();
}

/// Detected migration or cross-relay fork sharing verified admin pubkeys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMigrationAlert {
    pub source_relay: String,
    pub source_group_id: String,
    pub target_relay: String,
    pub target_group_id: String,
    pub target_name: Option<String>,
    pub shared_admins: Vec<String>,
    pub target_newer: bool,
}

fn normalize_relay(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

fn normalize_name(name: Option<&str>) -> Option<String> {
    let cleaned = name?
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.len() >= 3 {
        Some(collapsed)
    } else {
        None
    }
}

/// Record verified admin pubkeys for `(relay_url, group_id)` in the bounded
/// persisted cache (evicting oldest entries above 256).
pub fn record_group_admins(
    relay_url: &str,
    group_id: &str,
    group_name: Option<&str>,
    admin_pubkeys: &[String],
    updated_at: u64,
) {
    if admin_pubkeys.is_empty() {
        return;
    }
    let norm_relay = normalize_relay(relay_url);
    let key = group_id_from_parts(&norm_relay, group_id);
    let mut normalized_admins: Vec<String> = admin_pubkeys
        .iter()
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
        .collect();
    normalized_admins.sort();
    normalized_admins.dedup();

    with_admin_cache(|cache, storage_key| {
        let existing_evidence = cache
            .entries
            .get(&key)
            .map(|e| e.admin_signed_evidence.clone())
            .unwrap_or_default();
        cache.entries.insert(
            key,
            CachedGroupAdminsEntry {
                relay_url: relay_url.trim().to_string(),
                group_id: group_id.to_string(),
                name: group_name.map(|s| s.to_string()),
                admins: normalized_admins,
                admin_signed_evidence: existing_evidence,
                updated_at,
            },
        );
        enforce_cap(&mut cache.entries, MAX_ADMIN_CACHE_GROUPS);
        #[cfg(not(test))]
        {
            let _ = crate::platform::storage::set(storage_key, cache);
        }
        #[cfg(test)]
        let _ = storage_key;
    });
}

/// Record cryptographic evidence that `author_pubkey` actually signed an event
/// inside `(relay_url, group_id)` so cross-relay migration detection cannot be
/// spoofed by a malicious relay forging `39001` admin lists.
pub fn record_admin_signed_activity(relay_url: &str, group_id: &str, author_pubkey: &str) {
    let pk_norm = author_pubkey.trim().to_ascii_lowercase();
    if pk_norm.is_empty() {
        return;
    }
    let norm_relay = normalize_relay(relay_url);
    let key = group_id_from_parts(&norm_relay, group_id);
    with_admin_cache(|cache, storage_key| {
        let entry = cache.entries.entry(key).or_insert_with(|| CachedGroupAdminsEntry {
            relay_url: relay_url.trim().to_string(),
            group_id: group_id.to_string(),
            name: None,
            admins: Vec::new(),
            admin_signed_evidence: HashSet::new(),
            updated_at: 0,
        });
        if entry.admin_signed_evidence.insert(pk_norm) {
            #[cfg(not(test))]
            {
                let _ = crate::platform::storage::set(storage_key, cache);
            }
            #[cfg(test)]
            let _ = storage_key;
        }
    });
}

fn enforce_cap(map: &mut HashMap<String, CachedGroupAdminsEntry>, max_entries: usize) {
    if map.len() <= max_entries {
        return;
    }
    let mut by_age: Vec<(String, u64)> = map
        .iter()
        .map(|(k, v)| (k.clone(), v.updated_at))
        .collect();
    by_age.sort_compact_by_key(|(_, ts)| *ts);
    let drop_count = map.len().saturating_sub(max_entries);
    for (k, _) in by_age.into_iter().take(drop_count) {
        map.remove(&k);
    }
}

/// Detect whether `current_group` appears to have migrated or forked onto
/// another relay based on overlapping admin pubkeys in the bounded cache and
/// optional candidate groups (e.g. from the user's `kind:10009` list).
pub fn detect_migrations_for_group(
    current_group: &Group,
    current_admins: &[String],
    known_groups: &[Group],
) -> Vec<GroupMigrationAlert> {
    let cur_relay_norm = normalize_relay(&current_group.relay_url);
    let cur_name_norm = normalize_name(current_group.name.as_deref());
    let cur_admin_set: HashSet<String> = current_admins
        .iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();

    if cur_admin_set.is_empty() {
        return Vec::new();
    }

    let cache_snapshot: Vec<CachedGroupAdminsEntry> =
        with_admin_cache(|cache, _| cache.entries.values().cloned().collect());

    let mut alerts: Vec<GroupMigrationAlert> = Vec::new();
    let mut seen_targets: HashSet<String> = HashSet::new();

    for entry in &cache_snapshot {
        let entry_relay_norm = normalize_relay(&entry.relay_url);
        if entry_relay_norm == cur_relay_norm && entry.group_id == current_group.id {
            continue;
        }
        // Only flag cross-relay migrations/forks (different relay host)
        if entry_relay_norm == cur_relay_norm {
            continue;
        }
        // Require cryptographic admin-signed evidence on the target group/relay
        // so a malicious relay cannot forge a `39001` admin list to phish users.
        let shared: Vec<String> = entry
            .admins
            .iter()
            .filter(|pk| cur_admin_set.contains(*pk) && entry.admin_signed_evidence.contains(*pk))
            .cloned()
            .collect();
        if shared.is_empty() {
            continue;
        }
        let same_id = entry.group_id.eq_ignore_ascii_case(&current_group.id);
        let same_name = cur_name_norm.is_some()
            && cur_name_norm == normalize_name(entry.name.as_deref());
        // Require either matching group_id, matching normalized name, or >=2 shared admins
        if !same_id && !same_name && shared.len() < 2 {
            continue;
        }
        let target_key = group_id_from_parts(&entry_relay_norm, &entry.group_id);
        if seen_targets.insert(target_key) {
            let live_match = known_groups.iter().find(|g| {
                normalize_relay(&g.relay_url) == entry_relay_norm && g.id == entry.group_id
            });
            let target_ts = live_match
                .map(|g| g.created_at)
                .unwrap_or(entry.updated_at);
            alerts.push(GroupMigrationAlert {
                source_relay: current_group.relay_url.clone(),
                source_group_id: current_group.id.clone(),
                target_relay: live_match
                    .map(|g| g.relay_url.clone())
                    .unwrap_or_else(|| entry.relay_url.clone()),
                target_group_id: entry.group_id.clone(),
                target_name: live_match
                    .and_then(|g| g.name.clone())
                    .or_else(|| entry.name.clone()),
                shared_admins: shared,
                target_newer: target_ts >= current_group.created_at,
            });
        }
    }

    alerts.sort_compact_by(|a, b| {
        b.target_newer
            .cmp(&a.target_newer)
            .then_with(|| b.shared_admins.len().cmp(&a.shared_admins.len()))
    });
    alerts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_group(relay: &str, id: &str, name: &str, created_at: u64) -> Group {
        Group {
            id: id.to_string(),
            relay_url: relay.to_string(),
            name: Some(name.to_string()),
            about: None,
            picture: None,
            banner: None,
            is_private: false,
            is_restricted: false,
            is_hidden: false,
            is_closed: false,
            supported_kinds: Vec::new(),
            has_livekit: false,
            parent_id: None,
            child_ids: Vec::new(),
            created_at,
            event: None,
            relay_verified: true,
        }
    }

    #[test]
    fn detects_cross_relay_migration_with_shared_admin_and_matching_name() {
        reset_admin_cache();
        let admin_a = "aaaa1111".to_string();
        record_group_admins(
            "wss://new.relay.example",
            "rust-dev-v2",
            Some("Rust Nostr Devs"),
            std::slice::from_ref(&admin_a),
            2000,
        );
        let old = sample_group("wss://old.relay.example", "rust-dev", "Rust Nostr Devs", 1000);
        // Without admin-signed evidence on the target relay, phishing 39001 must NOT trigger an alert.
        assert!(detect_migrations_for_group(&old, std::slice::from_ref(&admin_a), &[]).is_empty());

        // Once a shared admin actually signs an event on the target group, migration is verified.
        record_admin_signed_activity("wss://new.relay.example", "rust-dev-v2", &admin_a);
        let alerts = detect_migrations_for_group(&old, &[admin_a], &[]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].target_relay, "wss://new.relay.example");
        assert_eq!(alerts[0].target_group_id, "rust-dev-v2");
        assert!(alerts[0].target_newer);
    }

    #[test]
    fn cap_evicts_oldest_entries() {
        let mut map = HashMap::new();
        for i in 0..10u64 {
            map.insert(
                format!("k{i}"),
                CachedGroupAdminsEntry {
                    relay_url: "wss://r.example".to_string(),
                    group_id: format!("g{i}"),
                    name: None,
                    admins: vec!["pk".to_string()],
                    admin_signed_evidence: HashSet::new(),
                    updated_at: i,
                },
            );
        }
        enforce_cap(&mut map, 4);
        assert_eq!(map.len(), 4);
        assert!(map.contains_key("k9"));
        assert!(!map.contains_key("k0"));
    }
}
