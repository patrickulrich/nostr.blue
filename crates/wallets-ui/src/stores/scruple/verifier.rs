//! Mode-2 Observer Subtree Verifier for Nostr Scruple Tips (`kind:9322`).
//!
//! Independently verifies note commitments (`cm`) from third-party `kind:9322` tips on
//! feeds and notifications WITHOUT joining untrusted federations into the user's wallet:
//! 1. Validates untrusted gateway URLs via strict RFC 3986 + SSRF + DNS checks.
//! 2. Fetches & caches verified `FederationInfo` (`compute_federation_id`, `3M > 2N`, mainnet).
//! 3. Batches queued Mode-1-valid notes by `(fed_id, tree_id, bucket_index)` so each
//!    1,024-leaf subtree bucket is fetched ONCE over an isolated connection (`privacy_get`).
//! 4. Verifies `>= M` ML-DSA-65 guardian signatures over `/v1/merkle/root/{tree_id}` and
//!    reconstructs `merkle_leaf_hash(cm)` -> upper siblings -> attested `anchor_root`.
//! 5. Persists verified commitments in a bounded per-pubkey LRU (`<= 2,048` entries) and
//!    bumps `VERIFIED_TIP_COMMITMENTS_VERSION` so feed/notification totals update reactively.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostr::event::Event;
use nostrblue_protocol::scruple_tips::{parse_tip_event, ScrupleTipConfig};
use nostrblue_scruple::ecash::attest::{
    verify_and_extract_subtree_path, verify_federation_info, verify_merkle_root_response,
};
use nostrblue_scruple::ecash::{validate_untrusted_gateway_url, GatewayUrlPolicy};
use nostrblue_scruple::traits::ScrupleTransport;
use nostrblue_scruple::{FederationInfo, MerkleRootResponse, MerkleSubtreeResponse, Network};

use super::signals::{is_tip_commitment_verified, record_verified_tip_commitments};
use super::transport::{verify_untrusted_gateway_dns, PlatformScrupleTransport};
use crate::stores::auth_store;

const SUBTREE_BUCKET_SIZE: u32 = 1024;
const MAX_OBSERVER_FEDS: usize = 64;
const MAX_OBSERVER_SUBTREES: usize = 64;
const MAX_PERSISTED_VERIFIED_CMS: usize = 2_048;
const NEGATIVE_COOLDOWN_SECS: u64 = 120;
const DEBOUNCE_WINDOW_MS: u32 = 150;

/// Reactive version counter bumped whenever Mode-2 subtree verification confirms new
/// `kind:9322` Scruple tip commitments (registered in `account_reset::CLEARED_AT_LOGOUT`).
pub static VERIFIED_TIP_COMMITMENTS_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct QueuedTipNote {
    fed_id: [u8; 32],
    fed_id_hex: String,
    gateway_url: String,
    tree_id: u32,
    leaf_index: u32,
    cm: [u8; 32],
}

#[derive(Default)]
struct ObserverState {
    fed_cache: HashMap<String, FederationInfo>,
    fed_order: VecDeque<String>,
    subtree_cache: HashMap<(String, u32, u32), (MerkleRootResponse, MerkleSubtreeResponse)>,
    subtree_order: VecDeque<(String, u32, u32)>,
    /// Failed federation/bucket cooldown (`key -> failed_at_secs`).
    failed_until: HashMap<String, u64>,
    /// Pending notes awaiting debounced Mode-2 verification.
    pending_queue: Vec<QueuedTipNote>,
    /// Deduplication set for commitments currently queued or in flight.
    in_flight_cms: HashSet<[u8; 32]>,
    worker_scheduled: bool,
    /// Bounded LRU of persisted verified commitment hex strings for active account.
    persisted_order: VecDeque<String>,
}

static OBSERVER_STATE: LazyLock<Mutex<ObserverState>> =
    LazyLock::new(|| Mutex::new(ObserverState::default()));

fn persisted_storage_key(pubkey: &str) -> String {
    format!(
        "nostr_blue_scruple_verified_cms_{}",
        pubkey.trim().to_ascii_lowercase()
    )
}

