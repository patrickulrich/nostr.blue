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
    BchError, BchFulcrumTransport, BchNetwork, BchResult, BchRpcRequest, FulcrumClient,
    FulcrumHandshake, CURATED_FULCRUM_MAINNET_SERVERS,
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
    Close,
}

/// Live handle to one active Fulcrum WSS session implementing [`BchFulcrumTransport`].
#[derive(Clone)]
pub struct FulcrumWssTransport {
    server_url: String,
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

    fn server_url(&self) -> &str {
        &self.server_url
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
    NewTipHeight(u64),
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

/// Build the candidate server list: user's custom WSS server first (if valid), then curated pool,
/// with recently failed servers deprioritized behind healthy servers during their cooldown window.
pub fn candidate_fulcrum_servers(custom_server: Option<&str>) -> Vec<String> {
    let mut servers = Vec::with_capacity(CURATED_FULCRUM_MAINNET_SERVERS.len() + 1);
    if let Some(custom) = custom_server.map(str::trim).filter(|s| !s.is_empty())
        && (custom.starts_with("wss://") || custom.starts_with("ws://"))
    {
        servers.push(custom.to_string());
    }
    for &srv in CURATED_FULCRUM_MAINNET_SERVERS {
        if !servers.iter().any(|s| s.eq_ignore_ascii_case(srv)) {
            servers.push(srv.to_string());
        }
    }
    let now = crate::platform::timestamp::now_secs();
    let (mut healthy, mut cooled): (Vec<String>, Vec<String>) = servers
        .into_iter()
        .partition(|url| !is_server_in_cooldown(url, now));
    healthy.append(&mut cooled);
    healthy
}

/// Acquire a healthy, checkpoint-verified persistent Fulcrum WSS transport, automatically
/// failing over across the curated server pool if needed.
pub async fn get_or_connect_transport(
    custom_server: Option<&str>,
) -> BchResult<FulcrumWssTransport> {
    let mut guard = ACTIVE_TRANSPORT.lock().await;
    if let Some(existing) = guard.as_ref()
        && existing.is_alive()
    {
        return Ok(existing.clone());
    }
    *guard = None;

    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET
            .resolve()
            .transport_mode()
            .set(BchTransportMode::Connecting);
    }

    let session_gen = auth_store::session_generation();
    let ws_gen = FULCRUM_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let servers = candidate_fulcrum_servers(custom_server);
    let mut last_err = BchError::Transport("no Fulcrum servers available".into());

    for url in servers {
        if !auth_store::session_current(session_gen)
            || FULCRUM_GEN.load(Ordering::SeqCst) != ws_gen
        {
            return Err(BchError::Transport("session changed during Fulcrum connect".into()));
        }
        match connect_and_verify_server(&url, session_gen, ws_gen).await {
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
    session_gen: u64,
    ws_gen: u64,
) -> BchResult<(FulcrumWssTransport, BchTransportMode)> {
    let (transport, mode) = backend::connect(url, session_gen, ws_gen).await?;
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
/// clears ping watchdog, records initial scripthash subscribe status hashes, or translates
/// Electrum push notifications into [`FulcrumPushEvent`].
#[cfg_attr(
    all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn dispatch_incoming_frame(
    text: &str,
    pending: &mut HashMap<u64, oneshot::Sender<BchResult<Value>>>,
    sub_pending: &mut HashMap<u64, String>,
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
            let height = params
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|o| o.get("height"))
                .and_then(Value::as_u64);
            if let Some(h) = height {
                if let Some(ref mut hs) = *handshake.lock().unwrap_or_else(|e| e.into_inner())
                    && h > hs.tip_height
                {
                    hs.tip_height = h;
                }
                emit_push(FulcrumPushEvent::NewTipHeight(h));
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
            emit_push(FulcrumPushEvent::DsProofAlert);
        }
        _ => {}
    }
}

#[cfg_attr(
    all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn build_delta_scripthash_sub_payloads(
    scripthashes: &[String],
    already_subscribed: &mut HashSet<String>,
) -> Vec<(u64, String, String)> {
    let mut out = Vec::new();
    for sh in scripthashes {
        let norm = sh.trim().to_ascii_lowercase();
        if norm.len() == 64 && already_subscribed.insert(norm.clone()) {
            let id = NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed);
            let payload = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "blockchain.scripthash.subscribe",
                "params": [norm]
            })
            .to_string();
            out.push((id, norm, payload));
        }
    }
    out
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
    use crate::platform::http::{active_socks5_proxy, Socks5ProxyTarget};
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    pub async fn connect(
        ws_url: &str,
        session_gen: u64,
        ws_gen: u64,
    ) -> BchResult<(FulcrumWssTransport, BchTransportMode)> {
        let parsed = reqwest::Url::parse(ws_url)
            .map_err(|e| BchError::Transport(format!("invalid Fulcrum URL: {e}")))?;
        let target_host = parsed.host_str().unwrap_or_default().to_string();
        let target_port = parsed.port_or_known_default().unwrap_or(50004);
        let is_onion = target_host.ends_with(".onion");

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<FulcrumCmd>();
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let handshake = Arc::new(StdMutex::new(None));
        let transport = FulcrumWssTransport {
            server_url: ws_url.to_string(),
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
                onion_only,
            } if !onion_only || is_onion => {
                let connect_fut = async {
                    let tcp = tokio_socks::tcp::Socks5Stream::connect(
                        (host.as_str(), port),
                        (target_host.as_str(), target_port),
                    )
                    .await
                    .map_err(|e| BchError::Transport(format!("SOCKS5h connect failed: {e}")))?
                    .into_inner();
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
            let mut subscribed_set: HashSet<String> = HashSet::new();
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
                                for (id, norm_sh, payload) in build_delta_scripthash_sub_payloads(&shs, &mut subscribed_set) {
                                    sub_pending.insert(id, norm_sh);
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
            let mut subscribed_set: HashSet<String> = HashSet::new();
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
                                for (id, norm_sh, payload) in build_delta_scripthash_sub_payloads(&shs, &mut subscribed_set) {
                                    sub_pending.insert(id, norm_sh);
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
}

#[cfg(all(not(feature = "bch_native"), not(all(feature = "web", target_arch = "wasm32"))))]
mod backend {
    use super::*;

    pub async fn connect(
        _ws_url: &str,
        _session_gen: u64,
        _ws_gen: u64,
    ) -> BchResult<(FulcrumWssTransport, BchTransportMode)> {
        Err(BchError::Transport(
            "Fulcrum WebSocket transport requires wasm32 browser or native bch_native target".into(),
        ))
    }
}
