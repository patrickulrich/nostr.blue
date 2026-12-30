//! Partitioned SHA-256-verified Blossom blob cache for NIP-5A/5D sites & napplets.
//!
//! Security & integrity invariants:
//! - Every blob is verified (`Sha256::digest(bytes) == expected_sha256`) BEFORE
//!   caching or returning to the sandboxed renderer.
//! - Partitioned by active account hash (`<account_partition>`) and tagged by
//!   `site_key` so logging out or switching accounts never mixes cached data, and
//!   users can inspect or evict individual sites' offline caches.
//! - Native (`desktop` + `mobile_platform`): atomic temp-write + rename on disk
//!   under `platform::storage::cache_dir()/nostr-blue/nsite_blobs/<account>/`
//!   plus a bounded LRU budget (default 256 MB).
//! - Web (`web`): bounded verified in-memory LRU synced into the Service Worker
//!   CacheStorage (`nostr-blue-nsite-v1`) so `/__nsite__/<site_key>/<path>` works
//!   instantly and offline.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};

use lru::LruCache;
use nostr_sdk::prelude::PublicKey;
use nostrblue_protocol::nsite::{is_valid_sha256_hex, NsiteManifest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::stores::media::blossom_store;

/// Maximum bytes kept in the hot in-memory LRU cache (32 MB).
const IN_MEMORY_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Maximum single blob size accepted for in-app nsite serving (32 MB).
const MAX_SINGLE_NSITE_BLOB_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NsiteCacheStats {
    pub total_bytes: u64,
    pub blob_count: usize,
    pub site_count: usize,
    pub per_site_bytes: HashMap<String, u64>,
}

struct MemoryBlobCache {
    lru: LruCache<String, (Vec<u8>, HashSet<String>)>,
    total_bytes: usize,
}

impl Default for MemoryBlobCache {
    fn default() -> Self {
        Self {
            lru: LruCache::new(NonZeroUsize::new(512).expect("cap > 0")),
            total_bytes: 0,
        }
    }
}

static MEMORY_BLOB_CACHE: LazyLock<Mutex<MemoryBlobCache>> =
    LazyLock::new(|| Mutex::new(MemoryBlobCache::default()));

/// Compute short account-partition hash (anonymous when logged out).
pub fn current_account_partition() -> String {
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(pk) = crate::stores::auth_store::get_pubkey()
    {
        let trimmed = pk.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            let h = hex::encode(Sha256::digest(trimmed.as_bytes()));
            return h[..16].to_string();
        }
    }
    "anon".to_string()
}

pub(crate) fn clear_in_memory_blob_lru() {
    if let Ok(mut guard) = MEMORY_BLOB_CACHE.lock() {
        guard.lru.clear();
        guard.total_bytes = 0;
    }
}

fn verify_bytes_sha256(bytes: &[u8], expected_sha256: &str) -> bool {
    if !is_valid_sha256_hex(expected_sha256) {
        return false;
    }
    let actual = hex::encode(Sha256::digest(bytes));
    actual.eq_ignore_ascii_case(expected_sha256)
}

fn memory_get(cache_key: &str, expected_sha256: &str) -> Option<Vec<u8>> {
    let mut guard = MEMORY_BLOB_CACHE.lock().ok()?;
    let (bytes, _) = guard.lru.get(cache_key)?;
    if verify_bytes_sha256(bytes, expected_sha256) {
        Some(bytes.clone())
    } else {
        guard.lru.pop(cache_key);
        None
    }
}

fn memory_put(cache_key: String, site_key: &str, bytes: Vec<u8>) {
    let len = bytes.len();
    if len > IN_MEMORY_MAX_BYTES / 2 {
        return;
    }
    if let Ok(mut guard) = MEMORY_BLOB_CACHE.lock() {
        while guard.total_bytes.saturating_add(len) > IN_MEMORY_MAX_BYTES {
            let Some((_, (evicted, _))) = guard.lru.pop_lru() else {
                break;
            };
            guard.total_bytes = guard.total_bytes.saturating_sub(evicted.len());
        }
        if let Some((_, (prev, mut sites))) = guard.lru.pop_entry(&cache_key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(prev.len());
            sites.insert(site_key.to_string());
            guard.total_bytes = guard.total_bytes.saturating_add(len);
            guard.lru.put(cache_key, (bytes, sites));
        } else {
            let mut sites = HashSet::new();
            sites.insert(site_key.to_string());
            guard.total_bytes = guard.total_bytes.saturating_add(len);
            guard.lru.put(cache_key, (bytes, sites));
        }
    }
}

