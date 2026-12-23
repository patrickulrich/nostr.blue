//! Two-phase parallel Blossom media inventory sync:
//! - Phase 1: Concurrent cursor-paginated `GET /list/<pubkey>` (BUD-12) across
//!   all configured servers + live BUD-01 `OPTIONS` capability probing.
//! - Phase 2: Bounded concurrency (`8` in-flight) `HEAD /<sha256>` backfill via
//!   `head_blob_metadata` against servers that did not return `/list` (or to
//!   populate advisory BUD-01 `Sunset` expiration headers), updating each blob's
//!   per-server presence matrix in place.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use dioxus::prelude::*;
use futures::stream::{self, StreamExt};
use nostr_blossom::prelude::*;
use nostr_sdk::prelude::{FromBech32, PublicKey, Url};
use serde::{Deserialize, Serialize};

use super::auth::{active_blossom_signer, expiration_after_secs};
use super::servers::{get_servers, probe_all_servers};
use super::{get_url_origin, is_valid_sha256, MediaItem};
use crate::stores::auth_store;
use crate::stores::media::blossom_payment::{self, PaymentOperation};

const LIST_PAGE_SIZE: u32 = 500;
const LIST_TOTAL_CAP: usize = 5_000;
const HEAD_BACKFILL_CONCURRENCY: usize = 8;
const HEAD_BACKFILL_MAX_PROBES: usize = 160;

/// Per-server replication status for one blob.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlobPresenceState {
    Present {
        /// Advisory RFC 8594 `Sunset` HTTP-date header, if advertised by server.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sunset: Option<String>,
    },
    Missing,
    Pending,
    Failed(String),
}

/// Presence record for one `(blob, server)` pair.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerPresence {
    pub server: String,
    pub state: BlobPresenceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Global signal for deduplicated media items fetched across servers.
pub static MEDIA_ITEMS: GlobalSignal<Vec<MediaItem>> = Signal::global(Vec::new);
/// Global signal for media loading state.
pub static MEDIA_LOADING: GlobalSignal<bool> = Signal::global(|| false);
/// Global signal for media error state.
pub static MEDIA_ERROR: GlobalSignal<Option<String>> = Signal::global(|| None);
/// Last time files were fetched (Unix epoch seconds).
pub static LAST_FETCH_TIME: GlobalSignal<u64> = Signal::global(|| 0);

/// Fetch list of files from all configured Blossom servers (Phase 1 parallel
/// `/list` + Phase 2 bounded `HEAD` backfill & `Sunset` discovery).
pub async fn list_files() -> Result<Vec<MediaItem>, String> {
    *MEDIA_LOADING.write() = true;
    *MEDIA_ERROR.write() = None;
    let result = list_files_inner().await;
    *MEDIA_LOADING.write() = false;
    if let Err(ref e) = result {
        *MEDIA_ERROR.write() = Some(e.clone());
    }
    result
}

