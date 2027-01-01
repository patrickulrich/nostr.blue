//! Multiplexed Fulcrum Electrum Cash JSON-RPC 1.4/1.5 WebSocket transport & push stream.
//!
//! - Single persistent WSS connection per session carrying BOTH RPC requests/batches AND
//!   live push notifications (`blockchain.headers.subscribe`, `blockchain.scripthash.subscribe`,
//!   `blockchain.transaction.dsproof.subscribe`).
//! - **Web WASM** (`feature = "web"` + `wasm32`): `web_sys::WebSocket` with RAII teardown and
//!   deferred microtask closure drop (zero `Closure::forget()`).
//! - **Native Desktop & FOSS Android** (`feature = "bch_native"`): `tokio-tungstenite`
//!   (`rustls-tls-webpki-roots`), automatically tunneling via `tokio_socks::tcp::Socks5Stream`
//!   when a Tor/SOCKS5h proxy is active and failing closed on incompatible/broken proxy specs.
//! - Automatic 6-server mainnet failover + block `792,772` SHA256d checkpoint verification.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex};

use async_trait::async_trait;
use dioxus::prelude::*;
use nostrblue_bch::{
    decode_block_header_for_network, max_plausible_chain_tip, BchError, BchFulcrumTransport,
    BchNetwork, BchResult, BchRpcRequest, BlockHeaderInfo, FulcrumClient, FulcrumHandshake,
    BCH_CHECKPOINT_HEIGHT, CURATED_FULCRUM_MAINNET_SERVERS,
};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

use super::signals::{BchTransportMode, BchWalletStoreStoreExt, BCH_WALLET};
use crate::stores::auth_store;

const RPC_TIMEOUT_MS: u32 = 15_000;
#[cfg_attr(not(any(feature = "bch_native", target_arch = "wasm32")), allow(dead_code))]
const WS_CONNECT_TIMEOUT_MS: u32 = 10_000;
#[cfg_attr(not(any(feature = "bch_native", target_arch = "wasm32")), allow(dead_code))]
const WS_PING_INTERVAL_MS: u32 = 30_000;
const MAX_SUBSCRIBED_SCRIPTHASHES: usize = 100;
const MAX_SUBSCRIBED_DSPROOFS: usize = 50;
const SERVER_COOLDOWN_SECS: u64 = 120;

static NEXT_RPC_ID: AtomicU64 = AtomicU64::new(1);
static FULCRUM_GEN: AtomicU64 = AtomicU64::new(0);
static SERVER_COOLDOWNS: LazyLock<StdMutex<HashMap<String, u64>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

fn mark_server_unhealthy(url: &str) {
    let until = crate::platform::timestamp::now_secs().saturating_add(SERVER_COOLDOWN_SECS);
    SERVER_COOLDOWNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(url.to_ascii_lowercase(), until);
}

fn mark_server_healthy(url: &str) {
    SERVER_COOLDOWNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&url.to_ascii_lowercase());
}

fn is_server_in_cooldown(url: &str, now: u64) -> bool {
    SERVER_COOLDOWNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&url.to_ascii_lowercase())
        .is_some_and(|&until| now < until)
}

fn evict_dead_transport(server_url: &str, mark_unhealthy: bool) {
    if mark_unhealthy {
        mark_server_unhealthy(server_url);
    }
    let url_owned = server_url.to_string();
    if let Ok(mut guard) = ACTIVE_TRANSPORT.try_lock() {
        if guard
            .as_ref()
            .is_some_and(|t| t.server_url == url_owned && !t.is_alive())
        {
            *guard = None;
        }
    } else {
        crate::platform::spawn::spawn_cleanup_catch_unwind("bch_fulcrum_evict", async move {
            let mut guard = ACTIVE_TRANSPORT.lock().await;
            if guard
                .as_ref()
                .is_some_and(|t| t.server_url == url_owned && !t.is_alive())
            {
                *guard = None;
            }
        });
    }
    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET
            .resolve()
            .transport_mode()
            .set(BchTransportMode::Offline);
    }
    emit_push(FulcrumPushEvent::Disconnected);
}

/// Pending JSON-RPC command sent to the active Fulcrum WSS multiplexer loop.
#[cfg_attr(not(any(feature = "bch_native", target_arch = "wasm32")), allow(dead_code))]
enum FulcrumCmd {
    Call {
        id: u64,
        payload: String,
        reply: oneshot::Sender<BchResult<Value>>,
    },
    SubscribeScripthashes(Vec<String>),
    SubscribeDsProofs(Vec<String>),
    Close,
}

/// Live handle to one active Fulcrum WSS session implementing [`BchFulcrumTransport`].
#[derive(Clone)]
pub struct FulcrumWssTransport {
    server_url: String,
    use_curated_pool: bool,
    handshake: Arc<StdMutex<Option<FulcrumHandshake>>>,
    tx: mpsc::UnboundedSender<FulcrumCmd>,
    alive: Arc<std::sync::atomic::AtomicBool>,
}

impl FulcrumWssTransport {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && !self.tx.is_closed()
    }

    /// Subscribe to priority-ordered scripthashes (keeping the first `MAX_SUBSCRIBED_SCRIPTHASHES`,
    /// which always retains `published_tip_index`, active UTXOs, and frontiers).
    pub fn subscribe_scripthashes(&self, scripthashes: Vec<String>) {
        let mut capped = scripthashes;
        capped.truncate(MAX_SUBSCRIBED_SCRIPTHASHES);
        let _ = self.tx.send(FulcrumCmd::SubscribeScripthashes(capped));
    }

    /// Synchronize live `blockchain.transaction.dsproof.subscribe` / `unsubscribe` watches for
    /// active unconfirmed wallet transactions (capped at `MAX_SUBSCRIBED_DSPROOFS`).
    pub fn subscribe_dsproofs(&self, txids: Vec<String>) {
        let mut capped = txids;
        capped.truncate(MAX_SUBSCRIBED_DSPROOFS);
        let _ = self.tx.send(FulcrumCmd::SubscribeDsProofs(capped));
    }

    pub fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.tx.send(FulcrumCmd::Close);
    }
}

#[async_trait(?Send)]
impl BchFulcrumTransport for FulcrumWssTransport {
    async fn call(&self, method: &str, params: Vec<Value>) -> BchResult<Value> {
        if !self.is_alive() {
            return Err(BchError::Transport("Fulcrum WebSocket disconnected".into()));
        }
        let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(FulcrumCmd::Call {
                id,
                payload,
                reply: reply_tx,
            })
            .map_err(|_| BchError::Transport("Fulcrum WebSocket loop closed".into()))?;
        match crate::platform::future::with_timeout_ms(reply_rx, RPC_TIMEOUT_MS).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(BchError::Transport("Fulcrum RPC channel closed".into())),
            Err(_) => {
                // Tear down hung/zombie connection so next request immediately fails over.
                self.close();
                evict_dead_transport(&self.server_url, true);
                Err(BchError::Transport(format!(
                    "Fulcrum RPC '{method}' timed out after {}s",
                    RPC_TIMEOUT_MS / 1000
                )))
            }
        }
    }

    async fn batch(&self, requests: Vec<BchRpcRequest>) -> BchResult<Vec<BchResult<Value>>> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        if !self.is_alive() {
            return Err(BchError::Transport("Fulcrum WebSocket disconnected".into()));
        }
        // Pipeline all requests concurrently over the single multiplexed WSS connection.
        let mut receivers = Vec::with_capacity(requests.len());
        for req in requests {
            let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
            let payload = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": req.method,
                "params": req.params,
            })
            .to_string();
            let (reply_tx, reply_rx) = oneshot::channel();
            self.tx
                .send(FulcrumCmd::Call {
                    id,
                    payload,
                    reply: reply_tx,
                })
                .map_err(|_| BchError::Transport("Fulcrum WebSocket loop closed".into()))?;
            receivers.push(reply_rx);
        }

        let collect_all = async move {
            let mut out = Vec::with_capacity(receivers.len());
            for rx in receivers {
                match rx.await {
                    Ok(res) => out.push(res),
                    Err(_) => out.push(Err(BchError::Transport(
                        "Fulcrum batch response dropped".into(),
                    ))),
                }
            }
            out
        };

        match crate::platform::future::with_timeout_ms(collect_all, RPC_TIMEOUT_MS).await {
            Ok(out) => Ok(out),
            Err(_) => {
                self.close();
                evict_dead_transport(&self.server_url, true);
                Err(BchError::Transport("Fulcrum batch RPC timed out".into()))
            }
        }
    }

    fn server_protocol_version(&self) -> (u32, u32) {
        self.handshake
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|hs| hs.protocol_version)
            .unwrap_or((1, 4))
    }

    fn handshake_info(&self) -> Option<FulcrumHandshake> {
        self.handshake
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_handshake_info(&self, handshake: FulcrumHandshake) {
        *self.handshake.lock().unwrap_or_else(|e| e.into_inner()) = Some(handshake);
    }

    fn update_tip_height(&self, tip_height: u64) {
        if let Some(ref mut hs) = *self.handshake.lock().unwrap_or_else(|e| e.into_inner())
            && tip_height > hs.tip_height
        {
            hs.tip_height = tip_height;
        }
    }

    async fn cross_check_block_header(
        &self,
        height: u64,
        expected_block_hash: &str,
    ) -> BchResult<bool> {
        if !self.use_curated_pool {
            return Ok(true);
        }
        let now = crate::platform::timestamp::now_secs();
        let peers: Vec<String> = CURATED_FULCRUM_MAINNET_SERVERS
            .iter()
            .filter(|srv| !srv.eq_ignore_ascii_case(&self.server_url))
            .map(|s| (*s).to_string())
            .collect();
        let (mut healthy, mut cooled): (Vec<String>, Vec<String>) = peers
            .into_iter()
            .partition(|url| !is_server_in_cooldown(url, now));
        healthy.append(&mut cooled);

        let mut last_err =
            BchError::Transport("no secondary curated Fulcrum server available".into());
        for peer_url in healthy {
            match backend::fetch_single_header_ephemeral(&peer_url, height).await {
                Ok(other_hdr) => {
                    mark_server_healthy(&peer_url);
                    return Ok(other_hdr
                        .block_hash
                        .eq_ignore_ascii_case(expected_block_hash));
                }
                Err(e) => {
                    log::warn!(
                        "Fulcrum SPV header cross-check failed on secondary server {peer_url} for height {height}: {e}"
                    );
                    mark_server_unhealthy(&peer_url);
                    last_err = e;
                }
            }
        }
        Err(BchError::Transport(format!(
            "SPV header cross-check failed for height {height}: no secondary curated Fulcrum server corroborated the header ({last_err})"
        )))
    }

    async fn cross_check_checkpoint(
        &self,
        cp_height: u64,
        expected_block_hash: &str,
        expected_merkle_root: &str,
    ) -> BchResult<bool> {
        if !self.use_curated_pool {
            return Ok(false);
        }
        let now = crate::platform::timestamp::now_secs();
        let peers: Vec<String> = CURATED_FULCRUM_MAINNET_SERVERS
            .iter()
            .filter(|srv| !srv.eq_ignore_ascii_case(&self.server_url))
            .map(|s| (*s).to_string())
            .collect();
        let (mut healthy, mut cooled): (Vec<String>, Vec<String>) = peers
            .into_iter()
            .partition(|url| !is_server_in_cooldown(url, now));
        healthy.append(&mut cooled);

        let mut matches = 0usize;
        for peer_url in healthy {
            match backend::fetch_checkpoint_ephemeral(&peer_url, cp_height).await {
                Ok((other_hdr, other_root)) => {
                    mark_server_healthy(&peer_url);
                    if !other_hdr
                        .block_hash
                        .eq_ignore_ascii_case(expected_block_hash)
                        || !other_root.eq_ignore_ascii_case(expected_merkle_root)
                    {
                        return Err(BchError::CheckpointMismatch(format!(
                            "secondary Fulcrum server {peer_url} disagreed on checkpoint {cp_height} (hash={} vs {}, root={} vs {})",
                            other_hdr.block_hash,
                            expected_block_hash,
                            other_root,
                            expected_merkle_root
                        )));
                    }
                    matches += 1;
                    if matches >= 2 {
                        return Ok(true);
                    }
                }
                Err(e) => {
                    log::warn!(
                        "Fulcrum SPV checkpoint cross-check failed on secondary server {peer_url} for height {cp_height}: {e}"
                    );
                    mark_server_unhealthy(&peer_url);
                }
            }
        }
        Ok(false)
    }

    fn server_url(&self) -> &str {
        &self.server_url
    }

    fn sync_dsproof_subscriptions(&self, txids: Vec<String>) {
        self.subscribe_dsproofs(txids);
    }
}