#[cfg(feature = "native")]
mod disk {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    struct DiskIndexEntry {
        size: u64,
        last_access: u64,
        sites: Vec<String>,
    }

    #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    struct DiskIndex {
        entries: HashMap<String, DiskIndexEntry>,
    }

    #[derive(Default)]
    struct DiskIndexCache {
        by_partition: HashMap<String, DiskIndex>,
        dirty_partitions: HashSet<String>,
    }

    static INDEX_CACHE: LazyLock<Mutex<DiskIndexCache>> =
        LazyLock::new(|| Mutex::new(DiskIndexCache::default()));
    static FLUSH_SCHEDULED: AtomicBool = AtomicBool::new(false);

    fn partition_dir(account_partition: &str) -> PathBuf {
        crate::platform::storage::cache_dir()
            .join("nostr-blue")
            .join("nsite_blobs")
            .join(account_partition)
    }

    fn blobs_dir(account_partition: &str) -> PathBuf {
        partition_dir(account_partition).join("blobs")
    }

    fn index_path(account_partition: &str) -> PathBuf {
        partition_dir(account_partition).join("index.json")
    }

    fn read_index_from_disk(account_partition: &str) -> DiskIndex {
        std::fs::read_to_string(index_path(account_partition))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn write_index_to_disk(account_partition: &str, idx: &DiskIndex) {
        let dir = partition_dir(account_partition);
        let _ = std::fs::create_dir_all(&dir);
        let tmp = dir.join(format!(
            "index.{}.{}.tmp",
            std::process::id(),
            crate::platform::timestamp::now_millis()
        ));
        if let Ok(json) = serde_json::to_string(idx)
            && std::fs::write(&tmp, json).is_ok()
        {
            let _ = std::fs::rename(&tmp, index_path(account_partition));
        }
    }

    fn ensure_partition_loaded<'a>(
        cache: &'a mut DiskIndexCache,
        account_partition: &str,
    ) -> &'a mut DiskIndex {
        if !cache.by_partition.contains_key(account_partition) {
            let loaded = read_index_from_disk(account_partition);
            cache
                .by_partition
                .insert(account_partition.to_string(), loaded);
        }
        cache
            .by_partition
            .get_mut(account_partition)
            .expect("partition just inserted")
    }

    fn flush_dirty_indexes_blocking() {
        let snapshots: Vec<(String, DiskIndex)> = {
            let Ok(mut cache) = INDEX_CACHE.lock() else {
                return;
            };
            let dirty: Vec<String> = cache.dirty_partitions.drain().collect();
            dirty
                .into_iter()
                .filter_map(|p| cache.by_partition.get(&p).cloned().map(|idx| (p, idx)))
                .collect()
        };
        for (partition, idx) in snapshots {
            write_index_to_disk(&partition, &idx);
        }
    }

    /// Schedule a debounced off-UI-thread flush of dirty nsite blob indexes.
    fn schedule_debounced_index_flush() {
        if FLUSH_SCHEDULED.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                FLUSH_SCHEDULED.store(false, Ordering::Release);
                let _ = tokio::task::spawn_blocking(flush_dirty_indexes_blocking).await;
                // If another mutation arrived while flushing, flush again.
                let has_more = INDEX_CACHE
                    .lock()
                    .map(|c| !c.dirty_partitions.is_empty())
                    .unwrap_or(false);
                if has_more {
                    schedule_debounced_index_flush();
                }
            });
        } else {
            FLUSH_SCHEDULED.store(false, Ordering::Release);
            flush_dirty_indexes_blocking();
        }
    }

    pub fn get(account_partition: &str, sha256: &str) -> Option<Vec<u8>> {
        if !is_valid_sha256_hex(sha256) {
            return None;
        }
        let path = blobs_dir(account_partition).join(sha256);
        let bytes = std::fs::read(&path).ok()?;
        if !verify_bytes_sha256(&bytes, sha256) {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        if let Ok(mut cache) = INDEX_CACHE.lock() {
            let now = crate::platform::timestamp::now_secs();
            let idx = ensure_partition_loaded(&mut cache, account_partition);
            if let Some(entry) = idx.entries.get_mut(sha256)
                && now.saturating_sub(entry.last_access) >= 60
            {
                entry.last_access = now;
                cache.dirty_partitions.insert(account_partition.to_string());
                drop(cache);
                schedule_debounced_index_flush();
            }
        }
        Some(bytes)
    }

    pub fn put(
        account_partition: &str,
        site_key: &str,
        sha256: &str,
        bytes: &[u8],
        max_cache_bytes: u64,
    ) {
        if !is_valid_sha256_hex(sha256) || !verify_bytes_sha256(bytes, sha256) {
            return;
        }
        let bdir = blobs_dir(account_partition);
        if std::fs::create_dir_all(&bdir).is_err() {
            return;
        }
        let final_path = bdir.join(sha256);
        if !final_path.exists() {
            let tmp_path = bdir.join(format!(
                "{sha256}.{}.{}.tmp",
                std::process::id(),
                crate::platform::timestamp::now_millis()
            ));
            if std::fs::write(&tmp_path, bytes).is_ok() {
                let _ = std::fs::rename(&tmp_path, &final_path);
            }
        }

        let evicted_paths: Vec<PathBuf> = if let Ok(mut cache) = INDEX_CACHE.lock() {
            let idx = ensure_partition_loaded(&mut cache, account_partition);
            let now = crate::platform::timestamp::now_secs();
            let entry = idx
                .entries
                .entry(sha256.to_string())
                .or_insert_with(|| DiskIndexEntry {
                    size: bytes.len() as u64,
                    last_access: now,
                    sites: Vec::new(),
                });
            entry.size = bytes.len() as u64;
            entry.last_access = now;
            if !entry.sites.iter().any(|s| s == site_key) {
                entry.sites.push(site_key.to_string());
            }

            // Enforce LRU byte budget
            let budget = max_cache_bytes.max(16 * 1024 * 1024);
            let mut total: u64 = idx.entries.values().map(|e| e.size).sum();
            let mut removed = Vec::new();
            if total > budget {
                let mut by_age: Vec<(String, u64, u64)> = idx
                    .entries
                    .iter()
                    .filter(|(k, _)| k.as_str() != sha256)
                    .map(|(k, v)| (k.clone(), v.last_access, v.size))
                    .collect();
                by_age.sort_by_key(|(_, ts, _)| *ts);
                for (old_sha, _, sz) in by_age {
                    if total <= budget {
                        break;
                    }
                    idx.entries.remove(&old_sha);
                    removed.push(bdir.join(&old_sha));
                    total = total.saturating_sub(sz);
                }
            }
            cache.dirty_partitions.insert(account_partition.to_string());
            removed
        } else {
            Vec::new()
        };

        for path in evicted_paths {
            let _ = std::fs::remove_file(path);
        }
        schedule_debounced_index_flush();
    }

    pub fn stats(account_partition: &str) -> NsiteCacheStats {
        let idx = if let Ok(mut cache) = INDEX_CACHE.lock() {
            ensure_partition_loaded(&mut cache, account_partition).clone()
        } else {
            DiskIndex::default()
        };
        let mut per_site: HashMap<String, u64> = HashMap::new();
        let mut total_bytes = 0u64;
        for entry in idx.entries.values() {
            total_bytes = total_bytes.saturating_add(entry.size);
            for s in &entry.sites {
                *per_site.entry(s.clone()).or_insert(0) += entry.size;
            }
        }
        NsiteCacheStats {
            total_bytes,
            blob_count: idx.entries.len(),
            site_count: per_site.len(),
            per_site_bytes: per_site,
        }
    }

    pub fn evict_site(account_partition: &str, site_key: &str) {
        let bdir = blobs_dir(account_partition);
        let to_remove: Vec<PathBuf> = if let Ok(mut cache) = INDEX_CACHE.lock() {
            let idx = ensure_partition_loaded(&mut cache, account_partition);
            let mut removed = Vec::new();
            for (sha, entry) in idx.entries.iter_mut() {
                entry.sites.retain(|s| s != site_key);
                if entry.sites.is_empty() {
                    removed.push(sha.clone());
                }
            }
            for sha in &removed {
                idx.entries.remove(sha);
            }
            cache.dirty_partitions.insert(account_partition.to_string());
            removed.into_iter().map(|sha| bdir.join(sha)).collect()
        } else {
            Vec::new()
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                for path in to_remove {
                    let _ = std::fs::remove_file(path);
                }
            });
        } else {
            for path in to_remove {
                let _ = std::fs::remove_file(path);
            }
        }
        schedule_debounced_index_flush();
    }

    pub fn clear_all(account_partition: &str) {
        let dir = partition_dir(account_partition);
        if let Ok(mut cache) = INDEX_CACHE.lock() {
            cache
                .by_partition
                .insert(account_partition.to_string(), DiskIndex::default());
            cache.dirty_partitions.remove(account_partition);
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                let _ = std::fs::remove_dir_all(dir);
            });
        } else {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Async lookup that offloads native disk I/O + SHA-256 verification to a blocking thread.
pub async fn get_cached_verified_blob_async(
    account_partition: &str,
    sha256: &str,
) -> Option<Vec<u8>> {
    let sha = sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&sha) {
        return None;
    }
    let key = format!("{account_partition}:{sha}");
    if let Some(bytes) = memory_get(&key, &sha) {
        return Some(bytes);
    }
    #[cfg(feature = "native")]
    {
        let part = account_partition.to_string();
        let sha_clone = sha.clone();
        if let Ok(Some(bytes)) =
            tokio::task::spawn_blocking(move || disk::get(&part, &sha_clone)).await
        {
            memory_put(key, "", bytes.clone());
            return Some(bytes);
        }
    }
    None
}

