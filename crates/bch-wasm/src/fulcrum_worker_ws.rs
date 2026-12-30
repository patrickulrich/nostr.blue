//! Web Worker Fulcrum Electrum Cash JSON-RPC 1.4/1.5 WebSocket multiplexer.
//!
//! Runs `web_sys::WebSocket` directly inside `/bch-worker.js` with 6-server
//! mainnet failover, block 792,772 SHA256d checkpoint verification, ping
//! watchdog, delta scripthash subscriptions, and push-event forwarding back
//! to the main UI thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use futures::FutureExt;
use js_sys::{Function, Promise, Reflect};
use nostrblue_bch::{
    BchError, BchFulcrumTransport, BchNetwork, BchResult, BchRpcRequest, FulcrumClient,
    FulcrumHandshake, CURATED_FULCRUM_MAINNET_SERVERS,
};
use nostrblue_protocol::bch_types::BchWorkerPushEvent;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{CloseEvent, ErrorEvent, MessageEvent, WebSocket};

const RPC_TIMEOUT_MS: u32 = 15_000;
const WS_CONNECT_TIMEOUT_MS: u32 = 10_000;
const WS_PING_INTERVAL_MS: u32 = 30_000;
const MAX_SUBSCRIBED_SCRIPTHASHES: usize = 100;
const SERVER_COOLDOWN_SECS: u64 = 120;

static NEXT_RPC_ID: AtomicU64 = AtomicU64::new(1);
static FULCRUM_GEN: AtomicU64 = AtomicU64::new(0);
static NEXT_WS_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_WS_ID: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static SERVER_COOLDOWNS: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
    static ACTIVE_WEB_WS: RefCell<Option<ActiveWebSocket>> = const { RefCell::new(None) };
    static ACTIVE_TRANSPORT: Arc<AsyncMutex<Option<WorkerFulcrumTransport>>> =
        Arc::new(AsyncMutex::new(None));
}

fn now_secs() -> u64 {
    (js_sys::Date::now() / 1000.0) as u64
}

struct TimeoutDropGuard {
    timer_id: Option<JsValue>,
}

impl TimeoutDropGuard {
    fn disarm(&mut self) {
        self.timer_id = None;
    }
}

impl Drop for TimeoutDropGuard {
    fn drop(&mut self) {
        if let Some(id) = self.timer_id.take() {
            let global = js_sys::global();
            if let Ok(clear_timeout) = Reflect::get(&global, &JsValue::from_str("clearTimeout"))
                && let Some(func) = clear_timeout.dyn_ref::<Function>()
            {
                let _ = func.call1(&global, &id);
            }
        }
    }
}

async fn sleep_ms(ms: u32) {
    let mut timer_id: Option<JsValue> = None;
    let promise = Promise::new(&mut |resolve, _reject| {
        let global = js_sys::global();
        if let Ok(set_timeout) = Reflect::get(&global, &JsValue::from_str("setTimeout"))
            && let Some(func) = set_timeout.dyn_ref::<Function>()
            && let Ok(id) = func.call2(&global, &resolve, &JsValue::from_f64(f64::from(ms)))
            && !id.is_null()
            && !id.is_undefined()
        {
            timer_id = Some(id);
        } else {
            let _ = resolve.call0(&JsValue::NULL);
        }
    });
    let mut guard = TimeoutDropGuard { timer_id };
    let _ = JsFuture::from(promise).await;
    guard.disarm();
}

async fn with_timeout_ms<F, T>(fut: F, ms: u32) -> Result<T, ()>
where
    F: std::future::Future<Output = T>,
{
    let work = fut.fuse();
    let timer = sleep_ms(ms).fuse();
    futures::pin_mut!(work, timer);
    futures::select! {
        val = work => Ok(val),
        _ = timer => Err(()),
    }
}