async fn list_files_inner() -> Result<Vec<MediaItem>, String> {
    let session_gen = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::from_bech32(&pubkey_str)
        .or_else(|_| PublicKey::from_hex(&pubkey_str))
        .map_err(|e| format!("Invalid pubkey: {e}"))?;
    let servers = get_servers();
    if servers.is_empty() {
        return Ok(vec![]);
    }

    // Fire server capability/health probes concurrently alongside listing.
    let probe_fut = probe_all_servers();

    let adapter = Arc::new(active_blossom_signer()?);
    let auth_options = BlossomAuthorizationOptions {
        content: Some("List files via nostr.blue".to_string()),
        expiration: Some(expiration_after_secs(600)),
        ..Default::default()
    };

    // Phase 1: parallel cursor-paginated `/list/<pubkey>` across all servers.
    let list_futs = servers.iter().cloned().map(|server| {
        let adapter = Arc::clone(&adapter);
        let auth_options = auth_options.clone();
        async move {
            let server_trimmed = server.trim_end_matches('/').to_string();
            let url = match Url::parse(&server_trimmed) {
                Ok(u) => u,
                Err(e) => return (server_trimmed, Err(format!("Invalid server URL: {e}"))),
            };
            let res = list_server_blobs_paginated(&url, &pubkey, adapter.as_ref(), &auth_options)
                .await;
            (server_trimmed, res)
        }
    });

    let (list_results, _health_results) =
        futures::future::join(futures::future::join_all(list_futs), probe_fut).await;

    if !auth_store::session_current(session_gen) {
        return Ok(vec![]);
    }

    let mut all_items: HashMap<String, MediaItem> = HashMap::new();
    let mut presence_by_hash: HashMap<String, HashMap<String, ServerPresence>> = HashMap::new();
    let mut servers_without_list: Vec<String> = Vec::new();
    let mut success_count = 0usize;
    let mut last_error = String::new();

    for (server_url, res) in list_results {
        let server_origin = get_url_origin(&server_url);
        match res {
            Ok(blobs) => {
                success_count += 1;
                for blob in blobs {
                    let sha256_hex = blob.sha256.to_string().to_ascii_lowercase();
                    if !is_valid_sha256(&sha256_hex) {
                        continue;
                    }
                    if get_url_origin(blob.url.as_str()) != server_origin {
                        log::debug!(
                            "Blob {} served from CDN origin ({} vs {})",
                            sha256_hex,
                            blob.url,
                            server_url
                        );
                    }
                    let blob_url = blob.url.to_string();
                    let nip94_tags: Vec<Vec<String>> = blob
                        .nip94
                        .unwrap_or_default()
                        .into_iter()
                        .map(|t| t.as_slice().iter().map(|v| v.to_string()).collect())
                        .collect();

                    presence_by_hash
                        .entry(sha256_hex.clone())
                        .or_default()
                        .insert(
                            server_url.clone(),
                            ServerPresence {
                                server: server_url.clone(),
                                state: BlobPresenceState::Present { sunset: None },
                                url: Some(blob_url.clone()),
                            },
                        );

                    if let Some(existing) = all_items.get_mut(&sha256_hex) {
                        if existing.url != blob_url && !existing.mirrors.contains(&blob_url) {
                            existing.mirrors.push(blob_url);
                        }
                        if existing.nip94.is_empty() && !nip94_tags.is_empty() {
                            existing.nip94 = nip94_tags;
                        }
                        if existing.magnet.is_none() {
                            existing.magnet = blob.magnet;
                        }
                        if existing.infohash.is_none() {
                            existing.infohash = blob.infohash;
                        }
                        if existing.ipfs.is_none() {
                            existing.ipfs = blob.ipfs;
                        }
                    } else {
                        all_items.insert(
                            sha256_hex.clone(),
                            MediaItem {
                                sha256: sha256_hex,
                                mime_type: if blob.mime_type.is_empty() {
                                    "application/octet-stream".to_string()
                                } else {
                                    blob.mime_type
                                },
                                url: blob_url,
                                size: blob.size,
                                uploaded: blob.uploaded.as_secs(),
                                mirrors: Vec::new(),
                                presence: Vec::new(),
                                nip94: nip94_tags,
                                magnet: blob.magnet,
                                infohash: blob.infohash,
                                ipfs: blob.ipfs,
                                is_encrypted: false,
                                hls_segments: Vec::new(),
                            },
                        );
                    }
                }
            }
            Err(e) => {
                log::warn!("BUD-12 /list failed on {}: {}", server_url, e);
                servers_without_list.push(server_url);
                last_error = e;
            }
        }
    }

    if success_count == 0 && !servers.is_empty() {
        return Err(format!(
            "Failed to fetch from all {} server(s). Last error: {}",
            servers.len(),
            last_error,
        ));
    }

    // Build initial ordered presence matrix for every item across all servers.
    let normalized_servers: Vec<String> = servers
        .iter()
        .map(|s| s.trim_end_matches('/').to_string())
        .collect();
    let mut items: Vec<MediaItem> = all_items
        .into_values()
        .map(|mut item| {
            let map = presence_by_hash.remove(&item.sha256).unwrap_or_default();
            item.presence = normalized_servers
                .iter()
                .map(|srv| {
                    map.get(srv).cloned().unwrap_or_else(|| ServerPresence {
                        server: srv.clone(),
                        state: BlobPresenceState::Missing,
                        url: None,
                    })
                })
                .collect();
            item
        })
        .collect();
    items.sort_by_key(|b| std::cmp::Reverse(b.uploaded));

    // Hydrate initial Phase-1 results immediately so UI renders fast.
    *MEDIA_ITEMS.write() = items.clone();
    *LAST_FETCH_TIME.write() = crate::platform::timestamp::now_secs();

    // Refresh DB reference scan + encrypted blob flags concurrently in background.
    let items_snapshot = items.clone();
    crate::platform::spawn::spawn_forever_catch_unwind("blossom_phase2_backfill", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        // Scan local DB references + encrypted markers.
        let (refs, encrypted_hashes) = super::references::scan_all_referenced_hashes().await;
        if !auth_store::session_current(session_gen) {
            return;
        }
        *super::references::REFERENCED_BLOBS.write() = refs;
        if !encrypted_hashes.is_empty() {
            MEDIA_ITEMS.with_mut(|list| {
                for item in list.iter_mut() {
                    if encrypted_hashes.contains(&item.sha256.to_ascii_lowercase()) {
                        item.is_encrypted = true;
                    }
                }
            });
        }

        // Phase 2: capped HEAD /<sha256> probes for servers without `/list` AND
        // Sunset header detection on the newest blobs.
        let mut head_targets: Vec<(String, String)> = Vec::new();
        for item in &items_snapshot {
            for srv in &servers_without_list {
                if head_targets.len() >= HEAD_BACKFILL_MAX_PROBES {
                    break;
                }
                head_targets.push((item.sha256.clone(), srv.clone()));
            }
        }
        // Also probe the newest 24 blobs on their primary server to detect
        // advisory BUD-01 `Sunset` headers without saturating connections.
        for item in items_snapshot.iter().take(24) {
            if head_targets.len() >= HEAD_BACKFILL_MAX_PROBES {
                break;
            }
            if let Some(first_present) = item
                .presence
                .iter()
                .find(|p| matches!(p.state, BlobPresenceState::Present { .. }))
            {
                let pair = (item.sha256.clone(), first_present.server.clone());
                if !head_targets.contains(&pair) {
                    head_targets.push(pair);
                }
            }
        }

        if head_targets.is_empty() {
            return;
        }
        let Ok(http) = crate::platform::http::http_client_cloned() else {
            return;
        };

        let probe_results: Vec<(String, String, Option<BlobHeadInfo>)> = stream::iter(head_targets)
            .map(|(sha_hex, server_url)| {
                let http = http.clone();
                async move {
                    let Ok(url) = Url::parse(&server_url) else {
                        return (sha_hex, server_url, None);
                    };
                    let Ok(sha) = sha_hex.parse::<bitcoin_hashes::sha256::Hash>() else {
                        return (sha_hex, server_url, None);
                    };
                    let client = BlossomClient::with_client(url, http);
                    let info = client
                        .head_blob_metadata(sha, None, None::<&nostr::key::Keys>)
                        .await
                        .ok();
                    (sha_hex, server_url, info)
                }
            })
            .buffer_unordered(HEAD_BACKFILL_CONCURRENCY)
            .collect()
            .await;

        if !auth_store::session_current(session_gen) {
            return;
        }

        MEDIA_ITEMS.with_mut(|list| {
            for (sha_hex, server_url, info_opt) in probe_results {
                let Some(info) = info_opt else {
                    continue;
                };
                if let Some(item) = list.iter_mut().find(|i| i.sha256 == sha_hex)
                    && info.exists
                {
                    let candidate_url = format!("{server_url}/{sha_hex}");
                    if item.url != candidate_url && !item.mirrors.contains(&candidate_url) {
                        // Only append if this server isn't already represented.
                        let srv_origin = get_url_origin(&server_url);
                        let already = get_url_origin(&item.url) == srv_origin
                            || item
                                .mirrors
                                .iter()
                                .any(|m| get_url_origin(m) == srv_origin);
                        if !already {
                            item.mirrors.push(candidate_url.clone());
                        }
                    }
                    if let Some(p) = item
                        .presence
                        .iter_mut()
                        .find(|p| p.server.eq_ignore_ascii_case(&server_url))
                    {
                        p.state = BlobPresenceState::Present {
                            sunset: info.sunset.clone(),
                        };
                        if p.url.is_none() {
                            p.url = Some(candidate_url);
                        }
                    }
                }
            }
        });
    });

    Ok(items)
}