/// Active shared Fulcrum WSS session for the current account (lazy-initialized on demand).
static ACTIVE_TRANSPORT: LazyLock<AsyncMutex<Option<FulcrumWssTransport>>> =
    LazyLock::new(|| AsyncMutex::new(None));

/// Non-blocking check for the currently connected live Fulcrum transport (for immediate
/// delta scripthash subscriptions after deriving fresh receive/change addresses).
pub fn try_get_active_transport() -> Option<FulcrumWssTransport> {
    ACTIVE_TRANSPORT
        .try_lock()
        .ok()
        .and_then(|g| g.as_ref().filter(|t| t.is_alive()).cloned())
}

/// Optional push callback invoked when Fulcrum delivers a live header/scripthash/dsproof push
/// or when the active WebSocket drops unexpectedly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FulcrumPushEvent {
    NewTipHeader { height: u64, header_hex: String },
    ScripthashChanged(String),
    DsProofAlert,
    Disconnected,
}

static PUSH_EVENT_TX: LazyLock<StdMutex<Option<mpsc::UnboundedSender<FulcrumPushEvent>>>> =
    LazyLock::new(|| StdMutex::new(None));

pub fn register_push_channel(tx: mpsc::UnboundedSender<FulcrumPushEvent>) {
    *PUSH_EVENT_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
}

fn emit_push(evt: FulcrumPushEvent) {
    if let Some(ref tx) = *PUSH_EVENT_TX.lock().unwrap_or_else(|e| e.into_inner()) {
        let _ = tx.send(evt);
    }
}

/// Disconnect the active Fulcrum WSS transport (e.g., on custom server switch) while
/// preserving the registered background monitor push channel (`PUSH_EVENT_TX`).
pub fn disconnect_fulcrum_ws() {
    let disconnected_gen = FULCRUM_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if let Ok(mut guard) = ACTIVE_TRANSPORT.try_lock() {
        if let Some(tr) = guard.take() {
            tr.close();
        }
    } else {
        crate::platform::spawn::spawn_cleanup_catch_unwind("bch_fulcrum_close", async move {
            let mut guard = ACTIVE_TRANSPORT.lock().await;
            // Only clear if no newer connection replaced the transport after this disconnect.
            if FULCRUM_GEN.load(Ordering::SeqCst) == disconnected_gen
                && let Some(tr) = guard.take()
            {
                tr.close();
            }
        });
    }
    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET
            .resolve()
            .transport_mode()
            .set(BchTransportMode::Offline);
    }
}

/// Tear down any active Fulcrum WSS session and push channel cleanly (called on logout).
pub fn stop_fulcrum_ws() {
    *PUSH_EVENT_TX.lock().unwrap_or_else(|e| e.into_inner()) = None;
    SERVER_COOLDOWNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    disconnect_fulcrum_ws();
}

/// Build the candidate Fulcrum server list:
/// - When a user configures a custom `wss://` or `ws://` server (including self-hosted LAN or
///   Tor `.onion` nodes), return ONLY `[custom]` — NEVER silently fail over to public clearnet
///   servers, which would leak wallet scripthashes and transaction IDs.
/// - Malformed non-empty custom servers fail closed (empty list) rather than leaking to clearnet.
/// - When no custom server is configured, return the curated mainnet pool with recently failed
///   servers deprioritized behind healthy servers during their cooldown window.
pub fn candidate_fulcrum_servers(custom_server: Option<&str>) -> Vec<String> {
    if let Some(custom) = custom_server.map(str::trim).filter(|s| !s.is_empty()) {
        if custom.starts_with("wss://") || custom.starts_with("ws://") {
            return vec![custom.to_string()];
        }
        return Vec::new();
    }
    let servers: Vec<String> = CURATED_FULCRUM_MAINNET_SERVERS
        .iter()
        .map(|&srv| srv.to_string())
        .collect();
    let now = crate::platform::timestamp::now_secs();
    let (mut healthy, mut cooled): (Vec<String>, Vec<String>) = servers
        .into_iter()
        .partition(|url| !is_server_in_cooldown(url, now));
    healthy.append(&mut cooled);
    healthy
}

/// Acquire a healthy, checkpoint-verified persistent Fulcrum WSS transport, automatically
/// failing over across the curated server pool only when no custom server is configured.
pub async fn get_or_connect_transport(
    custom_server: Option<&str>,
) -> BchResult<FulcrumWssTransport> {
    let custom_trimmed = custom_server.map(str::trim).filter(|s| !s.is_empty());
    let use_curated_pool = custom_trimmed.is_none();

    let mut guard = ACTIVE_TRANSPORT.lock().await;
    if let Some(existing) = guard.as_ref()
        && existing.is_alive()
        && existing.use_curated_pool == use_curated_pool
        && (use_curated_pool
            || custom_trimmed.is_some_and(|c| existing.server_url.eq_ignore_ascii_case(c)))
    {
        return Ok(existing.clone());
    }
    if let Some(old) = guard.take() {
        old.close();
    }

    let servers = candidate_fulcrum_servers(custom_server);
    if servers.is_empty() {
        if dioxus::core::Runtime::try_current().is_some() {
            BCH_WALLET
                .resolve()
                .transport_mode()
                .set(BchTransportMode::Offline);
        }
        return Err(BchError::Transport(
            "invalid custom Fulcrum server URL (must start with wss:// or ws://)".into(),
        ));
    }

    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET
            .resolve()
            .transport_mode()
            .set(BchTransportMode::Connecting);
    }

    let session_gen = auth_store::session_generation();
    let ws_gen = FULCRUM_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let mut last_err = BchError::Transport("no Fulcrum servers available".into());

    for url in servers {
        if !auth_store::session_current(session_gen)
            || FULCRUM_GEN.load(Ordering::SeqCst) != ws_gen
        {
            return Err(BchError::Transport("session changed during Fulcrum connect".into()));
        }
        match connect_and_verify_server(&url, use_curated_pool, session_gen, ws_gen).await {
            Ok((transport, mode)) => {
                if !auth_store::session_current(session_gen)
                    || FULCRUM_GEN.load(Ordering::SeqCst) != ws_gen
                {
                    transport.close();
                    return Err(BchError::Transport(
                        "session changed during Fulcrum connect".into(),
                    ));
                }
                mark_server_healthy(&url);
                if dioxus::core::Runtime::try_current().is_some() {
                    let store = BCH_WALLET.resolve();
                    store.transport_mode().set(mode);
                    store.active_server().set(url);
                }
                *guard = Some(transport.clone());
                return Ok(transport);
            }
            Err(e) => {
                mark_server_unhealthy(&url);
                log::warn!("Fulcrum connect/checkpoint failed for {url}: {e}");
                last_err = e;
            }
        }
    }

    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET
            .resolve()
            .transport_mode()
            .set(BchTransportMode::Offline);
    }
    Err(last_err)
}

async fn connect_and_verify_server(
    url: &str,
    use_curated_pool: bool,
    session_gen: u64,
    ws_gen: u64,
) -> BchResult<(FulcrumWssTransport, BchTransportMode)> {
    let (transport, mode) = backend::connect(url, use_curated_pool, session_gen, ws_gen).await?;
    let client = FulcrumClient::new(&transport);
    match client.ensure_handshake(BchNetwork::Mainnet).await {
        Ok(_hs) => Ok((transport, mode)),
        Err(e) => {
            transport.close();
            Err(e)
        }
    }
}