/// Async store that offloads native disk blob writes to a blocking thread.
pub async fn put_verified_blob_async(
    account_partition: &str,
    site_key: &str,
    sha256: &str,
    bytes: Vec<u8>,
    max_cache_bytes: u64,
) -> Result<(), String> {
    let sha = sha256.trim().to_ascii_lowercase();
    if !verify_bytes_sha256(&bytes, &sha) {
        return Err("SHA-256 verification failed".to_string());
    }
    #[cfg(feature = "native")]
    {
        let part = account_partition.to_string();
        let site = site_key.to_string();
        let sha_clone = sha.clone();
        let disk_bytes = bytes.clone();
        let _ = tokio::task::spawn_blocking(move || {
            disk::put(&part, &site, &sha_clone, &disk_bytes, max_cache_bytes);
        })
        .await;
    }
    #[cfg(not(feature = "native"))]
    let _ = max_cache_bytes;

    let key = format!("{account_partition}:{sha}");
    memory_put(key, site_key, bytes);
    Ok(())
}

/// Read a verified blob from memory (and disk on native) without hitting the network.
pub fn get_cached_verified_blob(account_partition: &str, sha256: &str) -> Option<Vec<u8>> {
    let sha = sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&sha) {
        return None;
    }
    let key = format!("{account_partition}:{sha}");
    if let Some(bytes) = memory_get(&key, &sha) {
        return Some(bytes);
    }
    #[cfg(feature = "native")]
    if let Some(bytes) = disk::get(account_partition, &sha) {
        memory_put(key, "", bytes.clone());
        return Some(bytes);
    }
    None
}

