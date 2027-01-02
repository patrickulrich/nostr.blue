//! Real-time `scruple-electrum` JSON-RPC 2.0 WebSocket push client (`wss://.../ws`).
//!
//! Hardened against `scruple-electrum` rate limits, chain reorgs, and read-loop stalls (`P1-2`):
//! - Calls `server.features` on connect, pins Mainnet `genesis_hash`, and respects `max_batch_size` / `max_subscriptions`
//! - Batches subscriptions as JSON-RPC arrays of `<= min(max_batch_size, 98)` spaced 2s apart (>98)
//! - Prioritizes UTXO-bearing addresses + latest gap-20 receive/change frontier
//! - Correlates initial RPC `id -> addr_hash` responses to prime `addr_status_cache`
//! - Tracks `last_tip: Option<(u64, String)>` so equal-height and rollback reorgs trigger sync
//! - Exposes `subscribe_address_if_live(addr_hash)` for dynamic subscriptions when HD indices advance
//! - Offloads `sync_incremental` onto a coalescing background worker off the WS read loop!

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostrblue_protocol::scruple_types::{
    expected_genesis_hash, Network, ScrupleWorkerOutcome, ScrupleWorkerRequest,
    ScrupleWorkerResponse,
};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::engine_client::call_scruple_engine;
use super::init::{
    apply_snapshot_to_signals, build_active_recovery_inputs,
    record_blocked_mint_failures_from_recovery,
};
use super::operation_gate::try_acquire_operation;
use super::signals::{
    ElectrumTransportMode, ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use crate::stores::auth_store;

const DEFAULT_MAX_WS_SUBSCRIBED_ADDRESSES: usize = 100;
const WS_MAX_BATCH_LEN: usize = 98;
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
const WS_INTER_BATCH_DELAY_MS: u32 = 2_000;
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
const WS_PING_INTERVAL_MS: u32 = 30_000;
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
const WS_SYNC_DEBOUNCE_MS: u32 = 1_200;

static WS_GENERATION: AtomicU64 = AtomicU64::new(0);
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
static NEXT_RPC_ID: AtomicU64 = AtomicU64::new(1);

type WsGenToken = (u64, u64);
type TaggedWsCmdTx = (WsGenToken, mpsc::UnboundedSender<String>);

/// Outbound dynamic `blockchain.address.subscribe` sender tagged with its owning
/// `(session_gen, ws_gen)` token so exiting stale sessions can never wipe a newer session's sender.
static LIVE_WS_CMD_TX: LazyLock<Mutex<Option<TaggedWsCmdTx>>> =
    LazyLock::new(|| Mutex::new(None));

/// Returns `true` strictly when a generation-tagged global slot currently belongs to `expected`.
fn should_clear_tagged_slot(stored: Option<WsGenToken>, expected: WsGenToken) -> bool {
    stored == Some(expected)
}

/// Dynamically subscribe a newly allocated L1 address hash on the live WS connection (if active).
pub fn subscribe_address_if_live(addr_hash_hex: String) {
    let norm = addr_hash_hex.trim().to_ascii_lowercase();
    if norm.len() != 64 {
        return;
    }
    if let Ok(guard) = LIVE_WS_CMD_TX.lock()
        && let Some(((s_gen, w_gen), ref tx)) = *guard
        && is_generation_live(s_gen, w_gen)
    {
        let _ = tx.send(norm);
    }
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn install_live_cmd_tx_if_live(
    session_gen: u64,
    ws_gen: u64,
    tx: mpsc::UnboundedSender<String>,
) -> bool {
    if let Ok(mut guard) = LIVE_WS_CMD_TX.lock() {
        if !is_generation_live(session_gen, ws_gen) {
            return false;
        }
        *guard = Some(((session_gen, ws_gen), tx));
        true
    } else {
        false
    }
}

fn clear_live_cmd_tx_for_gen(session_gen: u64, ws_gen: u64) {
    if let Ok(mut guard) = LIVE_WS_CMD_TX.lock()
        && should_clear_tagged_slot(guard.as_ref().map(|(tok, _)| *tok), (session_gen, ws_gen))
    {
        *guard = None;
    }
}

fn clear_all_live_cmd_tx() {
    if let Ok(mut guard) = LIVE_WS_CMD_TX.lock() {
        *guard = None;
    }
}

/// Update `electrum_transport_mode` strictly if `(session_gen, ws_gen)` is still the live session.
fn set_transport_mode_if_live(
    session_gen: u64,
    ws_gen: u64,
    mode: ElectrumTransportMode,
) -> bool {
    if !is_generation_live(session_gen, ws_gen) {
        return false;
    }
    if dioxus::core::Runtime::try_current().is_some() {
        SCRUPLE_WALLET
            .resolve()
            .electrum_transport_mode()
            .set(mode);
    }
    true
}

/// Convert an HTTP(S) `scruple-electrum` endpoint URL to its canonical WebSocket `/ws` URL.
pub fn electrum_http_to_ws_url(http_url: &str) -> Option<String> {
    let trimmed = http_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else {
        return None;
    };
    if ws_base.ends_with("/ws") {
        Some(ws_base)
    } else {
        Some(format!("{ws_base}/ws"))
    }
}

/// Stop any active Electrum WebSocket push connection and release resources (called on logout).
pub fn stop_electrum_ws() {
    WS_GENERATION.fetch_add(1, Ordering::SeqCst);
    clear_all_live_cmd_tx();
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    web_ws::close_active_socket_unconditional();
    if dioxus::core::Runtime::try_current().is_some() {
        SCRUPLE_WALLET
            .resolve()
            .electrum_transport_mode()
            .set(ElectrumTransportMode::HttpPolling);
    }
}

/// Session termination outcome used by the reconnect supervisor so terminal
/// network/genesis pinning mismatches break out of the reconnect loop permanently (`P2-24`).
#[cfg_attr(
    not(any(feature = "native", target_arch = "wasm32")),
    allow(dead_code)
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WsSessionOutcome {
    /// Connected and verified `server.features` before disconnecting (transient; reset backoff).
    DisconnectedCleanly,
    /// Failed before establishing a verified session (transient; exponential backoff).
    ConnectFailed,
    /// Server failed Mainnet `network` / `genesis_hash` pinning (terminal; do not reconnect).
    TerminalGenesisMismatch,
}

/// Start (or restart) the real-time Electrum WebSocket push task for the active session.
pub fn start_electrum_ws() {
    let session_gen = auth_store::session_generation();
    let ws_gen = WS_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    clear_all_live_cmd_tx();
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    web_ws::close_active_socket_unconditional();

    crate::platform::spawn::spawn_forever_catch_unwind("scruple_electrum_ws", async move {
        let mut backoff_ms: u32 = 2_000;
        loop {
            if !is_generation_live(session_gen, ws_gen) {
                break;
            }
            if *SCRUPLE_WALLET.resolve().status().peek() != ScrupleWalletStatus::Ready {
                crate::platform::timer::sleep_ms(2_000).await;
                continue;
            }

            let http_url = SCRUPLE_WALLET.resolve().prefs().peek().electrum_url.clone();
            let Some(ws_url) = electrum_http_to_ws_url(&http_url) else {
                set_transport_mode_if_live(
                    session_gen,
                    ws_gen,
                    ElectrumTransportMode::HttpPolling,
                );
                crate::platform::timer::sleep_ms(30_000).await;
                continue;
            };

            let addr_hashes = collect_prioritized_addr_hashes(DEFAULT_MAX_WS_SUBSCRIBED_ADDRESSES).await;
            if !is_generation_live(session_gen, ws_gen) {
                break;
            }
            let outcome = run_ws_session(&ws_url, &addr_hashes, session_gen, ws_gen).await;
            clear_live_cmd_tx_for_gen(session_gen, ws_gen);
            if !is_generation_live(session_gen, ws_gen) {
                break;
            }
            match outcome {
                WsSessionOutcome::TerminalGenesisMismatch => {
                    log::error!(
                        "Scruple Electrum WS permanently disabled for incompatible endpoint {ws_url} (network/genesis pinning failed); change Electrum URL to reconnect"
                    );
                    set_transport_mode_if_live(
                        session_gen,
                        ws_gen,
                        ElectrumTransportMode::Offline,
                    );
                    break;
                }
                WsSessionOutcome::DisconnectedCleanly => {
                    backoff_ms = 2_000;
                }
                WsSessionOutcome::ConnectFailed => {
                    backoff_ms = (backoff_ms.saturating_mul(2)).min(60_000);
                }
            }
            crate::platform::timer::sleep_ms(backoff_ms).await;
        }
    });
}

fn is_generation_live(session_gen: u64, ws_gen: u64) -> bool {
    auth_store::session_current(session_gen) && WS_GENERATION.load(Ordering::SeqCst) == ws_gen
}

async fn collect_prioritized_addr_hashes(limit: usize) -> Vec<String> {
    match call_scruple_engine(ScrupleWorkerRequest::PrioritizedWsAddrHashes { limit }).await {
        ScrupleWorkerOutcome::Ok {
            response: ScrupleWorkerResponse::StringList { values },
        } => values,
        _ => Vec::new(),
    }
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn build_features_payload() -> (u64, String) {
    let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "server.features",
        "params": []
    })
    .to_string();
    (id, payload)
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn build_single_addr_subscribe_payload(addr_hash: &str) -> (u64, String) {
    let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "blockchain.address.subscribe",
        "params": [addr_hash]
    })
    .to_string();
    (id, payload)
}