/// Update one `(sha256, server)` presence entry in place without re-fetching
/// the full inventory.
pub(crate) fn set_presence_in_place(
    sha256: &str,
    server_url: &str,
    state: BlobPresenceState,
    blob_url: Option<String>,
) {
    let trimmed = server_url.trim_end_matches('/');
    MEDIA_ITEMS.with_mut(|items| {
        if let Some(item) = items
            .iter_mut()
            .find(|i| i.sha256.eq_ignore_ascii_case(sha256))
        {
            if let Some(ref new_url) = blob_url
                && matches!(state, BlobPresenceState::Present { .. })
                && item.url != *new_url
                && !item.mirrors.contains(new_url)
            {
                item.mirrors.push(new_url.clone());
            }
            if matches!(state, BlobPresenceState::Missing) {
                let srv_origin = get_url_origin(trimmed);
                item.mirrors.retain(|m| get_url_origin(m) != srv_origin);
            }
            if let Some(entry) = item
                .presence
                .iter_mut()
                .find(|p| p.server.eq_ignore_ascii_case(trimmed))
            {
                entry.state = state;
                if blob_url.is_some() {
                    entry.url = blob_url;
                }
            } else {
                item.presence.push(ServerPresence {
                    server: trimmed.to_string(),
                    state,
                    url: blob_url,
                });
            }
        }
    });
}