/// Dispatch one incoming JSON-RPC text frame: completes pending RPC calls by `id`,
/// clears ping watchdog, records initial scripthash/DSProof subscribe responses, or translates
/// Electrum push notifications into [`FulcrumPushEvent`].
#[allow(clippy::too_many_arguments)]
#[cfg_attr(
    all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn dispatch_incoming_frame(
    text: &str,
    pending: &mut HashMap<u64, oneshot::Sender<BchResult<Value>>>,
    sub_pending: &mut HashMap<u64, String>,
    dsp_sub_pending: &mut HashMap<u64, String>,
    subscribed_set: &mut HashSet<String>,
    subscribed_dsproofs: &mut HashSet<String>,
    pending_ping_id: &mut Option<u64>,
    scripthash_statuses: &mut HashMap<String, Option<String>>,
    handshake: &Arc<StdMutex<Option<FulcrumHandshake>>>,
) {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return;
    };

    // 1. Response to an outstanding JSON-RPC request (`id` present).
    if let Some(id) = val.get("id").and_then(Value::as_u64) {
        if *pending_ping_id == Some(id) {
            *pending_ping_id = None;
            return;
        }
        if let Some(sh) = sub_pending.remove(&id) {
            if val.get("error").is_none_or(Value::is_null) {
                let status = val.get("result").and_then(Value::as_str).map(str::to_string);
                scripthash_statuses.insert(sh, status);
            } else {
                subscribed_set.remove(&sh);
            }
            return;
        }
        if let Some(txid) = dsp_sub_pending.remove(&id) {
            if val.get("error").is_none_or(Value::is_null) {
                // Fulcrum returns `null` when no DSProof exists yet, or a non-null proof object
                // immediately if a double-spend proof is already known for this unconfirmed txid.
                if let Some(res) = val.get("result")
                    && !res.is_null()
                {
                    emit_push(FulcrumPushEvent::DsProofAlert);
                }
            } else {
                subscribed_dsproofs.remove(&txid);
            }
            return;
        }
        if let Some(tx) = pending.remove(&id) {
            if let Some(err) = val.get("error")
                && !err.is_null()
            {
                let code = err.get("code").and_then(Value::as_i64);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| err.to_string());
                let _ = tx.send(Err(BchError::Electrum {
                    method: "rpc".into(),
                    code,
                    message,
                }));
            } else {
                let result = val.get("result").cloned().unwrap_or(Value::Null);
                let _ = tx.send(Ok(result));
            }
        }
        return;
    }

    // 2. Push notification (`method` present, no `id`).
    let Some(method) = val.get("method").and_then(Value::as_str) else {
        return;
    };
    let params = val.get("params");
    match method {
        "blockchain.headers.subscribe" => {
            if let Some(obj) = params.and_then(Value::as_array).and_then(|arr| arr.first())
                && let Some(h) = obj.get("height").and_then(Value::as_u64)
            {
                let now = crate::platform::timestamp::now_secs();
                let max_tip = max_plausible_chain_tip(now, BchNetwork::Mainnet);
                let Some(hdr_hex) = obj.get("hex").and_then(Value::as_str) else {
                    log::warn!(
                        "Ignoring Fulcrum headers.subscribe push at height {h}: missing 80-byte header hex"
                    );
                    return;
                };
                if !(BCH_CHECKPOINT_HEIGHT..=max_tip).contains(&h) {
                    log::warn!(
                        "Ignoring implausible Fulcrum headers.subscribe tip height {h} (expected {BCH_CHECKPOINT_HEIGHT}..={max_tip})"
                    );
                    return;
                }
                match decode_block_header_for_network(BchNetwork::Mainnet, h, hdr_hex) {
                    Ok(info) => {
                        if let Some(ref mut hs) = *handshake.lock().unwrap_or_else(|e| e.into_inner())
                            && h >= hs.tip_height
                        {
                            hs.tip_height = h;
                            hs.tip_hash = Some(info.block_hash);
                        }
                        emit_push(FulcrumPushEvent::NewTipHeader {
                            height: h,
                            header_hex: hdr_hex.to_string(),
                        });
                    }
                    Err(e) => {
                        log::warn!(
                            "Ignoring Fulcrum headers.subscribe push at height {h} with invalid header/PoW: {e}"
                        );
                    }
                }
            }
        }
        "blockchain.scripthash.subscribe" => {
            if let Some(arr) = params.and_then(Value::as_array)
                && let Some(sh) = arr.first().and_then(Value::as_str)
            {
                let new_status = arr.get(1).and_then(Value::as_str).map(str::to_string);
                let key = sh.to_ascii_lowercase();
                let changed = scripthash_statuses
                    .get(&key)
                    .is_none_or(|prev| prev != &new_status);
                scripthash_statuses.insert(key.clone(), new_status);
                if changed {
                    emit_push(FulcrumPushEvent::ScripthashChanged(key));
                }
            }
        }
        "blockchain.transaction.dsproof.subscribe" => {
            let has_proof = params
                .and_then(Value::as_array)
                .and_then(|arr| arr.get(1))
                .is_none_or(|v| !v.is_null());
            if has_proof {
                emit_push(FulcrumPushEvent::DsProofAlert);
            }
        }
        _ => {}
    }
}

#[cfg_attr(
    all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn is_64_ascii_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg_attr(
    all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
struct DeltaScripthashPayloads {
    unsubscribes: Vec<String>,
    subscribes: Vec<(u64, String, String)>,
}

#[cfg_attr(
    all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn build_delta_scripthash_payloads(
    scripthashes: &[String],
    already_subscribed: &mut HashSet<String>,
    scripthash_statuses: &mut HashMap<String, Option<String>>,
    supports_unsubscribe: bool,
) -> DeltaScripthashPayloads {
    let mut desired_order: Vec<String> = Vec::new();
    let mut desired_set: HashSet<String> = HashSet::new();
    for sh in scripthashes {
        let norm = sh.trim().to_ascii_lowercase();
        if is_64_ascii_hex(&norm) && desired_set.insert(norm.clone()) {
            desired_order.push(norm);
            if desired_order.len() >= MAX_SUBSCRIBED_SCRIPTHASHES {
                break;
            }
        }
    }

    let mut unsubscribes = Vec::new();
    if supports_unsubscribe {
        let mut stale: Vec<String> = already_subscribed
            .iter()
            .filter(|sh| !desired_set.contains(*sh))
            .cloned()
            .collect();
        stale.sort();
        for sh in stale {
            already_subscribed.remove(&sh);
            scripthash_statuses.remove(&sh);
            let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
            let payload = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "blockchain.scripthash.unsubscribe",
                "params": [sh]
            })
            .to_string();
            unsubscribes.push(payload);
        }
    }

    let mut subscribes = Vec::new();
    for norm in desired_order {
        if already_subscribed.contains(&norm) {
            continue;
        }
        // Without Electrum Cash 1.4.2+ unsubscribe support, never grow past the hard cap.
        if !supports_unsubscribe && already_subscribed.len() >= MAX_SUBSCRIBED_SCRIPTHASHES {
            break;
        }
        already_subscribed.insert(norm.clone());
        let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "blockchain.scripthash.subscribe",
            "params": [norm]
        })
        .to_string();
        subscribes.push((id, norm, payload));
    }

    DeltaScripthashPayloads {
        unsubscribes,
        subscribes,
    }
}

#[cfg_attr(
    all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
struct DeltaDsProofPayloads {
    unsubscribes: Vec<String>,
    subscribes: Vec<(u64, String, String)>,
}

#[cfg_attr(
    all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn build_delta_dsproof_payloads(
    txids: &[String],
    already_subscribed: &mut HashSet<String>,
    supports_dsproof_subs: bool,
) -> DeltaDsProofPayloads {
    if !supports_dsproof_subs {
        return DeltaDsProofPayloads {
            unsubscribes: Vec::new(),
            subscribes: Vec::new(),
        };
    }

    let mut desired_order: Vec<String> = Vec::new();
    let mut desired_set: HashSet<String> = HashSet::new();
    for txid in txids {
        let norm = txid.trim().to_ascii_lowercase();
        if is_64_ascii_hex(&norm) && desired_set.insert(norm.clone()) {
            desired_order.push(norm);
            if desired_order.len() >= MAX_SUBSCRIBED_DSPROOFS {
                break;
            }
        }
    }

    let mut stale: Vec<String> = already_subscribed
        .iter()
        .filter(|txid| !desired_set.contains(*txid))
        .cloned()
        .collect();
    stale.sort();
    let mut unsubscribes = Vec::with_capacity(stale.len());
    for txid in stale {
        already_subscribed.remove(&txid);
        let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "blockchain.transaction.dsproof.unsubscribe",
            "params": [txid]
        })
        .to_string();
        unsubscribes.push(payload);
    }

    let mut subscribes = Vec::new();
    for norm in desired_order {
        if already_subscribed.insert(norm.clone()) {
            let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
            let payload = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "blockchain.transaction.dsproof.subscribe",
                "params": [norm]
            })
            .to_string();
            subscribes.push((id, norm, payload));
        }
    }

    DeltaDsProofPayloads {
        unsubscribes,
        subscribes,
    }
}

#[cfg_attr(
    all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn build_ping_payload() -> (u64, String) {
    let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "server.ping",
        "params": []
    })
    .to_string();
    (id, payload)
}

#[cfg(feature = "bch_native")]
mod backend {
    use super::*;
    use crate::platform::http::{active_socks5_proxy, is_onion_host, Socks5ProxyTarget};
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    fn extract_ws_target(ws_url: &str) -> BchResult<(String, u16, bool)> {
        let parsed = reqwest::Url::parse(ws_url)
            .map_err(|e| BchError::Transport(format!("invalid Fulcrum URL: {e}")))?;
        let raw_host = parsed.host_str().unwrap_or_default();
        let stripped = raw_host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(raw_host);
        let is_onion = is_onion_host(stripped);
        let target_host = if is_onion {
            stripped.trim_end_matches('.').to_string()
        } else {
            stripped.to_string()
        };
        let target_port = parsed.port_or_known_default().unwrap_or(50004);
        Ok((target_host, target_port, is_onion))
    }