fn mark_server_unhealthy(url: &str) {
    let until = now_secs().saturating_add(SERVER_COOLDOWN_SECS);
    SERVER_COOLDOWNS.with(|m| {
        m.borrow_mut().insert(url.to_ascii_lowercase(), until);
    });
}

fn mark_server_healthy(url: &str) {
    SERVER_COOLDOWNS.with(|m| {
        m.borrow_mut().remove(&url.to_ascii_lowercase());
    });
}

fn is_server_in_cooldown(url: &str, now: u64) -> bool {
    SERVER_COOLDOWNS.with(|m| {
        m.borrow()
            .get(&url.to_ascii_lowercase())
            .is_some_and(|&until| now < until)
    })
}

fn active_transport_cell() -> Arc<AsyncMutex<Option<WorkerFulcrumTransport>>> {
    ACTIVE_TRANSPORT.with(Arc::clone)
}

#[allow(dead_code)]
struct ActiveWebSocket {
    ws_id: u64,
    socket: WebSocket,
    _onopen: Closure<dyn FnMut(web_sys::Event)>,
    _onmessage: Closure<dyn FnMut(MessageEvent)>,
    _onerror: Closure<dyn FnMut(ErrorEvent)>,
    _onclose: Closure<dyn FnMut(CloseEvent)>,
}