/// Hydrate previously verified Mode-2 tip commitments for the active account from local storage.
pub fn load_persisted_verified_commitments(pubkey: &str) {
    let list: Vec<String> =
        crate::platform::storage::get(&persisted_storage_key(pubkey)).unwrap_or_default();
    if list.is_empty() {
        return;
    }
    let mut decoded = Vec::with_capacity(list.len());
    let mut order = VecDeque::with_capacity(list.len().min(MAX_PERSISTED_VERIFIED_CMS));
    for hex_str in list.into_iter().take(MAX_PERSISTED_VERIFIED_CMS) {
        if let Ok(bytes) = hex::decode(&hex_str)
            && let Ok(arr) = <[u8; 32]>::try_from(bytes)
        {
            decoded.push(arr);
            order.push_back(hex_str);
        }
    }
    if !decoded.is_empty() {
        record_verified_tip_commitments(&decoded);
        let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.persisted_order = order;
    }
}

/// Clear all observer verifier caches and reset reactive version signal on logout.
pub fn clear_observer_verifier_caches() {
    let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    *st = ObserverState::default();
    *VERIFIED_TIP_COMMITMENTS_VERSION.write() = 0;
}

/// Enqueue Mode-1-valid `kind:9322` Scruple Tip events for batched Mode-2 federation
/// Merkle subtree verification. Non-blocking; returns immediately and updates
/// `VERIFIED_TIP_COMMITMENTS_VERSION` when verified commitments arrive.
pub fn enqueue_mode2_tip_verification(events: &[(Event, ScrupleTipConfig)]) {
    if events.is_empty() {
        return;
    }
    let now_secs = crate::platform::timestamp::now_secs();
    let mut should_spawn = false;

    {
        let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        for (ev, cfg) in events {
            let Ok(parsed) = parse_tip_event(ev) else {
                continue;
            };
            if parsed.recipient_pubkey != cfg.nostr_pubkey || !cfg.accepts_federation(&parsed.fed_id)
            {
                continue;
            }
            let Some(gateway_url) = cfg
                .gateway_for_federation(&parsed.fed_id)
                .map(str::to_string)
                .or(parsed.gateway_url)
            else {
                continue;
            };

            for note in &parsed.token.notes {
                let Some(p2pk) = &note.p2pk_lock else {
                    continue;
                };
                if p2pk.locktime > 0 || !cfg.accepts_receiver_pk(&p2pk.receiver_pk_hex()) {
                    continue;
                }
                let Ok(cm) = note.commitment(&parsed.token.fed_id) else {
                    continue;
                };
                if is_tip_commitment_verified(&cm) || st.in_flight_cms.contains(&cm) {
                    continue;
                }
                let bucket_index = note.leaf_index / SUBTREE_BUCKET_SIZE;
                let fail_key = format!("{}:{}:{bucket_index}", parsed.fed_id, note.tree_id);
                if st
                    .failed_until
                    .get(&fail_key)
                    .is_some_and(|&until| now_secs < until)
                    || st
                        .failed_until
                        .get(&parsed.fed_id)
                        .is_some_and(|&until| now_secs < until)
                {
                    continue;
                }
                st.in_flight_cms.insert(cm);
                st.pending_queue.push(QueuedTipNote {
                    fed_id: parsed.token.fed_id,
                    fed_id_hex: parsed.fed_id.clone(),
                    gateway_url: gateway_url.clone(),
                    tree_id: note.tree_id,
                    leaf_index: note.leaf_index,
                    cm,
                });
            }
        }
        if !st.pending_queue.is_empty() && !st.worker_scheduled {
            st.worker_scheduled = true;
            should_spawn = true;
        }
    }

    if should_spawn {
        let session_gen = auth_store::session_generation();
        crate::platform::spawn::spawn_forever_catch_unwind(
            "scruple_mode2_observer_verifier",
            async move {
                run_mode2_verification_loop(session_gen).await;
            },
        );
    }
}