async fn list_server_blobs_paginated<T>(
    server: &Url,
    pubkey: &PublicKey,
    signer: &T,
    auth_options: &BlossomAuthorizationOptions,
) -> Result<Vec<nostr_blossom::bud02::BlobDescriptor>, String>
where
    T: nostr::key::AsyncGetPublicKey + nostr::event::AsyncSignEvent,
{
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(server.clone(), http);
    let mut blobs: Vec<nostr_blossom::bud02::BlobDescriptor> = Vec::new();
    let mut cursor: Option<bitcoin_hashes::sha256::Hash> = None;
    let mut payment: Option<BlossomPaymentProof> = None;

    loop {
        let outcome = client
            .list_blobs_page_or_402(
                pubkey,
                BlossomListOptions {
                    cursor,
                    limit: Some(LIST_PAGE_SIZE),
                    ..Default::default()
                },
                Some(auth_options.clone()),
                Some(signer),
                payment.as_ref(),
            )
            .await
            .map_err(|e| format!("Failed to list blobs: {e}"))?;

        let page = match outcome {
            BlossomTransferOutcome::Ok(page) => page,
            BlossomTransferOutcome::PaymentRequired(requests) => {
                if let Some(prev) = payment.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&prev).await;
                }
                let origin = format!(
                    "{}://{}",
                    server.scheme(),
                    server.host_str().unwrap_or_default()
                );
                let prompt = blossom_payment::PaymentPrompt {
                    server: origin.clone(),
                    sha256: pubkey.to_hex(),
                    requests,
                    reason: Some("Server requires payment to list blobs".to_string()),
                    operation: PaymentOperation::List,
                };
                if !blossom_payment::prompt_for_payment(prompt) {
                    return Err("Payment required to list blobs (refused)".to_string());
                }
                let Some(proof) = blossom_payment::wait_for_proof(&origin, &pubkey.to_hex()).await
                else {
                    return Err("Payment required — listing cancelled".to_string());
                };
                payment = Some(proof);
                continue;
            }
        };

        let page_len = page.len();
        for blob in page {
            if blobs.len() >= LIST_TOTAL_CAP {
                break;
            }
            if cursor.is_some_and(|c| c == blob.sha256) {
                continue;
            }
            blobs.push(blob);
        }
        if blobs.len() >= LIST_TOTAL_CAP || page_len < LIST_PAGE_SIZE as usize {
            break;
        }
        let Some(next) = blobs.last().map(|last| last.sha256) else {
            break;
        };
        if cursor == Some(next) {
            break;
        }
        cursor = Some(next);
    }
    Ok(blobs)
}

/// Check if a media item is fully mirrored (exists on all configured servers).
pub fn is_fully_mirrored(item: &MediaItem) -> bool {
    let servers = get_servers();
    if servers.len() <= 1 {
        return true;
    }
    if !item.presence.is_empty() {
        return servers.iter().all(|srv| {
            let trimmed = srv.trim_end_matches('/');
            item.presence.iter().any(|p| {
                p.server.eq_ignore_ascii_case(trimmed)
                    && matches!(p.state, BlobPresenceState::Present { .. })
            })
        });
    }
    let mut file_origins: HashSet<(String, String, Option<u16>)> = HashSet::new();
    if let Some(origin) = get_url_origin(&item.url) {
        file_origins.insert(origin);
    }
    for mirror in &item.mirrors {
        if let Some(origin) = get_url_origin(mirror) {
            file_origins.insert(origin);
        }
    }
    let configured_origins: HashSet<(String, String, Option<u16>)> =
        servers.iter().filter_map(|s| get_url_origin(s)).collect();
    !configured_origins.is_empty() && configured_origins.is_subset(&file_origins)
}