/// Build JSON-RPC batch array payloads of `<= min(max_batch_size, 98)` frames so connect never
/// trips `scruple-electrum`'s `rate_limit_burst = 100` disconnect threshold (`P1-2`).
/// Populates `pending_addr_sub_ids` with `rpc_id -> addr_hash` to prime `addr_status_cache`.
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn build_subscribe_batches(
    addr_hashes: &[String],
    max_batch_size: usize,
    pending_addr_sub_ids: &mut HashMap<u64, String>,
) -> Vec<String> {
    let chunk_cap = max_batch_size.clamp(1, WS_MAX_BATCH_LEN);
    let mut requests: Vec<Value> = Vec::with_capacity(addr_hashes.len() + 2);
    requests.push(json!({
        "jsonrpc": "2.0",
        "id": NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed),
        "method": "blockchain.headers.subscribe",
        "params": []
    }));
    requests.push(json!({
        "jsonrpc": "2.0",
        "id": NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed),
        "method": "blockchain.dsproof.subscribe",
        "params": []
    }));
    for h in addr_hashes {
        let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
        let norm = h.to_ascii_lowercase();
        pending_addr_sub_ids.insert(id, norm.clone());
        requests.push(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "blockchain.address.subscribe",
            "params": [norm]
        }));
    }
    requests
        .chunks(chunk_cap)
        .map(|chunk| Value::Array(chunk.to_vec()).to_string())
        .collect()
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn build_ping_payload() -> String {
    json!({
        "jsonrpc": "2.0",
        "id": NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed),
        "method": "server.ping",
        "params": []
    })
    .to_string()
}