    async fn connect_socks5h_tcp(
        proxy_host: &str,
        proxy_port: u16,
        username: Option<&str>,
        password: Option<&str>,
        target_host: &str,
        target_port: u16,
    ) -> BchResult<tokio::net::TcpStream> {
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
                .map_err(|e| BchError::Transport(format!("SOCKS5h auth connect failed: {e}")))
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
                    .map_err(|e| BchError::Transport(format!("SOCKS5h auth connect failed: {e}")))
                }
                #[cfg(not(feature = "native"))]
                {
                    Err(BchError::Transport(
                        "SOCKS5h single-sided authentication requires native feature".into(),
                    ))
                }
            }
            (None, None) => tokio_socks::tcp::Socks5Stream::connect(
                (dial_proxy, proxy_port),
                (dial_target, target_port),
            )
            .await
            .map(tokio_socks::tcp::Socks5Stream::into_inner)
            .map_err(|e| BchError::Transport(format!("SOCKS5h connect failed: {e}"))),
        }
    }

    pub async fn connect(
        ws_url: &str,
        use_curated_pool: bool,
        session_gen: u64,
        ws_gen: u64,
    ) -> BchResult<(FulcrumWssTransport, BchTransportMode)> {
        let (target_host, target_port, is_onion) = extract_ws_target(ws_url)?;

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<FulcrumCmd>();
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let handshake = Arc::new(StdMutex::new(None));
        let transport = FulcrumWssTransport {
            server_url: ws_url.to_string(),
            use_curated_pool,
            handshake: handshake.clone(),
            tx: cmd_tx,
            alive: alive.clone(),
        };

        let proxy = active_socks5_proxy();
        match proxy {
            Socks5ProxyTarget::FailedClosed(reason) => {
                Err(BchError::Transport(format!(
                    "Fulcrum WSS blocked (proxy failed closed): {reason}"
                )))
            }
            Socks5ProxyTarget::NonSocksProxy => Err(BchError::Transport(
                "Fulcrum WSS requires a SOCKS5h/Tor proxy when proxy mode is enabled".into(),
            )),
            Socks5ProxyTarget::Socks5h {
                host,
                port,
                username,
                password,
                onion_only,
            } if !onion_only || is_onion => {
                let connect_fut = async {
                    let tcp = connect_socks5h_tcp(
                        &host,
                        port,
                        username.as_deref(),
                        password.as_deref(),
                        &target_host,
                        target_port,
                    )
                    .await?;
                    let (ws, _) = tokio_tungstenite::client_async_tls(ws_url, tcp)
                        .await
                        .map_err(|e| BchError::Transport(format!("Fulcrum TLS over SOCKS5h failed: {e}")))?;
                    Ok::<_, BchError>(ws)
                };
                let ws = crate::platform::future::with_timeout_ms(connect_fut, WS_CONNECT_TIMEOUT_MS)
                    .await
                    .map_err(|_| BchError::Transport("Fulcrum SOCKS5h connect timed out".into()))??;
                spawn_pump(ws, cmd_rx, alive, handshake, ws_url.to_string(), session_gen, ws_gen);
                Ok((transport, BchTransportMode::LiveWebSocketTor))
            }
            Socks5ProxyTarget::Direct | Socks5ProxyTarget::Socks5h { .. } => {
                if is_onion {
                    return Err(BchError::Transport(
                        "Cannot connect to .onion Fulcrum server without Tor/SOCKS5 proxy".into(),
                    ));
                }
                let connect_fut = async {
                    let (ws, _) = tokio_tungstenite::connect_async(ws_url)
                        .await
                        .map_err(|e| BchError::Transport(format!("Fulcrum WSS connect failed: {e}")))?;
                    Ok::<_, BchError>(ws)
                };
                let ws = crate::platform::future::with_timeout_ms(connect_fut, WS_CONNECT_TIMEOUT_MS)
                    .await
                    .map_err(|_| BchError::Transport("Fulcrum WSS connect timed out".into()))??;
                spawn_pump(ws, cmd_rx, alive, handshake, ws_url.to_string(), session_gen, ws_gen);
                Ok((transport, BchTransportMode::LiveWebSocket))
            }
        }
    }

    fn spawn_pump<S>(
        mut ws: tokio_tungstenite::WebSocketStream<S>,
        mut cmd_rx: mpsc::UnboundedReceiver<FulcrumCmd>,
        alive: Arc<std::sync::atomic::AtomicBool>,
        handshake: Arc<StdMutex<Option<FulcrumHandshake>>>,
        server_url: String,
        session_gen: u64,
        ws_gen: u64,
    ) where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        crate::platform::spawn::spawn_cleanup_catch_unwind("bch_fulcrum_native_pump", async move {
            let mut pending: HashMap<u64, oneshot::Sender<BchResult<Value>>> = HashMap::new();
            let mut sub_pending: HashMap<u64, String> = HashMap::new();
            let mut dsp_sub_pending: HashMap<u64, String> = HashMap::new();
            let mut subscribed_set: HashSet<String> = HashSet::new();
            let mut subscribed_dsproofs: HashSet<String> = HashSet::new();
            let mut pending_ping_id: Option<u64> = None;
            let mut scripthash_statuses: HashMap<String, Option<String>> = HashMap::new();
            let mut deliberate_close = false;

            'pump: loop {
                if !auth_store::session_current(session_gen)
                    || FULCRUM_GEN.load(Ordering::SeqCst) != ws_gen
                {
                    deliberate_close = true;
                    let _ = ws.close(None).await;
                    break 'pump;
                }
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(FulcrumCmd::Call { id, payload, reply }) => {
                                pending.insert(id, reply);
                                if ws.send(Message::Text(payload.into())).await.is_err() {
                                    break 'pump;
                                }
                            }
                            Some(FulcrumCmd::SubscribeScripthashes(shs)) => {
                                let supports_unsub = handshake
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .as_ref()
                                    .is_some_and(FulcrumHandshake::supports_scripthash_unsubscribe);
                                let delta = build_delta_scripthash_payloads(
                                    &shs,
                                    &mut subscribed_set,
                                    &mut scripthash_statuses,
                                    supports_unsub,
                                );
                                for payload in delta.unsubscribes {
                                    if ws.send(Message::Text(payload.into())).await.is_err() {
                                        break 'pump;
                                    }
                                }
                                for (id, norm_sh, payload) in delta.subscribes {
                                    sub_pending.insert(id, norm_sh);
                                    if ws.send(Message::Text(payload.into())).await.is_err() {
                                        break 'pump;
                                    }
                                }
                            }
                            Some(FulcrumCmd::SubscribeDsProofs(txids)) => {
                                let supports_dsproof = handshake
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .as_ref()
                                    .is_some_and(FulcrumHandshake::supports_dsproof_subscriptions);
                                let delta = build_delta_dsproof_payloads(
                                    &txids,
                                    &mut subscribed_dsproofs,
                                    supports_dsproof,
                                );
                                for payload in delta.unsubscribes {
                                    if ws.send(Message::Text(payload.into())).await.is_err() {
                                        break 'pump;
                                    }
                                }
                                for (id, norm_txid, payload) in delta.subscribes {
                                    dsp_sub_pending.insert(id, norm_txid);
                                    if ws.send(Message::Text(payload.into())).await.is_err() {
                                        break 'pump;
                                    }
                                }
                            }
                            Some(FulcrumCmd::Close) | None => {
                                deliberate_close = true;
                                let _ = ws.close(None).await;
                                break 'pump;
                            }
                        }
                    }
                    frame = ws.next() => {
                        match frame {
                            Some(Ok(Message::Text(txt))) => {
                                dispatch_incoming_frame(
                                    txt.as_str(),
                                    &mut pending,
                                    &mut sub_pending,
                                    &mut dsp_sub_pending,
                                    &mut subscribed_set,
                                    &mut subscribed_dsproofs,
                                    &mut pending_ping_id,
                                    &mut scripthash_statuses,
                                    &handshake,
                                );
                            }
                            Some(Ok(Message::Ping(data))) => {
                                if ws.send(Message::Pong(data)).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                            _ => {}
                        }
                    }
                    _ = crate::platform::timer::sleep_ms(WS_PING_INTERVAL_MS) => {
                        if pending_ping_id.is_some() {
                            log::warn!("Fulcrum WSS ping watchdog expired for {server_url}; closing stale socket");
                            break;
                        }
                        let (ping_id, payload) = build_ping_payload();
                        pending_ping_id = Some(ping_id);
                        if ws.send(Message::Text(payload.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
            alive.store(false, Ordering::SeqCst);
            for (_, tx) in pending.drain() {
                let _ = tx.send(Err(BchError::Transport("Fulcrum WSS closed".into())));
            }
            if !deliberate_close
                && auth_store::session_current(session_gen)
                && FULCRUM_GEN.load(Ordering::SeqCst) == ws_gen
            {
                evict_dead_transport(&server_url, true);
            }
        });
    }

    /// Ephemeral single-header cross-check over an independent WSS connection (honoring native
    /// Tor / SOCKS5h proxy fail-closed settings without disturbing `ACTIVE_TRANSPORT`).
    pub async fn fetch_single_header_ephemeral(
        ws_url: &str,
        height: u64,
    ) -> BchResult<BlockHeaderInfo> {
        let (target_host, target_port, is_onion) = extract_ws_target(ws_url)?;

        let proxy = active_socks5_proxy();
        match proxy {
            Socks5ProxyTarget::FailedClosed(reason) => Err(BchError::Transport(format!(
                "Fulcrum WSS blocked (proxy failed closed): {reason}"
            ))),
            Socks5ProxyTarget::NonSocksProxy => Err(BchError::Transport(
                "Fulcrum WSS requires a SOCKS5h/Tor proxy when proxy mode is enabled".into(),
            )),
            Socks5ProxyTarget::Socks5h {
                host,
                port,
                username,
                password,
                onion_only,
            } if !onion_only || is_onion => {
                let connect_fut = async {
                    let tcp = connect_socks5h_tcp(
                        &host,
                        port,
                        username.as_deref(),
                        password.as_deref(),
                        &target_host,
                        target_port,
                    )
                    .await?;
                    let (ws, _) = tokio_tungstenite::client_async_tls(ws_url, tcp)
                        .await
                        .map_err(|e| {
                            BchError::Transport(format!("Fulcrum TLS over SOCKS5h failed: {e}"))
                        })?;
                    Ok::<_, BchError>(ws)
                };
                let ws =
                    crate::platform::future::with_timeout_ms(connect_fut, WS_CONNECT_TIMEOUT_MS)
                        .await
                        .map_err(|_| {
                            BchError::Transport("Fulcrum SOCKS5h cross-check timed out".into())
                        })??;
                exchange_ephemeral_header(ws, height).await
            }
            Socks5ProxyTarget::Direct | Socks5ProxyTarget::Socks5h { .. } => {
                if is_onion {
                    return Err(BchError::Transport(
                        "Cannot connect to .onion Fulcrum server without Tor/SOCKS5 proxy".into(),
                    ));
                }
                let connect_fut = async {
                    let (ws, _) = tokio_tungstenite::connect_async(ws_url)
                        .await
                        .map_err(|e| BchError::Transport(format!("Fulcrum WSS connect failed: {e}")))?;
                    Ok::<_, BchError>(ws)
                };
                let ws =
                    crate::platform::future::with_timeout_ms(connect_fut, WS_CONNECT_TIMEOUT_MS)
                        .await
                        .map_err(|_| {
                            BchError::Transport("Fulcrum WSS cross-check timed out".into())
                        })??;
                exchange_ephemeral_header(ws, height).await
            }
        }
    }

    async fn exchange_ephemeral_header<S>(
        mut ws: tokio_tungstenite::WebSocketStream<S>,
        height: u64,
    ) -> BchResult<BlockHeaderInfo>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let rpc = async {
            let calls: [(u64, &str, Vec<Value>); 3] = [
                (
                    1,
                    "server.version",
                    vec![json!("nostr.blue"), json!(["1.4", "1.5.2"])],
                ),
                (
                    2,
                    "blockchain.block.header",
                    vec![json!(BCH_CHECKPOINT_HEIGHT)],
                ),
                (3, "blockchain.block.header", vec![json!(height)]),
            ];
            let mut results: HashMap<u64, Value> = HashMap::with_capacity(3);
            for (id, method, params) in calls {
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params,
                })
                .to_string();
                ws.send(Message::Text(payload.into()))
                    .await
                    .map_err(|e| {
                        BchError::Transport(format!("Fulcrum cross-check send failed: {e}"))
                    })?;
                loop {
                    match ws.next().await {
                        Some(Ok(Message::Text(txt))) => {
                            let Ok(val) = serde_json::from_str::<Value>(txt.as_str()) else {
                                continue;
                            };
                            if val.get("id").and_then(Value::as_u64) != Some(id) {
                                continue;
                            }
                            if let Some(err) = val.get("error")
                                && !err.is_null()
                            {
                                let code = err.get("code").and_then(Value::as_i64);
                                let message = err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .unwrap_or_else(|| err.to_string());
                                return Err(BchError::Electrum {
                                    method: method.into(),
                                    code,
                                    message,
                                });
                            }
                            results.insert(id, val.get("result").cloned().unwrap_or(Value::Null));
                            break;
                        }
                        Some(Ok(Message::Ping(data))) => {
                            let _ = ws.send(Message::Pong(data)).await;
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                            return Err(BchError::Transport(
                                "Fulcrum cross-check socket closed unexpectedly".into(),
                            ));
                        }
                        _ => {}
                    }
                }
            }
            let cp_hex = results.get(&2).and_then(Value::as_str).ok_or_else(|| {
                BchError::CheckpointMismatch(
                    "secondary server returned non-string checkpoint header".into(),
                )
            })?;
            let cp_info = decode_block_header_for_network(
                BchNetwork::Mainnet,
                BCH_CHECKPOINT_HEIGHT,
                cp_hex,
            )?;
            if cp_info.block_hash != nostrblue_bch::BCH_CHECKPOINT_HASH {
                return Err(BchError::CheckpointMismatch(format!(
                    "secondary server height {BCH_CHECKPOINT_HEIGHT} hash {} != expected BCH mainnet {}",
                    cp_info.block_hash,
                    nostrblue_bch::BCH_CHECKPOINT_HASH
                )));
            }
            let target_hex = results.get(&3).and_then(Value::as_str).ok_or_else(|| {
                BchError::Electrum {
                    method: "blockchain.block.header".into(),
                    code: None,
                    message: "secondary server returned non-string block header".into(),
                }
            })?;
            decode_block_header_for_network(BchNetwork::Mainnet, height, target_hex)
        };

        let outcome = crate::platform::future::with_timeout_ms(rpc, RPC_TIMEOUT_MS).await;
        let _ = crate::platform::future::with_timeout_ms(ws.close(None), 1_000).await;
        match outcome {
            Ok(res) => res,
            Err(_) => Err(BchError::Transport(
                "Fulcrum SPV header cross-check timed out".into(),
            )),
        }
    }

    /// Ephemeral Electrum 1.4 checkpoint cross-check (`blockchain.block.header(cp_height, cp_height)`)
    /// over an independent WSS connection honoring Tor / SOCKS5h fail-closed settings.
    pub async fn fetch_checkpoint_ephemeral(
        ws_url: &str,
        cp_height: u64,
    ) -> BchResult<(BlockHeaderInfo, String)> {
        let (target_host, target_port, is_onion) = extract_ws_target(ws_url)?;

        let proxy = active_socks5_proxy();
        match proxy {
            Socks5ProxyTarget::FailedClosed(reason) => Err(BchError::Transport(format!(
                "Fulcrum WSS blocked (proxy failed closed): {reason}"
            ))),
            Socks5ProxyTarget::NonSocksProxy => Err(BchError::Transport(
                "Fulcrum WSS requires a SOCKS5h/Tor proxy when proxy mode is enabled".into(),
            )),
            Socks5ProxyTarget::Socks5h {
                host,
                port,
                username,
                password,
                onion_only,
            } if !onion_only || is_onion => {
                let connect_fut = async {
                    let tcp = connect_socks5h_tcp(
                        &host,
                        port,
                        username.as_deref(),
                        password.as_deref(),
                        &target_host,
                        target_port,
                    )
                    .await?;
                    let (ws, _) = tokio_tungstenite::client_async_tls(ws_url, tcp)
                        .await
                        .map_err(|e| {
                            BchError::Transport(format!("Fulcrum TLS over SOCKS5h failed: {e}"))
                        })?;
                    Ok::<_, BchError>(ws)
                };
                let ws =
                    crate::platform::future::with_timeout_ms(connect_fut, WS_CONNECT_TIMEOUT_MS)
                        .await
                        .map_err(|_| {
                            BchError::Transport(
                                "Fulcrum SOCKS5h checkpoint cross-check timed out".into(),
                            )
                        })??;
                exchange_ephemeral_checkpoint(ws, cp_height).await
            }
            Socks5ProxyTarget::Direct | Socks5ProxyTarget::Socks5h { .. } => {
                if is_onion {
                    return Err(BchError::Transport(
                        "Cannot connect to .onion Fulcrum server without Tor/SOCKS5 proxy".into(),
                    ));
                }
                let connect_fut = async {
                    let (ws, _) = tokio_tungstenite::connect_async(ws_url)
                        .await
                        .map_err(|e| {
                            BchError::Transport(format!("Fulcrum WSS connect failed: {e}"))
                        })?;
                    Ok::<_, BchError>(ws)
                };
                let ws =
                    crate::platform::future::with_timeout_ms(connect_fut, WS_CONNECT_TIMEOUT_MS)
                        .await
                        .map_err(|_| {
                            BchError::Transport(
                                "Fulcrum WSS checkpoint cross-check timed out".into(),
                            )
                        })??;
                exchange_ephemeral_checkpoint(ws, cp_height).await
            }
        }
    }

    async fn exchange_ephemeral_checkpoint<S>(
        mut ws: tokio_tungstenite::WebSocketStream<S>,
        cp_height: u64,
    ) -> BchResult<(BlockHeaderInfo, String)>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let rpc = async {
            let calls: [(u64, &str, Vec<Value>); 3] = [
                (
                    1,
                    "server.version",
                    vec![json!("nostr.blue"), json!(["1.4", "1.5.2"])],
                ),
                (
                    2,
                    "blockchain.block.header",
                    vec![json!(BCH_CHECKPOINT_HEIGHT)],
                ),
                (
                    3,
                    "blockchain.block.header",
                    vec![json!(cp_height), json!(cp_height)],
                ),
            ];
            let mut results: HashMap<u64, Value> = HashMap::with_capacity(3);
            for (id, method, params) in calls {
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params,
                })
                .to_string();
                ws.send(Message::Text(payload.into()))
                    .await
                    .map_err(|e| {
                        BchError::Transport(format!(
                            "Fulcrum checkpoint cross-check send failed: {e}"
                        ))
                    })?;
                loop {
                    match ws.next().await {
                        Some(Ok(Message::Text(txt))) => {
                            let Ok(val) = serde_json::from_str::<Value>(txt.as_str()) else {
                                continue;
                            };
                            if val.get("id").and_then(Value::as_u64) != Some(id) {
                                continue;
                            }
                            if let Some(err) = val.get("error")
                                && !err.is_null()
                            {
                                let code = err.get("code").and_then(Value::as_i64);
                                let message = err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .unwrap_or_else(|| err.to_string());
                                return Err(BchError::Electrum {
                                    method: method.into(),
                                    code,
                                    message,
                                });
                            }
                            results.insert(id, val.get("result").cloned().unwrap_or(Value::Null));
                            break;
                        }
                        Some(Ok(Message::Ping(data))) => {
                            let _ = ws.send(Message::Pong(data)).await;
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                            return Err(BchError::Transport(
                                "Fulcrum checkpoint cross-check socket closed unexpectedly".into(),
                            ));
                        }
                        _ => {}
                    }
                }
            }
            let cp_hex = results.get(&2).and_then(Value::as_str).ok_or_else(|| {
                BchError::CheckpointMismatch(
                    "secondary server returned non-string checkpoint header".into(),
                )
            })?;
            let cp_info = decode_block_header_for_network(
                BchNetwork::Mainnet,
                BCH_CHECKPOINT_HEIGHT,
                cp_hex,
            )?;
            if cp_info.block_hash != nostrblue_bch::BCH_CHECKPOINT_HASH {
                return Err(BchError::CheckpointMismatch(format!(
                    "secondary server height {BCH_CHECKPOINT_HEIGHT} hash {} != expected BCH mainnet {}",
                    cp_info.block_hash,
                    nostrblue_bch::BCH_CHECKPOINT_HASH
                )));
            }
            let obj = results.get(&3).ok_or_else(|| BchError::Electrum {
                method: "blockchain.block.header".into(),
                code: None,
                message: "secondary server returned empty checkpoint object".into(),
            })?;
            let header_hex = obj
                .get("header")
                .and_then(Value::as_str)
                .ok_or_else(|| BchError::Electrum {
                    method: "blockchain.block.header".into(),
                    code: None,
                    message: "secondary server missing checkpoint header hex".into(),
                })?;
            let root_hex = obj
                .get("root")
                .and_then(Value::as_str)
                .ok_or_else(|| BchError::Electrum {
                    method: "blockchain.block.header".into(),
                    code: None,
                    message: "secondary server missing checkpoint Merkle root".into(),
                })?
                .trim()
                .to_ascii_lowercase();
            let hdr_info =
                decode_block_header_for_network(BchNetwork::Mainnet, cp_height, header_hex)?;
            Ok((hdr_info, root_hex))
        };

        let outcome = crate::platform::future::with_timeout_ms(rpc, RPC_TIMEOUT_MS).await;
        let _ = crate::platform::future::with_timeout_ms(ws.close(None), 1_000).await;
        match outcome {
            Ok(res) => res,
            Err(_) => Err(BchError::Transport(
                "Fulcrum SPV checkpoint cross-check timed out".into(),
            )),
        }
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
mod backend {
    use super::*;
    use std::cell::RefCell;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::JsCast;
    use web_sys::{CloseEvent, ErrorEvent, MessageEvent, WebSocket};

