//! Two-phase parallel Blossom media inventory sync:
//! - Phase 1: Concurrent cursor-paginated `GET /list/<pubkey>` (BUD-12) across
//!   all configured servers + live BUD-01 `OPTIONS` capability probing.
//! - Phase 2: Bounded concurrency (`8` in-flight) `HEAD /<sha256>` backfill via
//!   `head_blob_metadata` against servers that did not return `/list` (or to
//!   populate advisory BUD-01 `Sunset` expiration headers), updating each blob's
//!   per-server presence matrix in place.

use nostrblue_protocol::CompactSortExt;
use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use futures::stream::{self, StreamExt};
use nostr_blossom::prelude::*;
use nostr_sdk::prelude::{FromBech32, PublicKey, Url};
use serde::{Deserialize, Serialize};
use universal_time::Instant;

use super::auth::{active_blossom_signer, get_or_sign_multi_server_list_header};
use super::servers::{get_servers, mark_server_online_from_list, probe_all_servers};
use super::{get_url_origin, is_valid_sha256, MediaItem};
use crate::stores::auth_store;
use crate::stores::media::blossom_payment::{self, PaymentOperation};

const LIST_PAGE_SIZE: u32 = 500;
const LIST_TOTAL_CAP: usize = 5_000;
const HEAD_BACKFILL_CONCURRENCY: usize = 8;
const HEAD_BACKFILL_MAX_PROBES: usize = 160;
const HLS_HYDRATION_CONCURRENCY: usize = 4;
const HLS_MAX_PLAYLIST_BYTES: u64 = 512 * 1024;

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

    // Fire server reachability/capability probes concurrently alongside Pass 1 listing.
    let probe_fut = probe_all_servers();

    // Pass 1: try unauthenticated `GET /list/<pubkey>` across every server first.
    // Public servers (such as Khatru/Blossom relays) return 200 immediately with
    // zero signer prompts and zero browser CORS preflight overhead.
    let pass1_futs = servers.iter().cloned().map(|server| async move {
        let server_trimmed = server.trim_end_matches('/').to_string();
        let url = match Url::parse(&server_trimmed) {
            Ok(u) => u,
            Err(e) => return (server_trimmed, 0u32, Err(format!("Invalid server URL: {e}"))),
        };
        let start = Instant::now();
        let res = list_server_blobs_paginated(&url, &pubkey, None).await;
        let rtt_ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
        (server_trimmed, rtt_ms, res)
    });

    let (pass1_results, _health_results) =
        futures::future::join(futures::future::join_all(pass1_futs), probe_fut).await;

    if !auth_store::session_current(session_gen) {
        return Ok(vec![]);
    }

    let mut combined_results: Vec<(String, Result<Vec<nostr_blossom::bud02::BlobDescriptor>, String>)> =
        Vec::with_capacity(pass1_results.len());
    let mut auth_retry_servers: Vec<String> = Vec::new();
    let mut pass1_success = 0usize;

    for (server_url, rtt_ms, res) in pass1_results {
        match res {
            Ok(blobs) => {
                pass1_success += 1;
                mark_server_online_from_list(&server_url, rtt_ms);
                combined_results.push((server_url, Ok(blobs)));
            }
            Err(err) => {
                if should_retry_list_with_auth(&err) {
                    auth_retry_servers.push(server_url);
                } else {
                    combined_results.push((server_url, Err(err)));
                }
            }
        }
    }

    // Hydrate Pass-1 results immediately so public servers render even while
    // an external signer prompt is awaiting user approval for Pass-2 servers.
    if pass1_success > 0 && !auth_retry_servers.is_empty() {
        let (partial_items, _, _, _) =
            merge_list_results(&servers, combined_results.clone());
        *MEDIA_ITEMS.write() = partial_items;
        *LAST_FETCH_TIME.write() = crate::platform::timestamp::now_secs();
    }

    // Pass 2: sign at most ONE multi-server BUD-11 `list` header (cached per
    // session) and retry only the servers whose unauthenticated `/list` failed
    // with an auth or CORS-masked 400/401/403 error.
    if !auth_retry_servers.is_empty() {
        if active_blossom_signer().is_ok() {
            match get_or_sign_multi_server_list_header(&pubkey.to_hex(), &auth_retry_servers).await
            {
                Ok(pre_signed) => {
                    let pass2_futs = auth_retry_servers.into_iter().map(|server_url| {
                        let pre_signed = pre_signed.clone();
                        async move {
                            let url = match Url::parse(&server_url) {
                                Ok(u) => u,
                                Err(e) => {
                                    return (
                                        server_url,
                                        0u32,
                                        Err(format!("Invalid server URL: {e}")),
                                    );
                                }
                            };
                            let start = Instant::now();
                            let res =
                                list_server_blobs_paginated(&url, &pubkey, Some(pre_signed)).await;
                            let rtt_ms =
                                start.elapsed().as_millis().min(u32::MAX as u128) as u32;
                            (server_url, rtt_ms, res)
                        }
                    });
                    for (server_url, rtt_ms, res) in futures::future::join_all(pass2_futs).await {
                        if res.is_ok() {
                            mark_server_online_from_list(&server_url, rtt_ms);
                        }
                        combined_results.push((server_url, res));
                    }
                }
                Err(sign_err) => {
                    for server_url in auth_retry_servers {
                        combined_results.push((
                            server_url,
                            Err(format!("Authorization required to list blobs: {sign_err}")),
                        ));
                    }
                }
            }
        } else {
            for server_url in auth_retry_servers {
                combined_results.push((
                    server_url,
                    Err("Server requires Nostr signer authorization to list blobs".to_string()),
                ));
            }
        }
    }

    if !auth_store::session_current(session_gen) {
        return Ok(vec![]);
    }

    let (items, servers_without_list, success_count, last_error) =
        merge_list_results(&servers, combined_results);

    if success_count == 0 && !servers.is_empty() {
        return Err(format!(
            "Failed to fetch from all {} server(s). Last error: {}",
            servers.len(),
            last_error,
        ));
    }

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

        // Hydrate Blossom HLS `.m3u8` playlist segment hashes via SHA-256-verified
        // `BlossomClient::get_blob` (bounded concurrency 4, <= 512 KiB, non-402 path).
        let hls_targets: Vec<(String, String)> = items_snapshot
            .iter()
            .filter(|item| {
                item.is_hls_playlist()
                    && item.hls_segments.is_empty()
                    && item.size <= HLS_MAX_PLAYLIST_BYTES
            })
            .filter_map(|item| {
                let server = item
                    .presence
                    .iter()
                    .find_map(|p| {
                        matches!(p.state, BlobPresenceState::Present { .. })
                            .then(|| p.server.clone())
                    })
                    .or_else(|| {
                        Url::parse(&item.url).ok().map(|u| {
                            u.origin().ascii_serialization()
                        })
                    })?;
                Some((item.sha256.clone(), server))
            })
            .collect();
        if !hls_targets.is_empty() {
            let mut hydrated: HashMap<String, Vec<String>> = HashMap::new();
            let results: Vec<(String, Option<Vec<String>>)> = stream::iter(hls_targets)
                .map(|(sha_hex, server_url)| async move {
                    if let Some(cached) = super::references::get_cached_hls_segments(&sha_hex) {
                        return (sha_hex, Some(cached));
                    }
                    let Ok(sha) = sha_hex.parse::<bitcoin_hashes::sha256::Hash>() else {
                        return (sha_hex, None);
                    };
                    let Ok(url) = Url::parse(&server_url) else {
                        return (sha_hex, None);
                    };
                    let Ok(http) = crate::platform::http::http_client_cloned() else {
                        return (sha_hex, None);
                    };
                    let client = BlossomClient::with_client(url, http);
                    match client
                        .get_blob(sha, None, None, None::<&nostr::key::Keys>)
                        .await
                    {
                        Ok(bytes) if bytes.len() as u64 <= HLS_MAX_PLAYLIST_BYTES => {
                            let segs = super::references::cache_hls_segments_from_bytes(
                                &sha_hex, &bytes,
                            );
                            (sha_hex, Some(segs))
                        }
                        Ok(_) => (sha_hex, None),
                        Err(e) => {
                            log::debug!("HLS playlist hydration skipped for {sha_hex}: {e}");
                            (sha_hex, None)
                        }
                    }
                })
                .buffer_unordered(HLS_HYDRATION_CONCURRENCY)
                .collect()
                .await;
            if !auth_store::session_current(session_gen) {
                return;
            }
            for (sha_hex, segs_opt) in results {
                if let Some(segs) = segs_opt
                    && !segs.is_empty()
                {
                    hydrated.insert(sha_hex.to_ascii_lowercase(), segs);
                }
            }
            if !hydrated.is_empty() {
                MEDIA_ITEMS.with_mut(|list| {
                    for item in list.iter_mut() {
                        if let Some(segs) = hydrated.get(&item.sha256.to_ascii_lowercase()) {
                            item.hls_segments = segs.clone();
                        }
                    }
                });
            }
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

/// Determine whether an unauthenticated `/list` failure warrants retrying with
/// a signed BUD-11 `Authorization: Nostr ...` header.
fn should_retry_list_with_auth(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("400")
        || lower.contains("401")
        || lower.contains("403")
        || lower.contains("auth")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
    {
        return true;
    }
    // On Web WASM, servers such as `blossom.primal.net` omit
    // `Access-Control-Allow-Origin` on `400 missing auth event` responses, so
    // the browser surfaces them as opaque fetch/CORS errors ("error sending request").
    #[cfg(target_arch = "wasm32")]
    if lower.contains("error sending request") || lower.contains("failed to fetch") {
        return true;
    }
    false
}

fn merge_list_results(
    servers: &[String],
    list_results: Vec<(String, Result<Vec<nostr_blossom::bud02::BlobDescriptor>, String>)>,
) -> (Vec<MediaItem>, Vec<String>, usize, String) {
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
                    let Some(blob_url) =
                        crate::utils::validation::safe_external_href(blob.url.as_str())
                    else {
                        log::warn!(
                            "Skipping Blossom descriptor {} with unsafe or non-http(s) URL from {}",
                            sha256_hex,
                            server_url
                        );
                        continue;
                    };
                    if get_url_origin(&blob_url) != server_origin {
                        log::debug!(
                            "Blob {} served from CDN origin ({} vs {})",
                            sha256_hex,
                            blob_url,
                            server_url
                        );
                    }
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
                        let cached_hls_segments =
                            super::references::get_cached_hls_segments(&sha256_hex)
                                .unwrap_or_default();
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
                                hls_segments: cached_hls_segments,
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
    items.sort_compact_by_key(|b| std::cmp::Reverse(b.uploaded));

    (items, servers_without_list, success_count, last_error)
}

async fn list_server_blobs_paginated(
    server: &Url,
    pubkey: &PublicKey,
    pre_signed_auth: Option<reqwest::header::HeaderValue>,
) -> Result<Vec<nostr_blossom::bud02::BlobDescriptor>, String> {
    let http = crate::platform::http::http_client_cloned()?;
    let client = BlossomClient::with_client(server.clone(), http);
    let mut blobs: Vec<nostr_blossom::bud02::BlobDescriptor> = Vec::new();
    let mut cursor: Option<bitcoin_hashes::sha256::Hash> = None;
    let mut payment: Option<BlossomPaymentProof> = None;
    let origin = blossom_payment::canonical_origin(server);
    let pubkey_hex = pubkey.to_hex();

    let auth_options = pre_signed_auth.map(|header| BlossomAuthorizationOptions {
        pre_signed_auth: Some(header),
        ..Default::default()
    });

    loop {
        let cursor_key = cursor.map(|c| c.to_string());
        let outcome = match client
            .list_blobs_page_or_402(
                pubkey,
                BlossomListOptions {
                    cursor,
                    limit: Some(LIST_PAGE_SIZE),
                    ..Default::default()
                },
                auth_options.clone(),
                None::<&nostr::key::Keys>,
                payment.as_ref(),
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(e) => {
                // Never strand an unspent bearer Cashu proof if the paid page
                // request errors out before settlement.
                if let Some(unspent) = payment.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&unspent).await;
                }
                return Err(format!("Failed to list blobs: {e}"));
            }
        };

        let page = match outcome {
            BlossomTransferOutcome::Ok(page) => {
                // Consume the page's proof (never replay it on subsequent pages)
                // and clear the session pay-loop guard for this page key.
                if payment.take().is_some() {
                    blossom_payment::clear_answered_prompt(
                        &origin,
                        &pubkey_hex,
                        PaymentOperation::List,
                        cursor_key.as_deref(),
                    );
                }
                page
            }
            BlossomTransferOutcome::PaymentRequired(requests) => {
                if let Some(prev) = payment.take() {
                    blossom_payment::reclaim_unspent_cashu_proof(&prev).await;
                }
                let prompt = blossom_payment::PaymentPrompt {
                    server: origin.clone(),
                    sha256: pubkey_hex.clone(),
                    requests,
                    reason: Some("Server requires payment to list blobs".to_string()),
                    operation: PaymentOperation::List,
                    cursor: cursor_key.clone(),
                };
                if !blossom_payment::prompt_for_payment(prompt) {
                    return Err("Payment required to list blobs (refused)".to_string());
                }
                let Some(proof) = blossom_payment::wait_for_proof(
                    &origin,
                    &pubkey_hex,
                    PaymentOperation::List,
                    cursor_key.as_deref(),
                )
                .await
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