/// Fetch a blob for an nsite, verify its SHA-256 digest strictly, cache it, and
/// return the verified bytes.
///
/// Resolution order:
/// 1. Partitioned local cache (memory / disk)
/// 2. Local Blossom Cache daemon (`http://127.0.0.1:24242`) when available
/// 3. Manifest `server` hints
/// 4. Fallback Blossom servers (user's `kind 10063` list)
/// 5. Author's `kind 10063` servers (lazy lookup only if earlier servers missed)
pub async fn fetch_and_verify_blob(
    manifest: &NsiteManifest,
    sha256: &str,
    file_path: &str,
    fallback_servers: &[String],
    account_partition: &str,
    max_cache_bytes: u64,
) -> Result<Vec<u8>, String> {
    fetch_and_verify_blob_inner(
        manifest,
        sha256,
        file_path,
        fallback_servers,
        account_partition,
        max_cache_bytes,
        None,
    )
    .await
}

/// Time-bounded variant of [`fetch_and_verify_blob`] for WRY custom-protocol
/// requests, ensuring sequential server fallback + lazy kind-10063 lookup stay
/// strictly inside `total_budget` (below Android WRY's 10s `MAIN_PIPE_TIMEOUT`).
#[cfg(any(feature = "desktop", feature = "mobile_platform"))]
pub async fn fetch_and_verify_blob_bounded(
    manifest: &NsiteManifest,
    sha256: &str,
    file_path: &str,
    fallback_servers: &[String],
    account_partition: &str,
    max_cache_bytes: u64,
    total_budget: std::time::Duration,
) -> Result<Vec<u8>, String> {
    fetch_and_verify_blob_inner(
        manifest,
        sha256,
        file_path,
        fallback_servers,
        account_partition,
        max_cache_bytes,
        Some(total_budget),
    )
    .await
}

