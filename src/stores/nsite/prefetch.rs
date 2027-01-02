//! Bounded offline site prefetcher & verified favicon resolver for Fast Pass
//! and Sidebar pinned site orbs.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use dioxus::prelude::*;
use futures::stream::{self, StreamExt};
use nostrblue_protocol::nsite::{content_type_for_site_path, NsiteManifest};
use serde::{Deserialize, Serialize};

use super::blob_cache::{
    current_account_partition, fetch_and_verify_blob, get_cached_verified_blob,
};
use super::manifests::register_active_site_manifest;
use super::pinned::NSITE_PREFS;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::media::blossom_store;

const PREFETCH_CONCURRENCY: usize = 6;
const MAX_PREFETCH_FILES: usize = 128;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SiteCacheStatus {
    #[default]
    NotCached,
    Caching {
        done: usize,
        total: usize,
    },
    Cached {
        files: usize,
        bytes: u64,
    },
    Error(String),
}

/// Per-site offline prefetch progress/status keyed by `site_key`.
pub static SITE_CACHE_STATUS: GlobalEntityStore<String, SiteCacheStatus> =
    Global::new(|| EntityMap::new(128));

/// Per-site verified favicon `data:` URL cache keyed by `site_key` (or `icon_sha256`).
pub static SITE_ICON_CACHE: GlobalEntityStore<String, String> =
    Global::new(|| EntityMap::new(128));

pub fn get_site_cache_status(site_key: &str) -> SiteCacheStatus {
    if dioxus::core::Runtime::try_current().is_none() {
        return SiteCacheStatus::NotCached;
    }
    SITE_CACHE_STATUS
        .resolve()
        .get_tracked(site_key)
        .unwrap_or_default()
}

pub fn get_site_icon_data_url(site_key: &str) -> Option<String> {
    dioxus::core::Runtime::try_current()?;
    SITE_ICON_CACHE.resolve().get_tracked(site_key)
}

/// Fetch and verify a site's conventional icon (`favicon.svg`, `favicon.png`,
/// `icon.png`, etc.) and store a small `data:` URL in `SITE_ICON_CACHE`.
pub async fn prefetch_site_icon(manifest: &NsiteManifest) -> Option<String> {
    let site_key = manifest.site_key();
    if let Some(existing) = SITE_ICON_CACHE.resolve().peek_entry(&site_key) {
        return Some(existing);
    }
    let (icon_path, icon_sha) = manifest.icon_blob()?;
    let partition = current_account_partition();
    let max_bytes = NSITE_PREFS.peek().max_cache_bytes();
    let fallback = blossom_store::get_servers();

    let bytes = fetch_and_verify_blob(
        manifest,
        icon_sha,
        icon_path,
        &fallback,
        &partition,
        max_bytes,
    )
    .await
    .ok()?;
    // Guard against huge unoptimized icon files bloating DOM data URLs.
    if bytes.len() > 256 * 1024 {
        return None;
    }
    let mime = content_type_for_site_path(icon_path);
    // Reject SVG data URLs with embedded scripts; sanitize by using plain base64 img src
    // (`<img src="data:image/svg+xml;base64,...">` never executes script in browsers).
    let data_url = format!("data:{mime};base64,{}", BASE64.encode(&bytes));
    SITE_ICON_CACHE
        .resolve()
        .insert_entry(site_key, data_url.clone());
    Some(data_url)
}

/// Prefetch up to `MAX_PREFETCH_FILES` assets of `manifest` into the partitioned
/// verified blob cache (and push them into the Web SW cache when on `web`).
pub async fn prefetch_site_for_offline(manifest: &NsiteManifest) -> Result<(usize, u64), String> {
    register_active_site_manifest(manifest.clone());
    let site_key = manifest.site_key();
    let partition = current_account_partition();
    let max_bytes = NSITE_PREFS.peek().max_cache_bytes();
    let fallback = blossom_store::get_servers();

    let entries: Vec<(String, String)> = manifest
        .paths
        .iter()
        .take(MAX_PREFETCH_FILES)
        .cloned()
        .collect();
    let total = entries.len();
    if total == 0 {
        return Err("Site manifest contains no files".to_string());
    }

    SITE_CACHE_STATUS.resolve().insert_entry(
        site_key.clone(),
        SiteCacheStatus::Caching { done: 0, total },
    );

    let done_counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let bytes_counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    let results: Vec<Result<usize, String>> = stream::iter(entries)
        .map(|(path, sha)| {
            let manifest = manifest.clone();
            let fallback = fallback.clone();
            let partition = partition.clone();
            let site_key = site_key.clone();
            let done_counter = done_counter.clone();
            let bytes_counter = bytes_counter.clone();
            async move {
                let bytes = match get_cached_verified_blob(&partition, &sha) {
                    Some(b) => b,
                    None => {
                        fetch_and_verify_blob(
                            &manifest,
                            &sha,
                            &path,
                            &fallback,
                            &partition,
                            max_bytes,
                        )
                        .await?
                    }
                };
                let len = bytes.len();
                #[cfg(feature = "web")]
                {
                    let ct = content_type_for_site_path(&path);
                    let _ = crate::services::nsite::web_bridge::cache_site_file_in_sw(
                        &site_key, &path, &bytes, ct,
                    )
                    .await;
                }
                let done = done_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                bytes_counter.fetch_add(len as u64, std::sync::atomic::Ordering::SeqCst);
                SITE_CACHE_STATUS.resolve().insert_entry(
                    site_key,
                    SiteCacheStatus::Caching { done, total },
                );
                Ok(len)
            }
        })
        .buffer_unordered(PREFETCH_CONCURRENCY)
        .collect()
        .await;

    let ok_files = results.iter().filter(|r| r.is_ok()).count();
    let total_bytes = bytes_counter.load(std::sync::atomic::Ordering::SeqCst);

    if ok_files == 0 {
        let err = "Could not download any site files from Blossom servers".to_string();
        SITE_CACHE_STATUS
            .resolve()
            .insert_entry(site_key, SiteCacheStatus::Error(err.clone()));
        return Err(err);
    }

    SITE_CACHE_STATUS.resolve().insert_entry(
        site_key,
        SiteCacheStatus::Cached {
            files: ok_files,
            bytes: total_bytes,
        },
    );

    // Also resolve favicon into icon cache.
    let _ = prefetch_site_icon(manifest).await;
    Ok((ok_files, total_bytes))
}