    #[allow(dead_code)]
    struct ActiveWebSocket {
        ws_gen: u64,
        socket: WebSocket,
        _onopen: Closure<dyn FnMut(web_sys::Event)>,
        _onmessage: Closure<dyn FnMut(MessageEvent)>,
        _onerror: Closure<dyn FnMut(ErrorEvent)>,
        _onclose: Closure<dyn FnMut(CloseEvent)>,
    }

    thread_local! {
        static ACTIVE_WEB_WS: RefCell<Option<ActiveWebSocket>> = const { RefCell::new(None) };
    }

    fn close_web_socket(expected_gen: Option<u64>) {
        let prev = ACTIVE_WEB_WS.with(|cell| {
            let mut slot = cell.borrow_mut();
            let should_take = match (expected_gen, slot.as_ref()) {
                (Some(expected), Some(active)) => active.ws_gen == expected,
                (None, Some(_)) => true,
                _ => false,
            };
            if should_take {
                slot.take()
            } else {
                None
            }
        });
        if let Some(active) = prev {
            active.socket.set_onopen(None);
            active.socket.set_onmessage(None);
            active.socket.set_onerror(None);
            active.socket.set_onclose(None);
            let _ = active.socket.close();
            wasm_bindgen_futures::spawn_local(async move {
                drop(active);
            });
        }
    }