async fn fetch_and_verify_blob_inner(
    manifest: &NsiteManifest,
    sha256: &str,
    file_path: &str,
    fallback_servers: &[String],
    account_partition: &str,
    max_cache_bytes: u64,
    total_budget: Option<std::time::Duration>,
) -> Result<Vec<u8>, String> {
    let started = universal_time::Instant::now();
    let remaining_budget = || -> Option<std::time::Duration> {
        total_budget.map(|budget| budget.saturating_sub(started.elapsed()))
    };

    let sha = sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&sha) {
        return Err("Invalid blob SHA-256".to_string());
    }

    if let Some(cached) = get_cached_verified_blob_async(account_partition, &sha).await {
        return Ok(cached);
    }

    let ext = file_path
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()));

    let mut candidates = Vec::new();
    let mut seen = HashSet::new();

    // 1. Local Blossom Cache daemon when available
    let safe_manifest_servers: Vec<String> = manifest
        .servers
        .iter()
        .filter(|srv| crate::platform::http::validate_outbound_url(srv.trim(), true).is_ok())
        .cloned()
        .collect();
    if blossom_store::is_local_cache_available()
        && let Some(local_url) = blossom_store::build_local_cache_url(
            &sha,
            ext.as_deref(),
            &safe_manifest_servers,
            std::slice::from_ref(&manifest.pubkey),
        )
        && seen.insert(local_url.clone())
    {
        candidates.push(local_url);
    }

    // 2. Manifest `server` hints, then user's configured Blossom servers
    {
        let mut push_server = |srv: &str| {
            let base = srv.trim().trim_end_matches('/');
            if crate::platform::http::validate_outbound_url(base, true).is_err() {
                return;
            }
            if let Some(ref e) = ext {
                let with_ext = format!("{base}/{sha}.{e}");
                if seen.insert(with_ext.clone()) {
                    candidates.push(with_ext);
                }
            }
            let bare = format!("{base}/{sha}");
            if seen.insert(bare.clone()) {
                candidates.push(bare);
            }
        };

        for srv in &safe_manifest_servers {
            push_server(srv);
        }
        for srv in fallback_servers {
            push_server(srv);
        }
    }

    let http = crate::platform::http::http_client_cloned()?;
    let candidate_count = candidates.len();
    for (idx, url) in candidates.into_iter().enumerate() {
        let attempt_timeout = match remaining_budget() {
            Some(rem) if rem.is_zero() => {
                return Err("Timed out fetching nsite blob".to_string());
            }
            Some(rem) => {
                let cap = if idx + 1 < candidate_count {
                    rem.min(std::time::Duration::from_secs(3))
                } else {
                    rem
                };
                Some(cap)
            }
            None => None,
        };
        if let Ok(bytes) = fetch_single_verified(&http, &url, &sha, attempt_timeout).await {
            let _ = put_verified_blob_async(
                account_partition,
                &manifest.site_key(),
                &sha,
                bytes.clone(),
                max_cache_bytes,
            )
            .await;
            return Ok(bytes);
        }
    }

    // 3. Lazy author kind 10063 Blossom server lookup
    if let Ok(pk) = PublicKey::from_hex(&manifest.pubkey) {
        if remaining_budget().is_some_and(|rem| rem < std::time::Duration::from_millis(750)) {
            return Err("Timed out fetching nsite blob".to_string());
        }
        #[cfg(not(target_arch = "wasm32"))]
        let author_servers = match remaining_budget() {
            Some(rem) => {
                let lookup_cap = rem.min(std::time::Duration::from_secs(2));
                match tokio::time::timeout(
                    lookup_cap,
                    crate::stores::media::blossom_uri::fetch_author_servers(&pk),
                )
                .await
                {
                    Ok(servers) => servers,
                    Err(_) => return Err("Timed out looking up author Blossom servers".to_string()),
                }
            }
            None => crate::stores::media::blossom_uri::fetch_author_servers(&pk).await,
        };
        #[cfg(target_arch = "wasm32")]
        let author_servers = crate::stores::media::blossom_uri::fetch_author_servers(&pk).await;

        for srv in author_servers {
            let base = srv.as_str().trim_end_matches('/');
            if crate::platform::http::validate_outbound_url(base, true).is_err() {
                continue;
            }
            let urls: Vec<String> = match ext {
                Some(ref e) => vec![format!("{base}/{sha}.{e}"), format!("{base}/{sha}")],
                None => vec![format!("{base}/{sha}")],
            };
            for url in urls {
                if !seen.insert(url.clone()) {
                    continue;
                }
                let attempt_timeout = match remaining_budget() {
                    Some(rem) if rem.is_zero() => {
                        return Err("Timed out fetching nsite blob".to_string());
                    }
                    Some(rem) => Some(rem.min(std::time::Duration::from_secs(3))),
                    None => None,
                };
                if let Ok(bytes) = fetch_single_verified(&http, &url, &sha, attempt_timeout).await {
                    let _ = put_verified_blob_async(
                        account_partition,
                        &manifest.site_key(),
                        &sha,
                        bytes.clone(),
                        max_cache_bytes,
                    )
                    .await;
                    return Ok(bytes);
                }
            }
        }
    }

    Err(format!(
        "Blob {}… could not be verified from any Blossom server",
        &sha[..8]
    ))
}

