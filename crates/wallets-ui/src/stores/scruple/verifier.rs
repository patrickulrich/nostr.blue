//! Mode-2 Observer Subtree Verifier for Nostr Scruple Tips (`kind:9322`).
//!
//! Independently verifies note commitments (`cm`) from third-party `kind:9322` tips on
//! feeds and notifications WITHOUT joining untrusted federations into the user's wallet.
//! Delegates ML-DSA-65 guardian quorum and 1,024-leaf subtree verification to
//! `engine_client::call_scruple_engine(ScrupleWorkerRequest::VerifyObserverTipBatch)` so
//! Web WASM keeps `fips204` completely inside the lazy `/scruple-worker.js` sidecar.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostr::event::Event;
use nostrblue_protocol::scruple_tips::{parse_tip_event, ScrupleTipConfig};
use nostrblue_protocol::scruple_types::{
    ObserverTipVerifyItem, ScrupleWorkerOutcome, ScrupleWorkerRequest, ScrupleWorkerResponse,
};

use super::engine_client::call_scruple_engine;
use super::signals::{
    is_tip_commitment_verified, record_verified_tip_commitments, ScrupleWalletStoreStoreExt,
    SCRUPLE_WALLET,
};
use crate::stores::auth_store;

const SUBTREE_BUCKET_SIZE: u32 = 1024;
const MAX_PERSISTED_VERIFIED_CMS: usize = 2_048;
const NEGATIVE_COOLDOWN_SECS: u64 = 120;
const DEBOUNCE_WINDOW_MS: u32 = 150;

/// Reactive version counter bumped whenever Mode-2 subtree verification confirms new
/// `kind:9322` Scruple tip commitments (registered in `account_reset::CLEARED_AT_LOGOUT`).
pub static VERIFIED_TIP_COMMITMENTS_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct QueuedTipNote {
    fed_id_hex: String,
    gateway_url: String,
    tree_id: u32,
    leaf_index: u32,
    cm: [u8; 32],
}

#[derive(Default)]
struct ObserverState {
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
            // Logout's own `clear_observer_verifier_caches()` clears the outgoing session's
            // queue; never wipe a newer session's queued commitments or `worker_scheduled`.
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

        let items: Vec<ObserverTipVerifyItem> = batch
            .iter()
            .map(|n| ObserverTipVerifyItem {
                fed_id_hex: n.fed_id_hex.clone(),
                gateway_url: n.gateway_url.clone(),
                tree_id: n.tree_id,
                leaf_index: n.leaf_index,
                cm_hex: hex::encode(n.cm),
            })
            .collect();

        let prefs = SCRUPLE_WALLET.resolve().prefs().peek().clone();
        let allow_onion = crate::platform::http::is_proxy_active();
        let outcome = call_scruple_engine(ScrupleWorkerRequest::VerifyObserverTipBatch {
            items,
            allow_onion_http: allow_onion,
            default_cors_proxy_url: prefs.default_cors_proxy_url,
            cors_proxies: prefs.cors_proxies,
        })
        .await;

        if !auth_store::session_current(session_gen) {
            return;
        }

        let now_secs = crate::platform::timestamp::now_secs();
        let mut newly_verified: Vec<[u8; 32]> = Vec::new();
        if let ScrupleWorkerOutcome::Ok {
            response:
                ScrupleWorkerResponse::ObserverTipVerifyResult {
                    verified_cms_hex,
                    failed_keys,
                },
        } = outcome
        {
            for cm_hex in verified_cms_hex {
                if let Ok(bytes) = hex::decode(&cm_hex)
                    && let Ok(cm) = <[u8; 32]>::try_from(bytes)
                {
                    newly_verified.push(cm);
                }
            }
            if !failed_keys.is_empty() {
                let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
                if st.failed_until.len() >= 256 {
                    st.failed_until.retain(|_, until| *until > now_secs);
                }
                for key in failed_keys {
                    st.failed_until
                        .insert(key, now_secs.saturating_add(NEGATIVE_COOLDOWN_SECS));
                }
            }
        }

        {
            let mut st = OBSERVER_STATE.lock().unwrap_or_else(|e| e.into_inner());
            for n in &batch {
                st.in_flight_cms.remove(&n.cm);
            }
        }

        if !newly_verified.is_empty() && auth_store::session_current(session_gen) {
            record_verified_tip_commitments(&newly_verified);
            persist_verified_commitments(&newly_verified);
            let next = VERIFIED_TIP_COMMITMENTS_VERSION.peek().wrapping_add(1);
            *VERIFIED_TIP_COMMITMENTS_VERSION.write() = next;
        }
    }
}

fn persist_verified_commitments(cms: &[[u8; 32]]) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let Some(pk) = auth_store::AUTH_STATE.peek().pubkey.clone() else {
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
    use nostrblue_protocol::scruple_types::{validate_untrusted_gateway_url, GatewayUrlPolicy};

    #[test]
    fn verifier_cached_fed_never_uses_untrusted_raw_gateway() {
        let policy = GatewayUrlPolicy::strict_mainnet(false);
        let urls: Vec<String> = [
            "https://honest.mint.example:443/",
            "https://127.0.0.1/internal",
            "http://10.0.0.5/ssrf",
        ]
        .iter()
        .filter_map(|raw| validate_untrusted_gateway_url(raw, policy).ok())
        .collect();
        assert_eq!(urls, vec!["https://honest.mint.example".to_string()]);
        assert!(!urls.iter().any(|u| u.contains("127.0.0.1") || u.contains("10.0.0.5")));
    }
}