    pub async fn connect(
        ws_url: &str,
        use_curated_pool: bool,
        session_gen: u64,
        ws_gen: u64,
    ) -> BchResult<(FulcrumWssTransport, BchTransportMode)> {
        close_web_socket(None);
        let ws = WebSocket::new(ws_url)
            .map_err(|_| BchError::Transport(format!("Failed to open browser WebSocket to {ws_url}")))?;

        let (open_tx, open_rx) = oneshot::channel::<Result<(), String>>();
        let open_tx_cell = Arc::new(StdMutex::new(Some(open_tx)));
        let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<Option<String>>();

        let open_tx_ok = open_tx_cell.clone();
        let onopen = Closure::wrap(Box::new(move |_ev: web_sys::Event| {
            if let Some(tx) = open_tx_ok.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(Ok(()));
            }
        }) as Box<dyn FnMut(web_sys::Event)>);

        let msg_tx_in = msg_tx.clone();
        let onmessage = Closure::wrap(Box::new(move |ev: MessageEvent| {
            if let Some(txt) = ev.data().as_string() {
                let _ = msg_tx_in.send(Some(txt));
            }
        }) as Box<dyn FnMut(MessageEvent)>);

        let open_tx_err = open_tx_cell.clone();
        let msg_tx_err = msg_tx.clone();
        let onerror = Closure::wrap(Box::new(move |_ev: ErrorEvent| {
            if let Some(tx) = open_tx_err.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(Err("Browser WebSocket error".into()));
            }
            let _ = msg_tx_err.send(None);
        }) as Box<dyn FnMut(ErrorEvent)>);

        let open_tx_close = open_tx_cell;
        let onclose = Closure::wrap(Box::new(move |_ev: CloseEvent| {
            if let Some(tx) = open_tx_close.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(Err("Browser WebSocket closed before open".into()));
            }
            let _ = msg_tx.send(None);
        }) as Box<dyn FnMut(CloseEvent)>);

        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
        ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        ACTIVE_WEB_WS.with(|cell| {
            *cell.borrow_mut() = Some(ActiveWebSocket {
                ws_gen,
                socket: ws.clone(),
                _onopen: onopen,
                _onmessage: onmessage,
                _onerror: onerror,
                _onclose: onclose,
            });
        });

        match crate::platform::future::with_timeout_ms(open_rx, WS_CONNECT_TIMEOUT_MS).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => {
                close_web_socket(Some(ws_gen));
                return Err(BchError::Transport(e));
            }
            _ => {
                close_web_socket(Some(ws_gen));
                return Err(BchError::Transport("Browser WebSocket open timed out".into()));
            }
        }

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<FulcrumCmd>();
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let handshake = Arc::new(StdMutex::new(None));
        let transport = FulcrumWssTransport {
            server_url: ws_url.to_string(),
            use_curated_pool,
            handshake: handshake.clone(),
            tx: cmd_tx,
            alive: alive.clone(),
        };

        let alive_pump = alive.clone();
        let server_url_pump = ws_url.to_string();
        wasm_bindgen_futures::spawn_local(async move {
            use futures::FutureExt;
            let mut pending: HashMap<u64, oneshot::Sender<BchResult<Value>>> = HashMap::new();
            let mut sub_pending: HashMap<u64, String> = HashMap::new();
            let mut dsp_sub_pending: HashMap<u64, String> = HashMap::new();
            let mut subscribed_set: HashSet<String> = HashSet::new();
            let mut subscribed_dsproofs: HashSet<String> = HashSet::new();
            let mut pending_ping_id: Option<u64> = None;
            let mut scripthash_statuses: HashMap<String, Option<String>> = HashMap::new();
            let mut deliberate_close = false;

            'pump: loop {
                if !auth_store::session_current(session_gen)
                    || FULCRUM_GEN.load(Ordering::SeqCst) != ws_gen
                {
                    deliberate_close = true;
                    break 'pump;
                }
                let cmd_fut = cmd_rx.recv().fuse();
                let msg_fut = msg_rx.recv().fuse();
                let ping_fut = crate::platform::timer::sleep_ms(WS_PING_INTERVAL_MS).fuse();
                futures::pin_mut!(cmd_fut, msg_fut, ping_fut);
                futures::select! {
                    cmd = cmd_fut => {
                        match cmd {
                            Some(FulcrumCmd::Call { id, payload, reply }) => {
                                pending.insert(id, reply);
                                if ws.send_with_str(&payload).is_err() {
                                    break 'pump;
                                }
                            }
                            Some(FulcrumCmd::SubscribeScripthashes(shs)) => {
                                let supports_unsub = handshake
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .as_ref()
                                    .is_some_and(FulcrumHandshake::supports_scripthash_unsubscribe);
                                let delta = build_delta_scripthash_payloads(
                                    &shs,
                                    &mut subscribed_set,
                                    &mut scripthash_statuses,
                                    supports_unsub,
                                );
                                for payload in delta.unsubscribes {
                                    if ws.send_with_str(&payload).is_err() {
                                        break 'pump;
                                    }
                                }
                                for (id, norm_sh, payload) in delta.subscribes {
                                    sub_pending.insert(id, norm_sh);
                                    if ws.send_with_str(&payload).is_err() {
                                        break 'pump;
                                    }
                                }
                            }
                            Some(FulcrumCmd::SubscribeDsProofs(txids)) => {
                                let supports_dsproof = handshake
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .as_ref()
                                    .is_some_and(FulcrumHandshake::supports_dsproof_subscriptions);
                                let delta = build_delta_dsproof_payloads(
                                    &txids,
                                    &mut subscribed_dsproofs,
                                    supports_dsproof,
                                );
                                for payload in delta.unsubscribes {
                                    if ws.send_with_str(&payload).is_err() {
                                        break 'pump;
                                    }
                                }
                                for (id, norm_txid, payload) in delta.subscribes {
                                    dsp_sub_pending.insert(id, norm_txid);
                                    if ws.send_with_str(&payload).is_err() {
                                        break 'pump;
                                    }
                                }
                            }
                            Some(FulcrumCmd::Close) | None => {
                                deliberate_close = true;
                                break 'pump;
                            }
                        }
                    }
                    msg = msg_fut => {
                        match msg {
                            Some(Some(txt)) => {
                                dispatch_incoming_frame(
                                    &txt,
                                    &mut pending,
                                    &mut sub_pending,
                                    &mut dsp_sub_pending,
                                    &mut subscribed_set,
                                    &mut subscribed_dsproofs,
                                    &mut pending_ping_id,
                                    &mut scripthash_statuses,
                                    &handshake,
                                );
                            }
                            Some(None) | None => break 'pump,
                        }
                    }
                    _ = ping_fut => {
                        if pending_ping_id.is_some() {
                            log::warn!("Fulcrum browser WSS ping watchdog expired for {server_url_pump}");
                            break 'pump;
                        }
                        if ws.ready_state() == WebSocket::OPEN {
                            let (ping_id, payload) = build_ping_payload();
                            pending_ping_id = Some(ping_id);
                            if ws.send_with_str(&payload).is_err() {
                                break 'pump;
                            }
                        } else {
                            break 'pump;
                        }
                    }
                }
            }
            alive_pump.store(false, Ordering::SeqCst);
            close_web_socket(Some(ws_gen));
            for (_, tx) in pending.drain() {
                let _ = tx.send(Err(BchError::Transport("Fulcrum browser WSS closed".into())));
            }
            if !deliberate_close
                && auth_store::session_current(session_gen)
                && FULCRUM_GEN.load(Ordering::SeqCst) == ws_gen
            {
                evict_dead_transport(&server_url_pump, true);
            }
        });

        Ok((transport, BchTransportMode::LiveWebSocket))
    }

    #[allow(dead_code)]
    struct EphemeralWsInner {
        socket: WebSocket,
        _onopen: Closure<dyn FnMut(web_sys::Event)>,
        _onmessage: Closure<dyn FnMut(MessageEvent)>,
        _onerror: Closure<dyn FnMut(ErrorEvent)>,
        _onclose: Closure<dyn FnMut(CloseEvent)>,
    }

    struct EphemeralWsGuard(Option<EphemeralWsInner>);

    impl Drop for EphemeralWsGuard {
        fn drop(&mut self) {
            if let Some(inner) = self.0.take() {
                inner.socket.set_onopen(None);
                inner.socket.set_onmessage(None);
                inner.socket.set_onerror(None);
                inner.socket.set_onclose(None);
                let _ = inner.socket.close();
                wasm_bindgen_futures::spawn_local(async move {
                    drop(inner);
                });
            }
        }
    }

    pub async fn fetch_single_header_ephemeral(
        ws_url: &str,
        height: u64,
    ) -> BchResult<BlockHeaderInfo> {
        let ws = WebSocket::new(ws_url).map_err(|_| {
            BchError::Transport(format!("Failed to open cross-check WebSocket to {ws_url}"))
        })?;
        let (open_tx, open_rx) = oneshot::channel::<Result<(), String>>();
        let open_tx_cell = Arc::new(StdMutex::new(Some(open_tx)));
        let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<Option<String>>();

        let open_tx_ok = open_tx_cell.clone();
        let onopen = Closure::wrap(Box::new(move |_ev: web_sys::Event| {
            if let Some(tx) = open_tx_ok.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(Ok(()));
            }
        }) as Box<dyn FnMut(web_sys::Event)>);

        let msg_tx_in = msg_tx.clone();
        let onmessage = Closure::wrap(Box::new(move |ev: MessageEvent| {
            if let Some(txt) = ev.data().as_string() {
                let _ = msg_tx_in.send(Some(txt));
            }
        }) as Box<dyn FnMut(MessageEvent)>);

        let open_tx_err = open_tx_cell.clone();
        let msg_tx_err = msg_tx.clone();
        let onerror = Closure::wrap(Box::new(move |_ev: ErrorEvent| {
            if let Some(tx) = open_tx_err.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(Err("Browser cross-check WebSocket error".into()));
            }
            let _ = msg_tx_err.send(None);
        }) as Box<dyn FnMut(ErrorEvent)>);

        let open_tx_close = open_tx_cell;
        let onclose = Closure::wrap(Box::new(move |_ev: CloseEvent| {
            if let Some(tx) = open_tx_close.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(Err("Browser cross-check WebSocket closed before open".into()));
            }
            let _ = msg_tx.send(None);
        }) as Box<dyn FnMut(CloseEvent)>);

        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
        ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        let _guard = EphemeralWsGuard(Some(EphemeralWsInner {
            socket: ws.clone(),
            _onopen: onopen,
            _onmessage: onmessage,
            _onerror: onerror,
            _onclose: onclose,
        }));

        match crate::platform::future::with_timeout_ms(open_rx, WS_CONNECT_TIMEOUT_MS).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => return Err(BchError::Transport(e)),
            _ => {
                return Err(BchError::Transport(
                    "Browser cross-check WebSocket open timed out".into(),
                ));
            }
        }

        let rpc = async {
            let calls: [(u64, &str, Vec<Value>); 3] = [
                (
                    1,
                    "server.version",
                    vec![json!("nostr.blue"), json!(["1.4", "1.5.2"])],
                ),
                (
                    2,
                    "blockchain.block.header",
                    vec![json!(BCH_CHECKPOINT_HEIGHT)],
                ),
                (3, "blockchain.block.header", vec![json!(height)]),
            ];
            let mut results: HashMap<u64, Value> = HashMap::with_capacity(3);
            for (id, method, params) in calls {
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params,
                })
                .to_string();
                ws.send_with_str(&payload)
                    .map_err(|_| BchError::Transport("Fulcrum cross-check send failed".into()))?;
                loop {
                    match msg_rx.recv().await {
                        Some(Some(txt)) => {
                            let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                                continue;
                            };
                            if val.get("id").and_then(Value::as_u64) != Some(id) {
                                continue;
                            }
                            if let Some(err) = val.get("error")
                                && !err.is_null()
                            {
                                let code = err.get("code").and_then(Value::as_i64);
                                let message = err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .unwrap_or_else(|| err.to_string());
                                return Err(BchError::Electrum {
                                    method: method.into(),
                                    code,
                                    message,
                                });
                            }
                            results.insert(id, val.get("result").cloned().unwrap_or(Value::Null));
                            break;
                        }
                        Some(None) | None => {
                            return Err(BchError::Transport(
                                "Fulcrum cross-check WebSocket closed unexpectedly".into(),
                            ));
                        }
                    }
                }
            }
            let cp_hex = results.get(&2).and_then(Value::as_str).ok_or_else(|| {
                BchError::CheckpointMismatch(
                    "secondary server returned non-string checkpoint header".into(),
                )
            })?;
            let cp_info = decode_block_header_for_network(
                BchNetwork::Mainnet,
                BCH_CHECKPOINT_HEIGHT,
                cp_hex,
            )?;
            if cp_info.block_hash != nostrblue_bch::BCH_CHECKPOINT_HASH {
                return Err(BchError::CheckpointMismatch(format!(
                    "secondary server height {BCH_CHECKPOINT_HEIGHT} hash {} != expected BCH mainnet {}",
                    cp_info.block_hash,
                    nostrblue_bch::BCH_CHECKPOINT_HASH
                )));
            }
            let target_hex = results.get(&3).and_then(Value::as_str).ok_or_else(|| {
                BchError::Electrum {
                    method: "blockchain.block.header".into(),
                    code: None,
                    message: "secondary server returned non-string block header".into(),
                }
            })?;
            decode_block_header_for_network(BchNetwork::Mainnet, height, target_hex)
        };

        match crate::platform::future::with_timeout_ms(rpc, RPC_TIMEOUT_MS).await {
            Ok(res) => res,
            Err(_) => Err(BchError::Transport(
                "Fulcrum SPV header cross-check timed out".into(),
            )),
        }
    }

    pub async fn fetch_checkpoint_ephemeral(
        ws_url: &str,
        cp_height: u64,
    ) -> BchResult<(BlockHeaderInfo, String)> {
        let ws = WebSocket::new(ws_url).map_err(|_| {
            BchError::Transport(format!(
                "Failed to open checkpoint cross-check WebSocket to {ws_url}"
            ))
        })?;
        let (open_tx, open_rx) = oneshot::channel::<Result<(), String>>();
        let open_tx_cell = Arc::new(StdMutex::new(Some(open_tx)));
        let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<Option<String>>();

        let open_tx_ok = open_tx_cell.clone();
        let onopen = Closure::wrap(Box::new(move |_ev: web_sys::Event| {
            if let Some(tx) = open_tx_ok.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(Ok(()));
            }
        }) as Box<dyn FnMut(web_sys::Event)>);

        let msg_tx_in = msg_tx.clone();
        let onmessage = Closure::wrap(Box::new(move |ev: MessageEvent| {
            if let Some(txt) = ev.data().as_string() {
                let _ = msg_tx_in.send(Some(txt));
            }
        }) as Box<dyn FnMut(MessageEvent)>);

        let open_tx_err = open_tx_cell.clone();
        let msg_tx_err = msg_tx.clone();
        let onerror = Closure::wrap(Box::new(move |_ev: ErrorEvent| {
            if let Some(tx) = open_tx_err.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(Err("Browser checkpoint cross-check WebSocket error".into()));
            }
            let _ = msg_tx_err.send(None);
        }) as Box<dyn FnMut(ErrorEvent)>);

        let open_tx_close = open_tx_cell;
        let onclose = Closure::wrap(Box::new(move |_ev: CloseEvent| {
            if let Some(tx) = open_tx_close
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                let _ = tx.send(Err(
                    "Browser checkpoint cross-check WebSocket closed before open".into(),
                ));
            }
            let _ = msg_tx.send(None);
        }) as Box<dyn FnMut(CloseEvent)>);

        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
        ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        let _guard = EphemeralWsGuard(Some(EphemeralWsInner {
            socket: ws.clone(),
            _onopen: onopen,
            _onmessage: onmessage,
            _onerror: onerror,
            _onclose: onclose,
        }));

        match crate::platform::future::with_timeout_ms(open_rx, WS_CONNECT_TIMEOUT_MS).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => return Err(BchError::Transport(e)),
            _ => {
                return Err(BchError::Transport(
                    "Browser checkpoint cross-check WebSocket open timed out".into(),
                ));
            }
        }

        let rpc = async {
            let calls: [(u64, &str, Vec<Value>); 3] = [
                (
                    1,
                    "server.version",
                    vec![json!("nostr.blue"), json!(["1.4", "1.5.2"])],
                ),
                (
                    2,
                    "blockchain.block.header",
                    vec![json!(BCH_CHECKPOINT_HEIGHT)],
                ),
                (
                    3,
                    "blockchain.block.header",
                    vec![json!(cp_height), json!(cp_height)],
                ),
            ];
            let mut results: HashMap<u64, Value> = HashMap::with_capacity(3);
            for (id, method, params) in calls {
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params,
                })
                .to_string();
                ws.send_with_str(&payload).map_err(|_| {
                    BchError::Transport("Fulcrum checkpoint cross-check send failed".into())
                })?;
                loop {
                    match msg_rx.recv().await {
                        Some(Some(txt)) => {
                            let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                                continue;
                            };
                            if val.get("id").and_then(Value::as_u64) != Some(id) {
                                continue;
                            }
                            if let Some(err) = val.get("error")
                                && !err.is_null()
                            {
                                let code = err.get("code").and_then(Value::as_i64);
                                let message = err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .unwrap_or_else(|| err.to_string());
                                return Err(BchError::Electrum {
                                    method: method.into(),
                                    code,
                                    message,
                                });
                            }
                            results.insert(id, val.get("result").cloned().unwrap_or(Value::Null));
                            break;
                        }
                        Some(None) | None => {
                            return Err(BchError::Transport(
                                "Fulcrum checkpoint cross-check WebSocket closed unexpectedly"
                                    .into(),
                            ));
                        }
                    }
                }
            }
            let cp_hex = results.get(&2).and_then(Value::as_str).ok_or_else(|| {
                BchError::CheckpointMismatch(
                    "secondary server returned non-string checkpoint header".into(),
                )
            })?;
            let cp_info = decode_block_header_for_network(
                BchNetwork::Mainnet,
                BCH_CHECKPOINT_HEIGHT,
                cp_hex,
            )?;
            if cp_info.block_hash != nostrblue_bch::BCH_CHECKPOINT_HASH {
                return Err(BchError::CheckpointMismatch(format!(
                    "secondary server height {BCH_CHECKPOINT_HEIGHT} hash {} != expected BCH mainnet {}",
                    cp_info.block_hash,
                    nostrblue_bch::BCH_CHECKPOINT_HASH
                )));
            }
            let obj = results.get(&3).ok_or_else(|| BchError::Electrum {
                method: "blockchain.block.header".into(),
                code: None,
                message: "secondary server returned empty checkpoint object".into(),
            })?;
            let header_hex = obj
                .get("header")
                .and_then(Value::as_str)
                .ok_or_else(|| BchError::Electrum {
                    method: "blockchain.block.header".into(),
                    code: None,
                    message: "secondary server missing checkpoint header hex".into(),
                })?;
            let root_hex = obj
                .get("root")
                .and_then(Value::as_str)
                .ok_or_else(|| BchError::Electrum {
                    method: "blockchain.block.header".into(),
                    code: None,
                    message: "secondary server missing checkpoint Merkle root".into(),
                })?
                .trim()
                .to_ascii_lowercase();
            let hdr_info =
                decode_block_header_for_network(BchNetwork::Mainnet, cp_height, header_hex)?;
            Ok((hdr_info, root_hex))
        };

        match crate::platform::future::with_timeout_ms(rpc, RPC_TIMEOUT_MS).await {
            Ok(res) => res,
            Err(_) => Err(BchError::Transport(
                "Fulcrum SPV checkpoint cross-check timed out".into(),
            )),
        }
    }
}