/// Session-scoped WebSocket protocol state (reorg-aware tip tracking + RPC response correlation).
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
#[derive(Default)]
struct WsSessionState {
    features_rpc_id: Option<u64>,
    pending_addr_sub_ids: HashMap<u64, String>,
    addr_status_cache: HashMap<String, Option<String>>,
    /// Tracks `(height, hash)` so equal-height reorgs and height rollbacks trigger sync (`P1-2`).
    last_tip: Option<(u64, String)>,
    max_batch_size: usize,
    max_subscriptions: usize,
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
impl WsSessionState {
    fn new(features_rpc_id: u64) -> Self {
        Self {
            features_rpc_id: Some(features_rpc_id),
            pending_addr_sub_ids: HashMap::new(),
            addr_status_cache: HashMap::new(),
            last_tip: None,
            max_batch_size: WS_MAX_BATCH_LEN,
            max_subscriptions: DEFAULT_MAX_WS_SUBSCRIBED_ADDRESSES,
        }
    }
}

/// Action returned by parsing one incoming JSON-RPC object or batch response array.
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
#[derive(Debug, PartialEq, Eq)]
enum WsPushAction {
    FeaturesVerified {
        max_batch_size: usize,
        max_subscriptions: usize,
    },
    AbortGenesisMismatch(String),
    HeaderTip {
        height: u64,
        hash: String,
    },
    AddressChanged(String),
    TriggerDsProofSync,
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn handle_ws_message(text: &str, state: &mut WsSessionState) -> Vec<WsPushAction> {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let mut actions = Vec::new();
    match val {
        Value::Array(items) => {
            for item in items {
                handle_single_rpc_value(&item, state, &mut actions);
            }
        }
        other => handle_single_rpc_value(&other, state, &mut actions),
    }
    actions
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn handle_single_rpc_value(val: &Value, state: &mut WsSessionState, out: &mut Vec<WsPushAction>) {
    // 1. JSON-RPC response frame (`id` + `result`, no `method`).
    if val.get("method").is_none() {
        let Some(id) = val.get("id").and_then(Value::as_u64) else {
            return;
        };
        if state.features_rpc_id == Some(id) {
            state.features_rpc_id = None;
            let Some(res) = val.get("result").filter(|v| v.is_object()) else {
                out.push(WsPushAction::AbortGenesisMismatch(
                    "Electrum WS server.features returned error or non-object result".into(),
                ));
                return;
            };
            let Some(net) = res
                .get("network")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                out.push(WsPushAction::AbortGenesisMismatch(
                    "Electrum WS server.features missing required network field".into(),
                ));
                return;
            };
            if !net.eq_ignore_ascii_case("mainnet") && !net.eq_ignore_ascii_case("main") {
                out.push(WsPushAction::AbortGenesisMismatch(format!(
                    "Electrum WS server network '{net}' != mainnet"
                )));
                return;
            }
            let expected_gen = hex::encode(expected_genesis_hash(Network::Mainnet));
            let Some(srv_gen) = res
                .get("genesis_hash")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                out.push(WsPushAction::AbortGenesisMismatch(
                    "Electrum WS server.features missing required genesis_hash".into(),
                ));
                return;
            };
            if !srv_gen.eq_ignore_ascii_case(&expected_gen) {
                out.push(WsPushAction::AbortGenesisMismatch(format!(
                    "Electrum WS genesis_hash {srv_gen} != expected {expected_gen}"
                )));
                return;
            }
            let max_batch = res
                .get("max_batch_size")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, WS_MAX_BATCH_LEN))
                .unwrap_or(WS_MAX_BATCH_LEN);
            let max_subs = res
                .get("max_subscriptions")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(10, 500))
                .unwrap_or(DEFAULT_MAX_WS_SUBSCRIBED_ADDRESSES);
            state.max_batch_size = max_batch;
            state.max_subscriptions = max_subs;
            out.push(WsPushAction::FeaturesVerified {
                max_batch_size: max_batch,
                max_subscriptions: max_subs,
            });
            return;
        }
        // Correlate initial `blockchain.address.subscribe` responses to prime `addr_status_cache`!
        if let Some(addr_hash) = state.pending_addr_sub_ids.remove(&id) {
            let initial_status = val
                .get("result")
                .and_then(Value::as_str)
                .map(str::to_string);
            state.addr_status_cache.insert(addr_hash, initial_status);
        }
        return;
    }

    // 2. JSON-RPC push notification frame (`method` + `params`).
    let Some(method) = val.get("method").and_then(Value::as_str) else {
        return;
    };
    let params = val.get("params");
    match method {
        "blockchain.headers.subscribe" => {
            let hdr_obj = params
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_object)
                .or_else(|| params.and_then(Value::as_object));
            if let Some(obj) = hdr_obj
                && let Some(height) = obj.get("height").and_then(Value::as_u64)
            {
                let hash = obj
                    .get("hash")
                    .or_else(|| obj.get("tip_hash"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let next_tip = (height, hash.clone());
                if state.last_tip.as_ref() != Some(&next_tip) {
                    state.last_tip = Some(next_tip);
                    out.push(WsPushAction::HeaderTip { height, hash });
                }
            }
        }
        "blockchain.address.subscribe" => {
            let Some(arr) = params.and_then(Value::as_array) else {
                return;
            };
            let Some(addr_hash) = arr.first().and_then(Value::as_str) else {
                return;
            };
            let new_status = arr.get(1).and_then(Value::as_str).map(str::to_string);
            let key = addr_hash.to_ascii_lowercase();
            let changed = match state.addr_status_cache.get(&key) {
                Some(prev) => prev != &new_status,
                None => true,
            };
            state.addr_status_cache.insert(key.clone(), new_status);
            if changed {
                out.push(WsPushAction::AddressChanged(key));
            }
        }
        "blockchain.dsproof.subscribe" => {
            out.push(WsPushAction::TriggerDsProofSync);
        }
        _ => {}
    }
}

/// Coalesced sync request sent from the WS read loop to the off-loop sync worker (`P1-2`).
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
enum WorkerSyncMsg {
    HeaderTip(u64),
    AddressChanged(String),
    DsProofAlert,
}