async fn run_mode2_verification_loop(session_gen: u64) {
    loop {
        crate::platform::timer::sleep_ms(DEBOUNCE_WINDOW_MS).await;
        if !auth_store::session_current(session_gen) {
            let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.worker_scheduled = false;
            st.pending_queue.clear();
            st.in_flight_cms.clear();
            return;
        }

        let batch: Vec<QueuedTipNote> = {
            let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if st.pending_queue.is_empty() {
                st.worker_scheduled = false;
                return;
            }
            std::mem::take(&mut st.pending_queue)
        };

        // Group queued notes by (fed_id_hex, gateway_url, tree_id, bucket_index) so each
        // 1,024-leaf bucket is fetched at most once.
        let mut by_bucket: BTreeMap<(String, String, u32, u32), Vec<QueuedTipNote>> =
            BTreeMap::new();
        for item in batch {
            let bucket = item.leaf_index / SUBTREE_BUCKET_SIZE;
            by_bucket
                .entry((item.fed_id_hex.clone(), item.gateway_url.clone(), item.tree_id, bucket))
                .or_default()
                .push(item);
        }

        let mut newly_verified: Vec<[u8; 32]> = Vec::new();
        let transport = PlatformScrupleTransport;
        let allow_onion = crate::platform::http::is_proxy_active();

        for ((fed_hex, raw_gateway, tree_id, bucket_index), notes) in by_bucket {
            if !auth_store::session_current(session_gen) {
                break;
            }
            let expected_fed_id = notes[0].fed_id;
            let now_secs = crate::platform::timestamp::now_secs();

            // 1. Resolve & validate `FederationInfo` (from cache or SSRF-checked `/v1/info`).
            let cached_info = {
                OBSERVER_STATE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .fed_cache
                    .get(&fed_hex)
                    .cloned()
            };

            let (info, verified_urls) = match cached_info {
                Some(info) => {
                    // SECURITY (`P0-8`): NEVER use untrusted `raw_gateway` from a `kind:9322`
                    // event when `FederationInfo` is already cached; ALWAYS fetch strictly from
                    // the cached federation's verified canonical guardian URLs.
                    let urls = resolve_cached_federation_gateway_urls(&info, allow_onion);
                    if urls.is_empty() {
                        mark_notes_done(&notes);
                        continue;
                    }
                    (info, urls)
                }
                None => {
                    let canon = match validate_untrusted_gateway_url(
                        &raw_gateway,
                        GatewayUrlPolicy::strict_mainnet(allow_onion),
                    ) {
                        Ok(u) => u,
                        Err(_) => {
                            record_failure(&fed_hex, now_secs, &notes);
                            continue;
                        }
                    };
                    if verify_untrusted_gateway_dns(&canon).await.is_err() {
                        record_failure(&fed_hex, now_secs, &notes);
                        continue;
                    }
                    let info_url = build_observer_request_url(&fed_hex, &canon, "/v1/info");
                    let Ok(resp) = transport.privacy_get(&info_url).await else {
                        record_failure(&fed_hex, now_secs, &notes);
                        continue;
                    };
                    if !(200..300).contains(&resp.status) {
                        record_failure(&fed_hex, now_secs, &notes);
                        continue;
                    }
                    let Ok(info) = serde_json::from_slice::<FederationInfo>(&resp.body) else {
                        record_failure(&fed_hex, now_secs, &notes);
                        continue;
                    };
                    if info.network != Network::Mainnet
                        || info.federation_id != expected_fed_id
                        || verify_federation_info(&info).is_err()
                    {
                        record_failure(&fed_hex, now_secs, &notes);
                        continue;
                    }
                    let verified_urls = resolve_cached_federation_gateway_urls(&info, allow_onion);
                    let urls_to_use = if verified_urls.is_empty() {
                        vec![canon]
                    } else {
                        verified_urls
                    };
                    {
                        let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
                        if st.fed_cache.len() >= MAX_OBSERVER_FEDS
                            && !st.fed_cache.contains_key(&fed_hex)
                            && let Some(evict) = st.fed_order.pop_front()
                        {
                            st.fed_cache.remove(&evict);
                        }
                        st.fed_cache.insert(fed_hex.clone(), info.clone());
                        st.fed_order.push_back(fed_hex.clone());
                    }
                    (info, urls_to_use)
                }
            };

            // 2. Fetch or reuse cached `(MerkleRootResponse, MerkleSubtreeResponse)` for this bucket.
            let cache_key = (fed_hex.clone(), tree_id, bucket_index);
            let cached_pair = {
                OBSERVER_STATE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .subtree_cache
                    .get(&cache_key)
                    .cloned()
            };

            let used_cached_bucket = cached_pair.is_some();
            let pair_opt = match cached_pair {
                Some(p) => Some(p),
                None => fetch_verified_bucket_failover(
                    &transport,
                    &fed_hex,
                    &verified_urls,
                    &info,
                    tree_id,
                    bucket_index,
                )
                .await
                .inspect(|(root, sub)| {
                    let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
                    if st.subtree_cache.len() >= MAX_OBSERVER_SUBTREES
                        && !st.subtree_cache.contains_key(&cache_key)
                        && let Some(evict) = st.subtree_order.pop_front()
                    {
                        st.subtree_cache.remove(&evict);
                    }
                    st.subtree_cache
                        .insert(cache_key.clone(), (root.clone(), sub.clone()));
                    st.subtree_order.push_back(cache_key.clone());
                }),
            };

            let Some((root_resp, subtree_resp)) = pair_opt else {
                let fail_key = format!("{fed_hex}:{tree_id}:{bucket_index}");
                record_failure(&fail_key, now_secs, &notes);
                continue;
            };

            // 3. Verify every queued note in this bucket against the attested Merkle root.
            let mut bucket_had_miss = false;
            for n in &notes {
                if verify_and_extract_subtree_path(
                    &info,
                    &subtree_resp,
                    &root_resp,
                    n.leaf_index,
                    &n.cm,
                    None,
                    None,
                )
                .is_ok()
                {
                    newly_verified.push(n.cm);
                } else {
                    bucket_had_miss = true;
                }
            }

            // If we used a cached bucket and a newer note missed, refresh the bucket once.
            if bucket_had_miss
                && used_cached_bucket
                && let Some((fresh_root, fresh_sub)) = fetch_verified_bucket_failover(
                    &transport,
                    &fed_hex,
                    &verified_urls,
                    &info,
                    tree_id,
                    bucket_index,
                )
                .await
            {
                {
                    let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
                    st.subtree_cache
                        .insert(cache_key.clone(), (fresh_root.clone(), fresh_sub.clone()));
                }
                for n in &notes {
                    if !newly_verified.contains(&n.cm)
                        && verify_and_extract_subtree_path(
                            &info,
                            &fresh_sub,
                            &fresh_root,
                            n.leaf_index,
                            &n.cm,
                            None,
                            None,
                        )
                        .is_ok()
                    {
                        newly_verified.push(n.cm);
                    }
                }
            }
            mark_notes_done(&notes);
        }

        if !newly_verified.is_empty() && auth_store::session_current(session_gen) {
            record_verified_tip_commitments(&newly_verified);
            persist_verified_commitments(&newly_verified);
            let next = VERIFIED_TIP_COMMITMENTS_VERSION.peek().wrapping_add(1);
            *VERIFIED_TIP_COMMITMENTS_VERSION.write() = next;
        }
    }
}