#[cfg(all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))))]
mod backend {
    use super::*;

    pub async fn connect(
        _ws_url: &str,
        _use_curated_pool: bool,
        _session_gen: u64,
        _ws_gen: u64,
    ) -> BchResult<(FulcrumWssTransport, BchTransportMode)> {
        Err(BchError::Transport(
            "Fulcrum WebSocket transport requires wasm32 browser or native bch_native target".into(),
        ))
    }

    pub async fn fetch_single_header_ephemeral(
        _ws_url: &str,
        _height: u64,
    ) -> BchResult<BlockHeaderInfo> {
        Err(BchError::Transport(
            "Fulcrum WebSocket transport requires wasm32 browser or native bch_native target".into(),
        ))
    }

    pub async fn fetch_checkpoint_ephemeral(
        _ws_url: &str,
        _cp_height: u64,
    ) -> BchResult<(BlockHeaderInfo, String)> {
        Err(BchError::Transport(
            "Fulcrum WebSocket transport requires wasm32 browser or native bch_native target".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_fulcrum_server_is_strictly_isolated_from_public_pool() {
        let custom = "wss://my-private-fulcrum.local:50004";
        let list = candidate_fulcrum_servers(Some(custom));
        assert_eq!(list, vec![custom.to_string()]);
        for pub_srv in CURATED_FULCRUM_MAINNET_SERVERS {
            assert!(
                !list.iter().any(|u| u.eq_ignore_ascii_case(pub_srv)),
                "custom server list must never append public clearnet server {pub_srv}"
            );
        }

        let onion = "ws://examplefulcrumonionaddress.onion:50004";
        assert_eq!(
            candidate_fulcrum_servers(Some(onion)),
            vec![onion.to_string()]
        );

        // Invalid custom server scheme MUST fail closed rather than silently leaking to clearnet.
        assert!(candidate_fulcrum_servers(Some("https://bad-scheme.example")).is_empty());

        // None or whitespace-only falls back to the full curated pool.
        let default_list = candidate_fulcrum_servers(None);
        assert_eq!(default_list.len(), CURATED_FULCRUM_MAINNET_SERVERS.len());
        let blank_list = candidate_fulcrum_servers(Some("   "));
        assert_eq!(blank_list.len(), CURATED_FULCRUM_MAINNET_SERVERS.len());
    }

    #[test]
    fn delta_scripthash_payloads_subscribe_and_prune_stale_on_1_4_2_plus() {
        let sh_a = "aa".repeat(32);
        let sh_b = "bb".repeat(32);
        let sh_c = "cc".repeat(32);
        let mut subscribed = HashSet::new();
        let mut statuses = HashMap::new();

        // First batch subscribes sh_a and sh_b (deduping uppercase/invalid entries).
        let d1 = build_delta_scripthash_payloads(
            &[sh_a.to_uppercase(), sh_b.clone(), sh_a.clone(), "not-hex".to_string()],
            &mut subscribed,
            &mut statuses,
            true,
        );
        assert!(d1.unsubscribes.is_empty());
        assert_eq!(d1.subscribes.len(), 2);
        statuses.insert(sh_a.clone(), Some("status_a".to_string()));
        statuses.insert(sh_b.clone(), Some("status_b".to_string()));

        // Next batch drops sh_a and adds sh_c -> emits unsubscribe for sh_a and subscribe for sh_c.
        let d2 = build_delta_scripthash_payloads(
            &[sh_b.clone(), sh_c.clone()],
            &mut subscribed,
            &mut statuses,
            true,
        );
        assert_eq!(d2.unsubscribes.len(), 1);
        let unsub_val: Value = serde_json::from_str(&d2.unsubscribes[0]).unwrap();
        assert_eq!(unsub_val["method"], "blockchain.scripthash.unsubscribe");
        assert_eq!(unsub_val["params"], json!([sh_a]));
        assert_eq!(d2.subscribes.len(), 1);
        assert_eq!(d2.subscribes[0].1, sh_c);
        assert!(!subscribed.contains(&sh_a));
        assert!(!statuses.contains_key(&sh_a));
        assert!(subscribed.contains(&sh_b));
        assert!(subscribed.contains(&sh_c));
    }

    #[test]
    fn delta_scripthash_payloads_respects_cap_without_unsubscribe_below_1_4_2() {
        let mut subscribed = HashSet::new();
        let mut statuses = HashMap::new();
        let first_100: Vec<String> = (0..100).map(|i| format!("{i:064x}")).collect();
        let d1 = build_delta_scripthash_payloads(&first_100, &mut subscribed, &mut statuses, false);
        assert_eq!(d1.subscribes.len(), MAX_SUBSCRIBED_SCRIPTHASHES);
        assert!(d1.unsubscribes.is_empty());

        // Without server unsubscribe support, new entries must NOT grow past MAX_SUBSCRIBED_SCRIPTHASHES.
        let next_batch = vec![format!("{:064x}", 999u32)];
        let d2 = build_delta_scripthash_payloads(&next_batch, &mut subscribed, &mut statuses, false);
        assert!(d2.unsubscribes.is_empty());
        assert!(d2.subscribes.is_empty());
        assert_eq!(subscribed.len(), MAX_SUBSCRIBED_SCRIPTHASHES);
    }

    #[test]
    fn delta_dsproof_payloads_subscribe_unsubscribe_and_gate_on_1_4_2() {
        let tx1 = "11".repeat(32);
        let tx2 = "22".repeat(32);
        let mut subscribed = HashSet::new();

        // Servers below Electrum Cash 1.4.2 receive zero DSProof subscribe/unsubscribe calls.
        let disabled = build_delta_dsproof_payloads(std::slice::from_ref(&tx1), &mut subscribed, false);
        assert!(disabled.subscribes.is_empty());
        assert!(disabled.unsubscribes.is_empty());
        assert!(subscribed.is_empty());

        // On >= 1.4.2, unconfirmed tx1 & tx2 are subscribed.
        let d1 = build_delta_dsproof_payloads(
            &[tx1.to_uppercase(), tx2.clone(), "bad".to_string()],
            &mut subscribed,
            true,
        );
        assert!(d1.unsubscribes.is_empty());
        assert_eq!(d1.subscribes.len(), 2);
        let sub_val: Value = serde_json::from_str(&d1.subscribes[0].2).unwrap();
        assert_eq!(sub_val["method"], "blockchain.transaction.dsproof.subscribe");
        assert_eq!(sub_val["params"], json!([tx1]));

        // Once tx1 confirms and leaves the unconfirmed set, only tx1 is unsubscribed.
        let d2 = build_delta_dsproof_payloads(std::slice::from_ref(&tx2), &mut subscribed, true);
        assert!(d2.subscribes.is_empty());
        assert_eq!(d2.unsubscribes.len(), 1);
        let unsub_val: Value = serde_json::from_str(&d2.unsubscribes[0]).unwrap();
        assert_eq!(unsub_val["method"], "blockchain.transaction.dsproof.unsubscribe");
        assert_eq!(unsub_val["params"], json!([tx1]));
        assert!(!subscribed.contains(&tx1));
        assert!(subscribed.contains(&tx2));

        // When all txs confirm, tx2 is unsubscribed too.
        let d3 = build_delta_dsproof_payloads(&[], &mut subscribed, true);
        assert_eq!(d3.unsubscribes.len(), 1);
        assert!(subscribed.is_empty());
    }

    #[test]
    fn dispatch_incoming_frame_emits_dsproof_alert_only_for_non_null_proofs_and_cleans_errors() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        register_push_channel(tx);

        let tx1 = "11".repeat(32);
        let tx2 = "22".repeat(32);
        let tx3 = "33".repeat(32);
        let mut pending = HashMap::new();
        let mut sub_pending = HashMap::new();
        let mut dsp_sub_pending = HashMap::new();
        let mut subscribed_set = HashSet::new();
        let mut subscribed_dsproofs: HashSet<String> =
            [tx1.clone(), tx2.clone(), tx3.clone()].into_iter().collect();
        let mut pending_ping_id = None;
        let mut scripthash_statuses = HashMap::new();
        let handshake = Arc::new(StdMutex::new(None));

        // 1. Initial subscribe response with `result: null` -> no alert, stays subscribed.
        dsp_sub_pending.insert(10, tx1.clone());
        dispatch_incoming_frame(
            r#"{"jsonrpc":"2.0","id":10,"result":null}"#,
            &mut pending,
            &mut sub_pending,
            &mut dsp_sub_pending,
            &mut subscribed_set,
            &mut subscribed_dsproofs,
            &mut pending_ping_id,
            &mut scripthash_statuses,
            &handshake,
        );
        assert!(rx.try_recv().is_err());
        assert!(subscribed_dsproofs.contains(&tx1));

        // 2. Initial subscribe response with non-null DSProof object -> emits DsProofAlert!
        dsp_sub_pending.insert(11, tx2.clone());
        dispatch_incoming_frame(
            r#"{"jsonrpc":"2.0","id":11,"result":{"dspid":"deadbeef","txid":"2222"}}"#,
            &mut pending,
            &mut sub_pending,
            &mut dsp_sub_pending,
            &mut subscribed_set,
            &mut subscribed_dsproofs,
            &mut pending_ping_id,
            &mut scripthash_statuses,
            &handshake,
        );
        assert_eq!(rx.try_recv().ok(), Some(FulcrumPushEvent::DsProofAlert));

        // 3. Initial subscribe error -> removes tx3 from subscribed_dsproofs and emits no alert.
        dsp_sub_pending.insert(12, tx3.clone());
        dispatch_incoming_frame(
            r#"{"jsonrpc":"2.0","id":12,"error":{"code":-32601,"message":"unknown method"}}"#,
            &mut pending,
            &mut sub_pending,
            &mut dsp_sub_pending,
            &mut subscribed_set,
            &mut subscribed_dsproofs,
            &mut pending_ping_id,
            &mut scripthash_statuses,
            &handshake,
        );
        assert!(rx.try_recv().is_err());
        assert!(!subscribed_dsproofs.contains(&tx3));

        // 4. Push with `[tx1, null]` (cleared/confirmed) -> no spurious alert.
        dispatch_incoming_frame(
            r#"{"jsonrpc":"2.0","method":"blockchain.transaction.dsproof.subscribe","params":["11",null]}"#,
            &mut pending,
            &mut sub_pending,
            &mut dsp_sub_pending,
            &mut subscribed_set,
            &mut subscribed_dsproofs,
            &mut pending_ping_id,
            &mut scripthash_statuses,
            &handshake,
        );
        assert!(rx.try_recv().is_err());

        // 5. Push with `[tx1, {"dspid": ...}]` -> emits DsProofAlert!
        dispatch_incoming_frame(
            r#"{"jsonrpc":"2.0","method":"blockchain.transaction.dsproof.subscribe","params":["11",{"dspid":"abcd"}]}"#,
            &mut pending,
            &mut sub_pending,
            &mut dsp_sub_pending,
            &mut subscribed_set,
            &mut subscribed_dsproofs,
            &mut pending_ping_id,
            &mut scripthash_statuses,
            &handshake,
        );
        assert_eq!(rx.try_recv().ok(), Some(FulcrumPushEvent::DsProofAlert));

        // Clean up global push channel for test isolation.
        *PUSH_EVENT_TX.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