/// Spawn a session-scoped coalescing sync worker OFF the WS read loop so full L1/mint syncs
/// never stall WebSocket ping/pong or drop incoming frames.
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn spawn_ws_sync_worker(session_gen: u64, ws_gen: u64) -> mpsc::UnboundedSender<WorkerSyncMsg> {
    let (tx, mut rx) = mpsc::unbounded_channel::<WorkerSyncMsg>();
    crate::platform::spawn::spawn_forever_catch_unwind("scruple_electrum_ws_worker", async move {
        while let Some(first) = rx.recv().await {
            if !is_generation_live(session_gen, ws_gen) {
                break;
            }
            let mut full_sync = false;
            let mut include_pending_mints = false;
            let mut changed_addrs: BTreeSet<String> = BTreeSet::new();

            let mut absorb = |msg: WorkerSyncMsg| match msg {
                WorkerSyncMsg::HeaderTip(h) => {
                    if is_generation_live(session_gen, ws_gen)
                        && dioxus::core::Runtime::try_current().is_some()
                    {
                        SCRUPLE_WALLET.resolve().l1_chain_height().set(h);
                    }
                    full_sync = true;
                    include_pending_mints = true;
                }
                WorkerSyncMsg::AddressChanged(addr) => {
                    changed_addrs.insert(addr);
                    include_pending_mints = true;
                }
                WorkerSyncMsg::DsProofAlert => {
                    full_sync = true;
                }
            };
            absorb(first);

            // Brief debounce window to coalesce burst notifications into one sync.
            crate::platform::timer::sleep_ms(WS_SYNC_DEBOUNCE_MS).await;
            while let Ok(more) = rx.try_recv() {
                absorb(more);
            }
            if !is_generation_live(session_gen, ws_gen) {
                break;
            }
            let changed_vec: Option<Vec<String>> = if full_sync || changed_addrs.is_empty() {
                None
            } else {
                Some(changed_addrs.into_iter().collect())
            };
            run_incremental_push_sync(session_gen, include_pending_mints, changed_vec.as_deref())
                .await;
        }
    });
    tx
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
async fn run_incremental_push_sync(
    session_gen: u64,
    include_pending_mints: bool,
    changed_addr_hashes: Option<&[String]>,
) {
    let Some(_op) = try_acquire_operation("Updating Scruple balance…").await else {
        return;
    };
    if !auth_store::session_current(session_gen) {
        return;
    }
    let owner_pk = auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if owner_pk.is_empty() {
        return;
    }
    let (skip_ids, active_watch) = if include_pending_mints {
        build_active_recovery_inputs(&owner_pk, true)
    } else {
        (Vec::new(), None)
    };
    if let ScrupleWorkerOutcome::Ok {
        response:
            ScrupleWorkerResponse::RecoveryWithSnapshot {
                summary, snapshot, ..
            },
    } = call_scruple_engine(ScrupleWorkerRequest::SyncIncremental {
        changed_addr_hashes: changed_addr_hashes.map(|s| s.to_vec()),
        include_pending_mints,
        skip_mint_quote_ids: skip_ids,
        active_watch_quote_ids: active_watch,
    })
    .await
        && auth_store::session_current(session_gen)
        && snapshot.owner_pubkey.eq_ignore_ascii_case(&owner_pk)
    {
        record_blocked_mint_failures_from_recovery(&owner_pk, &summary);
        apply_snapshot_to_signals(*snapshot);
    }
}

#[cfg(feature = "scruple_native")]
async fn connect_socks5h_tcp(
    proxy_host: &str,
    proxy_port: u16,
    username: Option<&str>,
    password: Option<&str>,
    target_host: &str,
    target_port: u16,
) -> Result<tokio::net::TcpStream, String> {
    let dial_proxy = proxy_host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(proxy_host.trim());
    let dial_target = target_host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(target_host.trim());
    match (username, password) {
        (Some(u), Some(p)) if !u.is_empty() && !p.is_empty() => {
            tokio_socks::tcp::Socks5Stream::connect_with_password(
                (dial_proxy, proxy_port),
                (dial_target, target_port),
                u,
                p,
            )
            .await
            .map(tokio_socks::tcp::Socks5Stream::into_inner)
            .map_err(|e| e.to_string())
        }
        (Some(_), _) | (_, Some(_)) => {
            #[cfg(feature = "native")]
            {
                crate::platform::webview_proxy::connect_via_socks5h(
                    dial_proxy,
                    proxy_port,
                    username,
                    password,
                    dial_target,
                    target_port,
                )
                .await
            }
            #[cfg(not(feature = "native"))]
            {
                Err("SOCKS5h single-sided authentication requires native feature".to_string())
            }
        }
        (None, None) => tokio_socks::tcp::Socks5Stream::connect(
            (dial_proxy, proxy_port),
            (dial_target, target_port),
        )
        .await
        .map(tokio_socks::tcp::Socks5Stream::into_inner)
        .map_err(|e| e.to_string()),
    }
}

#[cfg(feature = "scruple_native")]
async fn run_ws_session(
    ws_url: &str,
    addr_hashes: &[String],
    session_gen: u64,
    ws_gen: u64,
) -> WsSessionOutcome {
    use crate::platform::http::{active_socks5_proxy, is_onion_host, Socks5ProxyTarget};

    let parsed = match reqwest::Url::parse(ws_url) {
        Ok(u) => u,
        Err(_) => {
            set_transport_mode_if_live(session_gen, ws_gen, ElectrumTransportMode::HttpPolling);
            return WsSessionOutcome::ConnectFailed;
        }
    };
    let raw_host = parsed.host_str().unwrap_or_default();
    let stripped_host = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host);
    let is_onion = is_onion_host(stripped_host);
    let target_host = if is_onion {
        stripped_host.trim_end_matches('.').to_string()
    } else {
        stripped_host.to_string()
    };
    let target_port = parsed.port_or_known_default().unwrap_or(443);

    let proxy = active_socks5_proxy();
    match proxy {
        Socks5ProxyTarget::FailedClosed(reason) => {
            log::warn!("Scruple Electrum WS disabled (proxy failed closed): {reason}");
            set_transport_mode_if_live(session_gen, ws_gen, ElectrumTransportMode::Offline);
            WsSessionOutcome::ConnectFailed
        }
        Socks5ProxyTarget::NonSocksProxy => {
            set_transport_mode_if_live(
                session_gen,
                ws_gen,
                ElectrumTransportMode::ProxiedHttpPolling,
            );
            crate::platform::timer::sleep_ms(30_000).await;
            WsSessionOutcome::DisconnectedCleanly
        }
        Socks5ProxyTarget::Socks5h {
            host,
            port,
            username,
            password,
            onion_only,
        } if !onion_only || is_onion => {
            let tcp = match connect_socks5h_tcp(
                &host,
                port,
                username.as_deref(),
                password.as_deref(),
                &target_host,
                target_port,
            )
            .await
            {
                Ok(s) => s,
                Err(e) => {
                    log::debug!("Scruple Electrum WS SOCKS5h connect failed: {e}");
                    set_transport_mode_if_live(
                        session_gen,
                        ws_gen,
                        ElectrumTransportMode::ProxiedHttpPolling,
                    );
                    return WsSessionOutcome::ConnectFailed;
                }
            };
            if !is_generation_live(session_gen, ws_gen) {
                return WsSessionOutcome::DisconnectedCleanly;
            }
            let mut stream = match tokio_tungstenite::client_async_tls(ws_url, tcp).await {
                Ok((ws, _)) => ws,
                Err(e) => {
                    log::debug!("Scruple Electrum WS TLS handshake over SOCKS5h failed: {e}");
                    set_transport_mode_if_live(
                        session_gen,
                        ws_gen,
                        ElectrumTransportMode::ProxiedHttpPolling,
                    );
                    return WsSessionOutcome::ConnectFailed;
                }
            };
            if !set_transport_mode_if_live(
                session_gen,
                ws_gen,
                ElectrumTransportMode::LiveWebSocketTor,
            ) {
                let _ = stream.close(None).await;
                return WsSessionOutcome::DisconnectedCleanly;
            }
            pump_native_ws(stream, addr_hashes, session_gen, ws_gen).await
        }
        Socks5ProxyTarget::Direct | Socks5ProxyTarget::Socks5h { .. } => {
            if is_onion {
                set_transport_mode_if_live(session_gen, ws_gen, ElectrumTransportMode::Offline);
                return WsSessionOutcome::ConnectFailed;
            }
            let mut stream = match tokio_tungstenite::connect_async(ws_url).await {
                Ok((ws, _)) => ws,
                Err(e) => {
                    log::debug!("Scruple Electrum WS connect failed: {e}");
                    set_transport_mode_if_live(
                        session_gen,
                        ws_gen,
                        ElectrumTransportMode::HttpPolling,
                    );
                    return WsSessionOutcome::ConnectFailed;
                }
            };
            if !set_transport_mode_if_live(
                session_gen,
                ws_gen,
                ElectrumTransportMode::LiveWebSocket,
            ) {
                let _ = stream.close(None).await;
                return WsSessionOutcome::DisconnectedCleanly;
            }
            pump_native_ws(stream, addr_hashes, session_gen, ws_gen).await
        }
    }
}