async fn fetch_single_verified(
    http: &reqwest::Client,
    url: &str,
    expected_sha256: &str,
    custom_timeout: Option<std::time::Duration>,
) -> Result<Vec<u8>, String> {
    let allowed = crate::stores::media::blossom_uri::is_allowed_local_cache_url(url)
        || crate::platform::http::validate_outbound_url(url, true).is_ok();
    if !allowed {
        return Err("Blocked private or non-HTTPS Blossom URL".to_string());
    }
    let resp = match custom_timeout {
        Some(timeout) => {
            crate::platform::http::send_with_custom_timeout(
                http.get(url),
                timeout,
                "fetch nsite blob",
            )
            .await?
        }
        None => crate::platform::http::send_with_timeout(http.get(url), "fetch nsite blob").await?,
    };
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let bytes =
        crate::platform::http::read_response_bytes_bounded(resp, MAX_SINGLE_NSITE_BLOB_BYTES)
            .await?;
    if !verify_bytes_sha256(&bytes, expected_sha256) {
        return Err("SHA-256 mismatch".to_string());
    }
    Ok(bytes)
}

/// Current partitioned cache statistics for `/settings` and `/sites`.
pub fn cache_stats() -> NsiteCacheStats {
    #[cfg(feature = "native")]
    {
        disk::stats(&current_account_partition())
    }
    #[cfg(not(feature = "native"))]
    {
        let mut per_site: HashMap<String, u64> = HashMap::new();
        let mut total_bytes = 0u64;
        let mut blob_count = 0usize;
        if let Ok(guard) = MEMORY_BLOB_CACHE.lock() {
            blob_count = guard.lru.len();
            for (_, (bytes, sites)) in guard.lru.iter() {
                let sz = bytes.len() as u64;
                total_bytes = total_bytes.saturating_add(sz);
                for s in sites {
                    *per_site.entry(s.clone()).or_insert(0) += sz;
                }
            }
        }
        NsiteCacheStats {
            total_bytes,
            blob_count,
            site_count: per_site.len(),
            per_site_bytes: per_site,
        }
    }
}

/// Evict cached blobs belonging solely to `site_key`.
pub fn evict_site_cache(site_key: &str) {
    #[cfg(feature = "native")]
    disk::evict_site(&current_account_partition(), site_key);
    if let Ok(mut guard) = MEMORY_BLOB_CACHE.lock() {
        let keys: Vec<String> = guard
            .lru
            .iter()
            .filter(|(_, (_, sites))| sites.len() == 1 && sites.contains(site_key))
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            if let Some((evicted, _)) = guard.lru.pop(&k) {
                guard.total_bytes = guard.total_bytes.saturating_sub(evicted.len());
            }
        }
    }
}

/// Clear the entire nsite blob cache for the active account.
pub fn clear_site_blob_cache() {
    #[cfg(feature = "native")]
    disk::clear_all(&current_account_partition());
    clear_in_memory_blob_lru();
}