/// Extract and validate canonical guardian gateway URLs strictly from verified `FederationInfo`
/// (never from untrusted `kind:9322` `raw_gateway` tags).
pub(crate) fn resolve_cached_federation_gateway_urls(
    info: &FederationInfo,
    allow_onion: bool,
) -> Vec<String> {
    let raw_urls: Vec<&str> = info.custody.guardians.iter().map(|g| g.url.as_str()).collect();
    resolve_canonical_guardian_urls(&raw_urls, allow_onion)
}

fn resolve_canonical_guardian_urls(raw_urls: &[&str], allow_onion: bool) -> Vec<String> {
    let policy = GatewayUrlPolicy::strict_mainnet(allow_onion);
    let mut urls = Vec::new();
    for raw in raw_urls {
        if let Ok(canon) = validate_untrusted_gateway_url(raw, policy)
            && !urls.contains(&canon)
        {
            urls.push(canon);
        }
    }
    urls
}

/// Resolve effective Web WASM CORS proxy (`fed.cors_proxy_url.or(prefs.default_cors_proxy_url)`)
/// strictly on `wasm32`; native Desktop and Android ALWAYS connect directly (or via Tor).
fn build_observer_request_url(fed_hex: &str, canonical_base: &str, path: &str) -> String {
    let target = format!("{}{}", canonical_base.trim_end_matches('/'), path);
    #[cfg(target_arch = "wasm32")]
    {
        use super::signals::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
        let prefs = SCRUPLE_WALLET.resolve().prefs().peek().clone();
        let proxy = prefs
            .cors_proxies
            .get(&fed_hex.trim().to_ascii_lowercase())
            .cloned()
            .or(prefs.default_cors_proxy_url);
        if let Some(p) = proxy {
            let clean = p.trim().trim_end_matches('/');
            if !clean.is_empty() {
                return format!("{clean}/{target}");
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = fed_hex;
    target
}

async fn fetch_verified_bucket_failover(
    transport: &PlatformScrupleTransport,
    fed_hex: &str,
    verified_urls: &[String],
    info: &FederationInfo,
    tree_id: u32,
    bucket_index: u32,
) -> Option<(MerkleRootResponse, MerkleSubtreeResponse)> {
    for base in verified_urls {
        if let Some(pair) =
            fetch_verified_bucket(transport, fed_hex, base, info, tree_id, bucket_index).await
        {
            return Some(pair);
        }
    }
    None
}

async fn fetch_verified_bucket(
    transport: &PlatformScrupleTransport,
    fed_hex: &str,
    canonical_url: &str,
    info: &FederationInfo,
    tree_id: u32,
    bucket_index: u32,
) -> Option<(MerkleRootResponse, MerkleSubtreeResponse)> {
    let sub_url = build_observer_request_url(
        fed_hex,
        canonical_url,
        &format!("/v1/merkle/subtree/{tree_id}/{bucket_index}"),
    );
    let root_url = build_observer_request_url(
        fed_hex,
        canonical_url,
        &format!("/v1/merkle/root/{tree_id}"),
    );

    let sub_resp = transport.privacy_get(&sub_url).await.ok()?;
    if !(200..300).contains(&sub_resp.status) {
        return None;
    }
    let subtree: MerkleSubtreeResponse = serde_json::from_slice(&sub_resp.body).ok()?;

    let root_resp = transport.privacy_get(&root_url).await.ok()?;
    if !(200..300).contains(&root_resp.status) {
        return None;
    }
    let root: MerkleRootResponse = serde_json::from_slice(&root_resp.body).ok()?;
    verify_merkle_root_response(info, &root, None, None).ok()?;
    if subtree.anchor_root != root.anchor_root {
        // Epoch rolled over between subtree and root fetch; re-fetch subtree once.
        let sub_resp2 = transport.privacy_get(&sub_url).await.ok()?;
        if !(200..300).contains(&sub_resp2.status) {
            return None;
        }
        let subtree2: MerkleSubtreeResponse = serde_json::from_slice(&sub_resp2.body).ok()?;
        if subtree2.anchor_root != root.anchor_root {
            return None;
        }
        return Some((root, subtree2));
    }
    Some((root, subtree))
}

fn mark_notes_done(notes: &[QueuedTipNote]) {
    let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    for n in notes {
        st.in_flight_cms.remove(&n.cm);
    }
}

fn record_failure(fail_key: &str, now_secs: u64, notes: &[QueuedTipNote]) {
    let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.failed_until.len() >= 256 {
        st.failed_until.retain(|_, until| *until > now_secs);
    }
    st.failed_until
        .insert(fail_key.to_string(), now_secs.saturating_add(NEGATIVE_COOLDOWN_SECS));
    for n in notes {
        st.in_flight_cms.remove(&n.cm);
    }
}

fn persist_verified_commitments(cms: &[[u8; 32]]) {
    let Some(pk) = auth_store::get_pubkey() else {
        return;
    };
    let snapshot: Vec<String> = {
        let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        for cm in cms {
            let h = hex::encode(cm);
            if !st.persisted_order.iter().any(|existing| existing == &h) {
                st.persisted_order.push_back(h);
                while st.persisted_order.len() > MAX_PERSISTED_VERIFIED_CMS {
                    st.persisted_order.pop_front();
                }
            }
        }
        st.persisted_order.iter().cloned().collect()
    };
    let _ = crate::platform::storage::set(&persisted_storage_key(&pk), &snapshot);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifier_cached_fed_never_uses_untrusted_raw_gateway() {
        let urls = resolve_canonical_guardian_urls(
            &[
                "https://honest.mint.example:443/",
                "https://127.0.0.1/internal",
                "http://10.0.0.5/ssrf",
            ],
            false,
        );
        assert_eq!(urls, vec!["https://honest.mint.example".to_string()]);
        assert!(!urls.iter().any(|u| u.contains("127.0.0.1") || u.contains("10.0.0.5")));
    }
}