#[cfg(feature = "scruple_native")]
async fn pump_native_ws<S>(
    mut ws: tokio_tungstenite::WebSocketStream<S>,
    initial_addr_hashes: &[String],
    session_gen: u64,
    ws_gen: u64,
) -> WsSessionOutcome
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let (features_id, features_payload) = build_features_payload();
    if ws.send(Message::Text(features_payload.into())).await.is_err() {
        return WsSessionOutcome::ConnectFailed;
    }

    let mut state = WsSessionState::new(features_id);
    let mut subscribed = false;
    let mut genesis_mismatch = false;
    let worker_tx = spawn_ws_sync_worker(session_gen, ws_gen);
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<String>();
    if !install_live_cmd_tx_if_live(session_gen, ws_gen, cmd_tx) {
        let _ = ws.close(None).await;
        return WsSessionOutcome::DisconnectedCleanly;
    }

    let mut last_ping_ms = crate::platform::timestamp::now_millis();

    loop {
        if !is_generation_live(session_gen, ws_gen) {
            clear_live_cmd_tx_for_gen(session_gen, ws_gen);
            let _ = ws.close(None).await;
            return WsSessionOutcome::DisconnectedCleanly;
        }

        tokio::select! {
            next_frame = ws.next() => {
                match next_frame {
                    Some(Ok(Message::Text(txt))) => {
                        let actions = handle_ws_message(txt.as_str(), &mut state);
                        let mut abort = false;
                        for act in actions {
                            match act {
                                WsPushAction::AbortGenesisMismatch(reason) => {
                                    log::warn!("Electrum WS aborted: {reason}");
                                    genesis_mismatch = true;
                                    abort = true;
                                }
                                WsPushAction::FeaturesVerified { max_batch_size, max_subscriptions } => {
                                    if !subscribed {
                                        subscribed = true;
                                        let slice_len = initial_addr_hashes.len().min(max_subscriptions);
                                        let batches = build_subscribe_batches(
                                            &initial_addr_hashes[..slice_len],
                                            max_batch_size,
                                            &mut state.pending_addr_sub_ids,
                                        );
                                        for (idx, batch) in batches.into_iter().enumerate() {
                                            if idx > 0 {
                                                crate::platform::timer::sleep_ms(WS_INTER_BATCH_DELAY_MS).await;
                                                if !is_generation_live(session_gen, ws_gen) {
                                                    abort = true;
                                                    break;
                                                }
                                            }
                                            if ws.send(Message::Text(batch.into())).await.is_err() {
                                                abort = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                                WsPushAction::HeaderTip { height, .. } => {
                                    let _ = worker_tx.send(WorkerSyncMsg::HeaderTip(height));
                                }
                                WsPushAction::AddressChanged(addr) => {
                                    let _ = worker_tx.send(WorkerSyncMsg::AddressChanged(addr));
                                }
                                WsPushAction::TriggerDsProofSync => {
                                    let _ = worker_tx.send(WorkerSyncMsg::DsProofAlert);
                                }
                            }
                        }
                        if abort {
                            let _ = ws.close(None).await;
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        if ws.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
            Some(new_addr_hash) = cmd_rx.recv() => {
                if subscribed && !state.addr_status_cache.contains_key(&new_addr_hash) {
                    let (id, payload) = build_single_addr_subscribe_payload(&new_addr_hash);
                    state.pending_addr_sub_ids.insert(id, new_addr_hash);
                    if ws.send(Message::Text(payload.into())).await.is_err() {
                        break;
                    }
                }
            }
            _ = crate::platform::timer::sleep_ms(WS_PING_INTERVAL_MS) => {
                if !is_generation_live(session_gen, ws_gen) {
                    clear_live_cmd_tx_for_gen(session_gen, ws_gen);
                    let _ = ws.close(None).await;
                    return WsSessionOutcome::DisconnectedCleanly;
                }
                if ws.send(Message::Text(build_ping_payload().into())).await.is_err() {
                    break;
                }
                last_ping_ms = crate::platform::timestamp::now_millis();
            }
        }

        let now_ms = crate::platform::timestamp::now_millis();
        if now_ms.saturating_sub(last_ping_ms) >= u64::from(WS_PING_INTERVAL_MS) {
            if ws.send(Message::Text(build_ping_payload().into())).await.is_err() {
                break;
            }
            last_ping_ms = now_ms;
        }
    }
    clear_live_cmd_tx_for_gen(session_gen, ws_gen);
    if genesis_mismatch {
        set_transport_mode_if_live(session_gen, ws_gen, ElectrumTransportMode::Offline);
        return WsSessionOutcome::TerminalGenesisMismatch;
    }
    set_transport_mode_if_live(session_gen, ws_gen, ElectrumTransportMode::HttpPolling);
    if subscribed {
        WsSessionOutcome::DisconnectedCleanly
    } else {
        WsSessionOutcome::ConnectFailed
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
mod web_ws {
    use super::*;
    use std::cell::RefCell;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::JsCast;
    use web_sys::{CloseEvent, ErrorEvent, MessageEvent, WebSocket};

    #[allow(dead_code)]
    struct ActiveWebSocket {
        gen_token: WsGenToken,
        socket: WebSocket,
        _onopen: Closure<dyn FnMut(web_sys::Event)>,
        _onmessage: Closure<dyn FnMut(MessageEvent)>,
        _onerror: Closure<dyn FnMut(ErrorEvent)>,
        _onclose: Closure<dyn FnMut(CloseEvent)>,
    }

    thread_local! {
        static ACTIVE_WS: RefCell<Option<ActiveWebSocket>> = const { RefCell::new(None) };
    }

    fn detach_and_close_socket(active: ActiveWebSocket) {
        active.socket.set_onopen(None);
        active.socket.set_onmessage(None);
        active.socket.set_onerror(None);
        active.socket.set_onclose(None);
        let _ = active.socket.close();
        wasm_bindgen_futures::spawn_local(async move {
            drop(active);
        });
    }

    pub fn close_active_socket_unconditional() {
        let prev = ACTIVE_WS.with(|cell| cell.borrow_mut().take());
        if let Some(active) = prev {
            detach_and_close_socket(active);
        }
    }

    pub fn close_active_socket_for_gen(session_gen: u64, ws_gen: u64) {
        let prev = ACTIVE_WS.with(|cell| {
            let mut slot = cell.borrow_mut();
            if should_clear_tagged_slot(
                slot.as_ref().map(|a| a.gen_token),
                (session_gen, ws_gen),
            ) {
                slot.take()
            } else {
                None
            }
        });
        if let Some(active) = prev {
            detach_and_close_socket(active);
        }
    }

    pub async fn run_web_ws_session(
        ws_url: &str,
        initial_addr_hashes: &[String],
        session_gen: u64,
        ws_gen: u64,
    ) -> WsSessionOutcome {
        if !is_generation_live(session_gen, ws_gen) {
            return WsSessionOutcome::DisconnectedCleanly;
        }
        let Ok(ws) = WebSocket::new(ws_url) else {
            set_transport_mode_if_live(session_gen, ws_gen, ElectrumTransportMode::HttpPolling);
            return WsSessionOutcome::ConnectFailed;
        };

        let (features_id, features_payload) = build_features_payload();
        let (tx, mut rx) = mpsc::unbounded_channel::<Option<String>>();
        let ws_open = ws.clone();
        let onopen = Closure::wrap(Box::new(move |_ev: web_sys::Event| {
            if !set_transport_mode_if_live(
                session_gen,
                ws_gen,
                ElectrumTransportMode::LiveWebSocket,
            ) {
                return;
            }
            let _ = ws_open.send_with_str(&features_payload);
        }) as Box<dyn FnMut(web_sys::Event)>);

        let tx_msg = tx.clone();
        let onmessage = Closure::wrap(Box::new(move |ev: MessageEvent| {
            if !is_generation_live(session_gen, ws_gen) {
                return;
            }
            if let Some(txt) = ev.data().as_string() {
                let _ = tx_msg.send(Some(txt));
            }
        }) as Box<dyn FnMut(MessageEvent)>);

        let tx_err = tx.clone();
        let onerror = Closure::wrap(Box::new(move |_ev: ErrorEvent| {
            let _ = tx_err.send(None);
        }) as Box<dyn FnMut(ErrorEvent)>);

        let tx_close = tx;
        let onclose = Closure::wrap(Box::new(move |_ev: CloseEvent| {
            let _ = tx_close.send(None);
        }) as Box<dyn FnMut(CloseEvent)>);

        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
        ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        let candidate = ActiveWebSocket {
            gen_token: (session_gen, ws_gen),
            socket: ws.clone(),
            _onopen: onopen,
            _onmessage: onmessage,
            _onerror: onerror,
            _onclose: onclose,
        };
        if !is_generation_live(session_gen, ws_gen) {
            detach_and_close_socket(candidate);
            return WsSessionOutcome::DisconnectedCleanly;
        }
        let displaced = ACTIVE_WS.with(|cell| cell.borrow_mut().replace(candidate));
        if let Some(old) = displaced {
            detach_and_close_socket(old);
        }

        let mut state = WsSessionState::new(features_id);
        let mut subscribed = false;
        let mut genesis_mismatch = false;
        let worker_tx = spawn_ws_sync_worker(session_gen, ws_gen);
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<String>();
        if !install_live_cmd_tx_if_live(session_gen, ws_gen, cmd_tx) {
            close_active_socket_for_gen(session_gen, ws_gen);
            return WsSessionOutcome::DisconnectedCleanly;
        }

        loop {
            if !is_generation_live(session_gen, ws_gen) {
                close_active_socket_for_gen(session_gen, ws_gen);
                clear_live_cmd_tx_for_gen(session_gen, ws_gen);
                return WsSessionOutcome::DisconnectedCleanly;
            }
            use futures::FutureExt;
            let recv_fut = rx.recv().fuse();
            let cmd_fut = cmd_rx.recv().fuse();
            let ping_fut = crate::platform::timer::sleep_ms(WS_PING_INTERVAL_MS).fuse();
            futures::pin_mut!(recv_fut, cmd_fut, ping_fut);
            futures::select! {
                msg = recv_fut => {
                    match msg {
                        Some(Some(txt)) => {
                            let actions = handle_ws_message(&txt, &mut state);
                            let mut abort = false;
                            for act in actions {
                                match act {
                                    WsPushAction::AbortGenesisMismatch(reason) => {
                                        log::warn!("Electrum Web WS aborted: {reason}");
                                        genesis_mismatch = true;
                                        abort = true;
                                    }
                                    WsPushAction::FeaturesVerified { max_batch_size, max_subscriptions } => {
                                        if !subscribed {
                                            subscribed = true;
                                            let slice_len = initial_addr_hashes.len().min(max_subscriptions);
                                            let batches = build_subscribe_batches(
                                                &initial_addr_hashes[..slice_len],
                                                max_batch_size,
                                                &mut state.pending_addr_sub_ids,
                                            );
                                            for (idx, batch) in batches.into_iter().enumerate() {
                                                if idx > 0 {
                                                    crate::platform::timer::sleep_ms(WS_INTER_BATCH_DELAY_MS).await;
                                                    if !is_generation_live(session_gen, ws_gen) {
                                                        abort = true;
                                                        break;
                                                    }
                                                }
                                                if ws.send_with_str(&batch).is_err() {
                                                    abort = true;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    WsPushAction::HeaderTip { height, .. } => {
                                        let _ = worker_tx.send(WorkerSyncMsg::HeaderTip(height));
                                    }
                                    WsPushAction::AddressChanged(addr) => {
                                        let _ = worker_tx.send(WorkerSyncMsg::AddressChanged(addr));
                                    }
                                    WsPushAction::TriggerDsProofSync => {
                                        let _ = worker_tx.send(WorkerSyncMsg::DsProofAlert);
                                    }
                                }
                            }
                            if abort {
                                break;
                            }
                        }
                        Some(None) | None => break,
                    }
                }
                cmd = cmd_fut => {
                    if let Some(new_addr_hash) = cmd
                        && subscribed
                        && !state.addr_status_cache.contains_key(&new_addr_hash)
                        && ws.ready_state() == WebSocket::OPEN
                    {
                        let (id, payload) = build_single_addr_subscribe_payload(&new_addr_hash);
                        state.pending_addr_sub_ids.insert(id, new_addr_hash);
                        let _ = ws.send_with_str(&payload);
                    }
                }
                _ = ping_fut => {
                    if !is_generation_live(session_gen, ws_gen) {
                        break;
                    }
                    if ws.ready_state() == WebSocket::OPEN {
                        if ws.send_with_str(&build_ping_payload()).is_err() {
                            break;
                        }
                    } else if ws.ready_state() != WebSocket::CONNECTING {
                        break;
                    }
                }
            }
        }

        close_active_socket_for_gen(session_gen, ws_gen);
        clear_live_cmd_tx_for_gen(session_gen, ws_gen);
        if genesis_mismatch {
            set_transport_mode_if_live(session_gen, ws_gen, ElectrumTransportMode::Offline);
            return WsSessionOutcome::TerminalGenesisMismatch;
        }
        set_transport_mode_if_live(session_gen, ws_gen, ElectrumTransportMode::HttpPolling);
        if subscribed {
            WsSessionOutcome::DisconnectedCleanly
        } else {
            WsSessionOutcome::ConnectFailed
        }
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
async fn run_ws_session(
    ws_url: &str,
    addr_hashes: &[String],
    session_gen: u64,
    ws_gen: u64,
) -> WsSessionOutcome {
    web_ws::run_web_ws_session(ws_url, addr_hashes, session_gen, ws_gen).await
}

#[cfg(all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))))]
async fn run_ws_session(
    _ws_url: &str,
    _addr_hashes: &[String],
    session_gen: u64,
    ws_gen: u64,
) -> WsSessionOutcome {
    set_transport_mode_if_live(session_gen, ws_gen, ElectrumTransportMode::HttpPolling);
    crate::platform::timer::sleep_ms(30_000).await;
    WsSessionOutcome::ConnectFailed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_canonical_electrum_ws_urls() {
        assert_eq!(
            electrum_http_to_ws_url("https://electrum.scruple.money").as_deref(),
            Some("wss://electrum.scruple.money/ws")
        );
        assert_eq!(
            electrum_http_to_ws_url("https://electrum.scruple.money/").as_deref(),
            Some("wss://electrum.scruple.money/ws")
        );
        assert_eq!(
            electrum_http_to_ws_url("https://electrum.scruple.money/ws").as_deref(),
            Some("wss://electrum.scruple.money/ws")
        );
        assert_eq!(
            electrum_http_to_ws_url("http://127.0.0.1:50001").as_deref(),
            Some("ws://127.0.0.1:50001/ws")
        );
    }

    #[test]
    fn electrum_ws_batches_under_98_and_detects_equal_height_reorg() {
        // 1. Batching: 150 addresses + 2 core subscriptions = 152 requests -> 2 batches (<= 98 each).
        let addrs: Vec<String> = (0..150u32).map(|i| format!("{i:064x}")).collect();
        let mut state = WsSessionState::new(777);
        let batches = build_subscribe_batches(&addrs, 100, &mut state.pending_addr_sub_ids);
        assert_eq!(batches.len(), 2);
        let b0: Vec<Value> = serde_json::from_str(&batches[0]).unwrap();
        let b1: Vec<Value> = serde_json::from_str(&batches[1]).unwrap();
        assert_eq!(b0.len(), WS_MAX_BATCH_LEN);
        assert_eq!(b1.len(), 152 - WS_MAX_BATCH_LEN);

        // 2. Initial RPC batch response primes `addr_status_cache` without triggering sync.
        let first_addr_id = b0[2]["id"].as_u64().unwrap();
        let first_addr_hash = b0[2]["params"][0].as_str().unwrap().to_string();
        let init_resp = json!([{"jsonrpc":"2.0","id":first_addr_id,"result":"status_init"}]).to_string();
        assert!(handle_ws_message(&init_resp, &mut state).is_empty());
        assert_eq!(
            state.addr_status_cache.get(&first_addr_hash),
            Some(&Some("status_init".to_string()))
        );
        // Same status push does not re-trigger sync; updated status does!
        let same_push = json!({"jsonrpc":"2.0","method":"blockchain.address.subscribe","params":[&first_addr_hash,"status_init"]}).to_string();
        assert!(handle_ws_message(&same_push, &mut state).is_empty());
        let diff_push = json!({"jsonrpc":"2.0","method":"blockchain.address.subscribe","params":[&first_addr_hash,"status_new"]}).to_string();
        assert_eq!(
            handle_ws_message(&diff_push, &mut state),
            vec![WsPushAction::AddressChanged(first_addr_hash)]
        );

        // 3. Equal-height reorg (same height, different hash) AND height rollback MUST emit HeaderTip!
        assert_eq!(
            handle_ws_message(
                r#"{"jsonrpc":"2.0","method":"blockchain.headers.subscribe","params":[{"height":142810,"hash":"aa"}]}"#,
                &mut state
            ),
            vec![WsPushAction::HeaderTip { height: 142_810, hash: "aa".into() }]
        );
        // Identical (height, hash) is suppressed.
        assert!(handle_ws_message(
            r#"{"jsonrpc":"2.0","method":"blockchain.headers.subscribe","params":[{"height":142810,"hash":"aa"}]}"#,
            &mut state
        ).is_empty());
        // Equal-height reorg!
        assert_eq!(
            handle_ws_message(
                r#"{"jsonrpc":"2.0","method":"blockchain.headers.subscribe","params":[{"height":142810,"hash":"bb"}]}"#,
                &mut state
            ),
            vec![WsPushAction::HeaderTip { height: 142_810, hash: "bb".into() }]
        );
        // Rollback reorg!
        assert_eq!(
            handle_ws_message(
                r#"{"jsonrpc":"2.0","method":"blockchain.headers.subscribe","params":[{"height":142809,"hash":"cc"}]}"#,
                &mut state
            ),
            vec![WsPushAction::HeaderTip { height: 142_809, hash: "cc".into() }]
        );

        // 4. Mismatched `server.features` genesis_hash aborts cleanly.
        let bad_features = json!({
            "jsonrpc": "2.0",
            "id": 777,
            "result": {
                "network": "mainnet",
                "genesis_hash": "00".repeat(32)
            }
        })
        .to_string();
        let res = handle_ws_message(&bad_features, &mut state);
        assert!(matches!(res.first(), Some(WsPushAction::AbortGenesisMismatch(_))));

        // 5. Missing/empty `genesis_hash`, missing `network`, and RPC errors all fail CLOSED (`P2-24`).
        let mut s_missing_gen = WsSessionState::new(778);
        let res_mg = handle_ws_message(
            &json!({"jsonrpc":"2.0","id":778,"result":{"network":"mainnet"}}).to_string(),
            &mut s_missing_gen,
        );
        assert!(matches!(res_mg.first(), Some(WsPushAction::AbortGenesisMismatch(_))));

        let mut s_empty_gen = WsSessionState::new(779);
        let res_eg = handle_ws_message(
            &json!({"jsonrpc":"2.0","id":779,"result":{"network":"mainnet","genesis_hash":"   "}}).to_string(),
            &mut s_empty_gen,
        );
        assert!(matches!(res_eg.first(), Some(WsPushAction::AbortGenesisMismatch(_))));

        let mut s_missing_net = WsSessionState::new(780);
        let res_mn = handle_ws_message(
            &json!({"jsonrpc":"2.0","id":780,"result":{"genesis_hash":hex::encode(expected_genesis_hash(Network::Mainnet))}}).to_string(),
            &mut s_missing_net,
        );
        assert!(matches!(res_mn.first(), Some(WsPushAction::AbortGenesisMismatch(_))));

        let mut s_rpc_err = WsSessionState::new(781);
        let res_err = handle_ws_message(
            &json!({"jsonrpc":"2.0","id":781,"error":{"code":-32601,"message":"unsupported"}}).to_string(),
            &mut s_rpc_err,
        );
        assert!(matches!(res_err.first(), Some(WsPushAction::AbortGenesisMismatch(_))));

        // 6. Valid mainnet `network` + pinned `genesis_hash` succeeds.
        let mut s_ok = WsSessionState::new(782);
        let res_ok = handle_ws_message(
            &json!({
                "jsonrpc":"2.0",
                "id":782,
                "result":{
                    "network":"mainnet",
                    "genesis_hash":hex::encode(expected_genesis_hash(Network::Mainnet)),
                    "max_batch_size":50,
                    "max_subscriptions":200
                }
            })
            .to_string(),
            &mut s_ok,
        );
        assert_eq!(
            res_ok,
            vec![WsPushAction::FeaturesVerified {
                max_batch_size: 50,
                max_subscriptions: 200
            }]
        );
    }

    /// `W1-P1-10`: generation-tagged WS cleanup and transport-mode updates prevent an exiting
    /// older session from tearing down or clobbering a newer session's live sender or state.
    #[test]
    fn generation_token_guards_prevent_stale_session_teardown_and_clobbering() {
        assert!(should_clear_tagged_slot(Some((1, 2)), (1, 2)));
        assert!(!should_clear_tagged_slot(Some((1, 3)), (1, 2)));
        assert!(!should_clear_tagged_slot(Some((2, 2)), (1, 2)));
        assert!(!should_clear_tagged_slot(None, (1, 2)));

        let session_gen = auth_store::session_generation();
        let old_ws_gen = WS_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;

        let (tx_old, _rx_old) = mpsc::unbounded_channel::<String>();
        assert!(install_live_cmd_tx_if_live(session_gen, old_ws_gen, tx_old));

        // Newer WS generation supersedes `old_ws_gen`.
        let new_ws_gen = WS_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;

        // Stale session cannot overwrite `LIVE_WS_CMD_TX` or clobber transport mode.
        let (tx_stale, _rx_stale) = mpsc::unbounded_channel::<String>();
        assert!(!install_live_cmd_tx_if_live(session_gen, old_ws_gen, tx_stale));
        assert!(!set_transport_mode_if_live(
            session_gen,
            old_ws_gen,
            ElectrumTransportMode::HttpPolling
        ));

        // Wrong session generation also fails closed.
        let stale_session = session_gen.wrapping_add(1);
        let (tx_wrong_sess, _rx_wrong_sess) = mpsc::unbounded_channel::<String>();
        assert!(!install_live_cmd_tx_if_live(
            stale_session,
            new_ws_gen,
            tx_wrong_sess
        ));
        assert!(!set_transport_mode_if_live(
            stale_session,
            new_ws_gen,
            ElectrumTransportMode::Offline
        ));

        // Current session installs its live sender and sets transport mode.
        let (tx_new, mut rx_new) = mpsc::unbounded_channel::<String>();
        assert!(install_live_cmd_tx_if_live(session_gen, new_ws_gen, tx_new));
        assert!(set_transport_mode_if_live(
            session_gen,
            new_ws_gen,
            ElectrumTransportMode::LiveWebSocket
        ));

        // Exiting older generation attempts cleanup — MUST NOT clear the newer generation's sender!
        clear_live_cmd_tx_for_gen(session_gen, old_ws_gen);
        clear_live_cmd_tx_for_gen(stale_session, new_ws_gen);

        let sample_addr = "ab".repeat(32);
        subscribe_address_if_live(sample_addr.clone());
        assert_eq!(rx_new.try_recv().ok().as_deref(), Some(sample_addr.as_str()));

        // Matching generation cleanup removes and drops the sender cleanly.
        clear_live_cmd_tx_for_gen(session_gen, new_ws_gen);
        assert!(matches!(
            rx_new.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
    }
}