fn close_web_socket(expected_ws_id: Option<u64>) {
    let prev = ACTIVE_WEB_WS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let should_take = match (expected_ws_id, slot.as_ref()) {
            (Some(expected), Some(active)) => active.ws_id == expected,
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

enum FulcrumCmd {
    Call {
        id: u64,
        payload: String,
        reply: oneshot::Sender<BchResult<Value>>,
    },
    SubscribeScripthashes(Vec<String>),
    Close,
}

#[derive(Clone)]
pub struct WorkerFulcrumTransport {
    ws_id: u64,
    server_url: String,
    handshake: Arc<StdMutex<Option<FulcrumHandshake>>>,
    tx: mpsc::UnboundedSender<FulcrumCmd>,
    alive: Arc<AtomicBool>,
}

impl WorkerFulcrumTransport {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && !self.tx.is_closed()
    }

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

fn evict_dead_transport(server_url: &str, mark_unhealthy: bool) {
    if mark_unhealthy {
        mark_server_unhealthy(server_url);
    }
    let url_owned = server_url.to_string();
    let cell = active_transport_cell();
    if let Ok(mut guard) = cell.try_lock() {
        if guard
            .as_ref()
            .is_some_and(|t| t.server_url == url_owned && !t.is_alive())
        {
            *guard = None;
        }
    } else {
        wasm_bindgen_futures::spawn_local(async move {
            let mut guard = cell.lock().await;
            if guard
                .as_ref()
                .is_some_and(|t| t.server_url == url_owned && !t.is_alive())
            {
                *guard = None;
            }
        });
    }
    crate::emit_push_event(&BchWorkerPushEvent::TransportState {
        mode: "offline".to_string(),
        server_url: None,
    });
    crate::emit_push_event(&BchWorkerPushEvent::Disconnected);
}

#[async_trait(?Send)]
impl BchFulcrumTransport for WorkerFulcrumTransport {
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
        match with_timeout_ms(reply_rx, RPC_TIMEOUT_MS).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(BchError::Transport("Fulcrum RPC channel closed".into())),
            Err(_) => {
                self.close();
                if ACTIVE_WS_ID.load(Ordering::SeqCst) == self.ws_id {
                    evict_dead_transport(&self.server_url, true);
                } else {
                    mark_server_unhealthy(&self.server_url);
                }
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

        match with_timeout_ms(collect_all, RPC_TIMEOUT_MS).await {
            Ok(out) => Ok(out),
            Err(_) => {
                self.close();
                if ACTIVE_WS_ID.load(Ordering::SeqCst) == self.ws_id {
                    evict_dead_transport(&self.server_url, true);
                } else {
                    mark_server_unhealthy(&self.server_url);
                }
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

pub fn try_get_active_transport() -> Option<WorkerFulcrumTransport> {
    active_transport_cell()
        .try_lock()
        .ok()
        .and_then(|g| g.as_ref().filter(|t| t.is_alive()).cloned())
}

pub async fn disconnect_fulcrum_ws() {
    FULCRUM_GEN.fetch_add(1, Ordering::SeqCst);
    ACTIVE_WS_ID.store(0, Ordering::SeqCst);
    let cell = active_transport_cell();
    let mut guard = cell.lock().await;
    if let Some(tr) = guard.take() {
        tr.close();
    }
    close_web_socket(None);
    crate::emit_push_event(&BchWorkerPushEvent::TransportState {
        mode: "offline".to_string(),
        server_url: None,
    });
}

fn candidate_fulcrum_servers(custom_server: Option<&str>) -> Vec<String> {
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
    let now = now_secs();
    let (mut healthy, mut cooled): (Vec<String>, Vec<String>) = servers
        .into_iter()
        .partition(|url| !is_server_in_cooldown(url, now));
    healthy.append(&mut cooled);
    healthy
}

pub async fn get_or_connect_transport(
    custom_server: Option<&str>,
) -> BchResult<WorkerFulcrumTransport> {
    let cell = active_transport_cell();
    let mut guard = cell.lock().await;
    if let Some(existing) = guard.as_ref()
        && existing.is_alive()
    {
        return Ok(existing.clone());
    }
    *guard = None;

    crate::emit_push_event(&BchWorkerPushEvent::TransportState {
        mode: "connecting".to_string(),
        server_url: None,
    });

    let session_gen = FULCRUM_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let servers = candidate_fulcrum_servers(custom_server);
    let mut last_err = BchError::Transport("no Fulcrum servers available".into());

    for url in servers {
        if FULCRUM_GEN.load(Ordering::SeqCst) != session_gen {
            return Err(BchError::Transport("Fulcrum connection superseded".into()));
        }
        match connect_and_verify_server(&url, session_gen).await {
            Ok(transport) => {
                if FULCRUM_GEN.load(Ordering::SeqCst) != session_gen {
                    transport.close();
                    close_web_socket(Some(transport.ws_id));
                    return Err(BchError::Transport("Fulcrum connection superseded".into()));
                }
                mark_server_healthy(&url);
                crate::emit_push_event(&BchWorkerPushEvent::TransportState {
                    mode: "live_web_socket".to_string(),
                    server_url: Some(url),
                });
                *guard = Some(transport.clone());
                return Ok(transport);
            }
            Err(e) => {
                mark_server_unhealthy(&url);
                last_err = e;
            }
        }
    }

    crate::emit_push_event(&BchWorkerPushEvent::TransportState {
        mode: "offline".to_string(),
        server_url: None,
    });
    Err(last_err)
}

async fn connect_and_verify_server(url: &str, session_gen: u64) -> BchResult<WorkerFulcrumTransport> {
    let transport = connect_ws(url, session_gen).await?;
    let client = FulcrumClient::new(&transport);
    match client.ensure_handshake(BchNetwork::Mainnet).await {
        Ok(_hs) => Ok(transport),
        Err(e) => {
            transport.close();
            close_web_socket(Some(transport.ws_id));
            Err(e)
        }
    }
}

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
                crate::emit_push_event(&BchWorkerPushEvent::NewTipHeight { height: h });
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
                    crate::emit_push_event(&BchWorkerPushEvent::ScripthashChanged {
                        scripthash: key,
                    });
                }
            }
        }
        "blockchain.transaction.dsproof.subscribe" => {
            crate::emit_push_event(&BchWorkerPushEvent::DsProofAlert);
        }
        _ => {}
    }
}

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

async fn connect_ws(ws_url: &str, session_gen: u64) -> BchResult<WorkerFulcrumTransport> {
    // Allocate a unique per-connection monotonic ID BEFORE opening the new WebSocket
    // so an exiting pump from a failed failover server can never close a subsequent healthy server.
    let ws_id = NEXT_WS_ID.fetch_add(1, Ordering::SeqCst);
    ACTIVE_WS_ID.store(ws_id, Ordering::SeqCst);
    close_web_socket(None);
    let ws = WebSocket::new(ws_url)
        .map_err(|_| BchError::Transport(format!("Failed to open WebSocket to {ws_url}")))?;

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
        if ACTIVE_WS_ID.load(Ordering::SeqCst) != ws_id {
            return;
        }
        if let Some(txt) = ev.data().as_string() {
            let _ = msg_tx_in.send(Some(txt));
        }
    }) as Box<dyn FnMut(MessageEvent)>);

    let open_tx_err = open_tx_cell.clone();
    let msg_tx_err = msg_tx.clone();
    let onerror = Closure::wrap(Box::new(move |_ev: ErrorEvent| {
        if let Some(tx) = open_tx_err.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(Err("Worker WebSocket error".into()));
        }
        let _ = msg_tx_err.send(None);
    }) as Box<dyn FnMut(ErrorEvent)>);

    let open_tx_close = open_tx_cell;
    let onclose = Closure::wrap(Box::new(move |_ev: CloseEvent| {
        if let Some(tx) = open_tx_close.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(Err("Worker WebSocket closed before open".into()));
        }
        let _ = msg_tx.send(None);
    }) as Box<dyn FnMut(CloseEvent)>);

    ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
    ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
    ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));
    ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

    ACTIVE_WEB_WS.with(|cell| {
        *cell.borrow_mut() = Some(ActiveWebSocket {
            ws_id,
            socket: ws.clone(),
            _onopen: onopen,
            _onmessage: onmessage,
            _onerror: onerror,
            _onclose: onclose,
        });
    });

    match with_timeout_ms(open_rx, WS_CONNECT_TIMEOUT_MS).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(e))) => {
            close_web_socket(Some(ws_id));
            return Err(BchError::Transport(e));
        }
        _ => {
            close_web_socket(Some(ws_id));
            return Err(BchError::Transport("Worker WebSocket open timed out".into()));
        }
    }

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<FulcrumCmd>();
    let alive = Arc::new(AtomicBool::new(true));
    let handshake = Arc::new(StdMutex::new(None));
    let transport = WorkerFulcrumTransport {
        ws_id,
        server_url: ws_url.to_string(),
        handshake: handshake.clone(),
        tx: cmd_tx,
        alive: alive.clone(),
    };

    let alive_pump = alive.clone();
    let server_url_pump = ws_url.to_string();
    wasm_bindgen_futures::spawn_local(async move {
        let mut pending: HashMap<u64, oneshot::Sender<BchResult<Value>>> = HashMap::new();
        let mut sub_pending: HashMap<u64, String> = HashMap::new();
        let mut subscribed_set: HashSet<String> = HashSet::new();
        let mut pending_ping_id: Option<u64> = None;
        let mut scripthash_statuses: HashMap<String, Option<String>> = HashMap::new();
        let mut deliberate_close = false;

        'pump: loop {
            if FULCRUM_GEN.load(Ordering::SeqCst) != session_gen
                || ACTIVE_WS_ID.load(Ordering::SeqCst) != ws_id
            {
                deliberate_close = true;
                break 'pump;
            }
            let cmd_fut = cmd_rx.recv().fuse();
            let msg_fut = msg_rx.recv().fuse();
            let ping_fut = sleep_ms(WS_PING_INTERVAL_MS).fuse();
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
        close_web_socket(Some(ws_id));
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(BchError::Transport("Fulcrum worker WSS closed".into())));
        }
        if !deliberate_close
            && FULCRUM_GEN.load(Ordering::SeqCst) == session_gen
            && ACTIVE_WS_ID.load(Ordering::SeqCst) == ws_id
        {
            evict_dead_transport(&server_url_pump, true);
        }
    });

    Ok(transport)
}
