//! WebSocket management for Cashu mint subscriptions (NUT-17)
//!
//! Provides real-time quote status updates via WebSocket with HTTP polling fallback.
//!
//! Follows nostr-sdk patterns for proper WebSocket lifecycle management:
//! - No Closure::forget() - closures stored for explicit cleanup
//! - Explicit close() for resource cleanup
//! - Subscribe sent in onopen callback (no timing races)
//! - Every subscription is owned by a [`WsSubscription`] handle whose drop
//!   tears it down (unsubscribe request, socket close, closure release)
//!
//! `dead_code` stays allowed module-wide: WebSocket support is web-only, so
//! the native stubs leave the teardown chain unreferenced there, and
//! `cashu/mod.rs` re-exports `mint_supports_websocket`, which has no caller.
use crate::platform::http::http_client;
use dioxus::prelude::ReadableExt;
use serde::{Deserialize, Serialize};
#[cfg(feature = "web")]
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
#[cfg(feature = "web")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use tokio::sync::mpsc;
#[cfg(feature = "web")]
use wasm_bindgen::prelude::*;
#[cfg(feature = "web")]
use wasm_bindgen::JsCast;
#[cfg(feature = "web")]
use web_sys::{CloseEvent, ErrorEvent, MessageEvent, WebSocket};
/// Global counter for JSON-RPC request IDs
#[cfg(feature = "web")]
static REQUEST_ID: AtomicU64 = AtomicU64::new(0);
// Active WebSocket connections by mint URL.
//
// On web, `WsConnectionState` holds `web_sys::WebSocket` (not `Send`), so it
// lives in a single-threaded `thread_local! RefCell`. On native it uses a
// plain `LazyLock<Mutex<...>>`. Never drives UI render directly.
#[cfg(feature = "web")]
thread_local! {
    static WS_CONNECTIONS: RefCell<HashMap<String, WsConnectionState>> = RefCell::new(
        HashMap::new(),
    );
}
#[cfg(not(feature = "web"))]
static WS_CONNECTIONS: LazyLock<Mutex<HashMap<String, WsConnectionState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn with_ws_connections<R>(f: impl FnOnce(&mut HashMap<String, WsConnectionState>) -> R) -> R {
    #[cfg(feature = "web")]
    {
        WS_CONNECTIONS.with(|c| f(&mut c.borrow_mut()))
    }
    #[cfg(not(feature = "web"))]
    {
        let mut guard = WS_CONNECTIONS.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }
}

/// Cache for mint NUT-17 WebSocket support: mint_url -> (timestamp_ms, supports_ws)
/// TTL is 5 minutes (300,000 ms)
static MINT_WS_SUPPORT_CACHE: LazyLock<Mutex<HashMap<String, (f64, bool)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const MINT_WS_CACHE_TTL_MS: f64 = 300_000.0;
#[cfg(feature = "web")]
thread_local! {
    static WS_CLOSURES: RefCell<HashMap<String, WsClosures>> = RefCell::new(
        HashMap::new(),
    );
}
/// Stored closures for a WebSocket connection
#[cfg(feature = "web")]
struct WsClosures {
    onopen: Closure<dyn FnMut(web_sys::Event)>,
    onmessage: Closure<dyn FnMut(MessageEvent)>,
    onerror: Closure<dyn FnMut(ErrorEvent)>,
    onclose: Closure<dyn FnMut(CloseEvent)>,
}
/// State of a WebSocket connection
#[derive(Clone, Debug)]
pub struct WsConnectionState {
    /// Whether the connection is active
    pub connected: bool,
    /// Active subscriptions (sub_id -> quote_id). Every subscription is
    /// registered here when it is created, not when its socket opens, so a
    /// handle dropped during the connect window still finds its entry.
    /// Invariant: same key set as `websockets`.
    pub subscriptions: HashMap<String, String>,
    /// WebSocket handles for explicit cleanup (WebSocket is Clone - it's a JS handle)
    #[cfg(feature = "web")]
    pub websockets: HashMap<String, WebSocket>,
}
/// Remove one subscription from the connection state without touching JS.
///
/// Returns the detached socket (if any) and whether the mint is left with no
/// subscriptions, in which case its connection entry can go. Pure map
/// surgery, so it is unit-testable without a browser.
#[cfg(feature = "web")]
fn detach_subscription(
    connections: &mut HashMap<String, WsConnectionState>,
    mint_url: &str,
    sub_id: &str,
) -> (Option<WebSocket>, bool) {
    let Some(state) = connections.get_mut(mint_url) else {
        return (None, false);
    };
    state.subscriptions.remove(sub_id);
    let socket = state.websockets.remove(sub_id);
    (socket, state.subscriptions.is_empty())
}
/// Drop the stored closures for `sub_id` on a later microtask, never inline.
///
/// Teardown runs from *inside* the `onerror` / `onclose` callbacks; dropping
/// the executing `Closure` there would free its function-table slot
/// mid-flight ("table index is out of bounds"). JS handlers are detached
/// before this is scheduled, so nothing can invoke the slot again.
#[cfg(feature = "web")]
fn schedule_closure_release(sub_id: String) {
    wasm_bindgen_futures::spawn_local(async move {
        WS_CLOSURES.with(|closures| {
            closures.borrow_mut().remove(&sub_id);
        });
    });
}
/// Release sockets on the JS side, in the only safe order: detach the
/// handlers, tell the mint we are going (NUT-17 `unsubscribe`, only possible
/// while OPEN), close, then schedule the closure drop.
#[cfg(feature = "web")]
fn release_sockets(sockets: impl IntoIterator<Item = (String, WebSocket)>) {
    for (sub_id, ws) in sockets {
        // Release JS-side handler refs FIRST so any queued or in-flight
        // dispatch (onclose/onerror after ws.close()) finds no handler to
        // invoke.
        ws.set_onopen(None);
        ws.set_onmessage(None);
        ws.set_onerror(None);
        ws.set_onclose(None);
        if ws.ready_state() == WebSocket::OPEN {
            let request = UnsubscribeRequest {
                jsonrpc: "2.0",
                method: "unsubscribe",
                params: UnsubscribeParams {
                    sub_id: sub_id.clone(),
                },
                id: REQUEST_ID.fetch_add(1, Ordering::SeqCst),
            };
            match serde_json::to_string(&request) {
                Ok(json) => {
                    if let Err(e) = ws.send_with_str(&json) {
                        log::debug!("Failed to send unsubscribe request for {}: {:?}", sub_id, e);
                    }
                }
                Err(e) => log::error!("Failed to serialize unsubscribe request: {}", e),
            }
        }
        // Finally initiate the async close handshake.
        if let Err(e) = ws.close() {
            log::debug!("WebSocket close failed for subscription {}: {:?}", sub_id, e);
        }
        schedule_closure_release(sub_id);
    }
}
/// Close every subscription to `mint_url` and release all of its resources.
#[cfg(feature = "web")]
pub fn close_connection(mint_url: &str) {
    let state = with_ws_connections(|connections| connections.remove(mint_url));
    let Some(state) = state else {
        return;
    };
    // `subscriptions` and `websockets` share one key set (see
    // `WsConnectionState`), so releasing the sockets covers every closure.
    release_sockets(state.websockets);
    log::info!("Cleaned up WebSocket resources for {}", mint_url);
}

#[cfg(not(feature = "web"))]
pub fn close_connection(mint_url: &str) {
    with_ws_connections(|connections| {
        connections.remove(mint_url);
    });
    log::info!("Cleaned up WebSocket resources for {}", mint_url);
}

/// Close all active mint WebSocket connections (e.g., on logout / account switch).
pub fn close_all_connections() {
    #[cfg(feature = "web")]
    {
        let drained: Vec<WsConnectionState> = with_ws_connections(|connections| {
            connections.drain().map(|(_, state)| state).collect()
        });
        for state in drained {
            release_sockets(state.websockets);
        }
    }
    #[cfg(not(feature = "web"))]
    {
        with_ws_connections(|connections| connections.clear());
    }
}
/// Owned handle for one NUT-17 subscription: the update receiver plus the
/// identity needed to tear the subscription down.
///
/// Dropping the handle ends the subscription — best-effort `unsubscribe` to
/// the mint, socket close, JS closures released — and removes the mint's
/// connection entry when this was its last subscription. That happens on
/// every exit path: a `break` in a watch loop, a cancelled task, an
/// unmounted component. The bare `Receiver` this replaces carried no
/// cleanup, so those paths leaked the socket and its closures until the
/// mint gave up.
///
/// Derefs to the receiver, so `sub.recv().await` reads as before.
pub struct WsSubscription<T> {
    // Declared first so the subscription is released before the channel ends.
    lease: SubscriptionLease<fn(&str, &str)>,
    receiver: mpsc::Receiver<T>,
}
impl<T> WsSubscription<T> {
    fn new(mint_url: String, sub_id: String, receiver: mpsc::Receiver<T>) -> Self {
        Self {
            lease: SubscriptionLease::new(mint_url, sub_id, unsubscribe),
            receiver,
        }
    }
}
impl<T> Deref for WsSubscription<T> {
    type Target = mpsc::Receiver<T>;
    fn deref(&self) -> &Self::Target {
        &self.receiver
    }
}
impl<T> DerefMut for WsSubscription<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.receiver
    }
}
/// The drop half of [`WsSubscription`], kept free of JS and Dioxus so its
/// semantics are unit-testable on the host: calls `on_release(mint_url,
/// sub_id)` exactly once, when dropped.
pub(crate) struct SubscriptionLease<R: FnMut(&str, &str)> {
    mint_url: String,
    sub_id: String,
    on_release: R,
}
impl<R: FnMut(&str, &str)> SubscriptionLease<R> {
    fn new(mint_url: String, sub_id: String, on_release: R) -> Self {
        Self {
            mint_url,
            sub_id,
            on_release,
        }
    }
}
impl<R: FnMut(&str, &str)> Drop for SubscriptionLease<R> {
    fn drop(&mut self) {
        (self.on_release)(&self.mint_url, &self.sub_id);
    }
}
/// End one subscription to `mint_url` and release its resources.
///
/// If this was the mint's last subscription, closes the whole connection
/// (following nostr-sdk pattern). This is what a dropped [`WsSubscription`]
/// runs, and also what `onerror` / `onclose` run, so a dying socket and a
/// dropped handle clean up through the same path.
#[cfg(feature = "web")]
pub fn unsubscribe(mint_url: &str, sub_id: &str) {
    let (socket, mint_has_no_subscriptions_left) =
        with_ws_connections(|connections| detach_subscription(connections, mint_url, sub_id));
    if let Some(ws) = socket {
        release_sockets([(sub_id.to_string(), ws)]);
    }
    if mint_has_no_subscriptions_left {
        close_connection(mint_url);
    }
}

#[cfg(not(feature = "web"))]
pub fn unsubscribe(mint_url: &str, _sub_id: &str) {
    close_connection(mint_url);
}
/// Subscription kind for NUT-17
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionKind {
    Bolt11MintQuote,
    Bolt11MeltQuote,
    /// Subscribe to proof state changes (NUT-17)
    ProofState,
}
impl SubscriptionKind {
    fn as_str(&self) -> &'static str {
        match self {
            SubscriptionKind::Bolt11MintQuote => "bolt11_mint_quote",
            SubscriptionKind::Bolt11MeltQuote => "bolt11_melt_quote",
            SubscriptionKind::ProofState => "proof_state",
        }
    }
}
/// JSON-RPC subscribe request
#[derive(Debug, Serialize)]
struct SubscribeRequest {
    jsonrpc: &'static str,
    method: &'static str,
    params: SubscribeParams,
    id: u64,
}
#[derive(Debug, Serialize)]
struct SubscribeParams {
    kind: String,
    #[serde(rename = "subId")]
    sub_id: String,
    filters: Vec<String>,
}
/// JSON-RPC unsubscribe request (NUT-17: params is just the `subId`)
#[derive(Debug, Serialize)]
struct UnsubscribeRequest {
    jsonrpc: &'static str,
    method: &'static str,
    params: UnsubscribeParams,
    id: u64,
}
#[derive(Debug, Serialize)]
struct UnsubscribeParams {
    #[serde(rename = "subId")]
    sub_id: String,
}
/// Notification payload for quote status
#[derive(Debug, Clone, Deserialize)]
pub struct QuoteNotification {
    #[serde(rename = "subId")]
    pub sub_id: String,
    pub payload: QuotePayload,
}
/// Quote status payload
#[derive(Debug, Clone, Deserialize)]
pub struct QuotePayload {
    #[serde(default)]
    pub quote: Option<String>,
    pub state: String,
    #[serde(default)]
    pub expiry: Option<u64>,
    #[serde(default)]
    pub paid: Option<bool>,
}
/// JSON-RPC message types
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum WsMessage {
    Notification {
        jsonrpc: String,
        method: String,
        params: QuoteNotification,
    },
    Response {
        jsonrpc: String,
        result: serde_json::Value,
        id: u64,
    },
    Error {
        jsonrpc: String,
        error: WsJsonRpcError,
        id: u64,
    },
}
#[derive(Debug, Deserialize)]
struct WsJsonRpcError {
    code: i32,
    message: String,
}
/// Quote status from notification
#[derive(Debug, Clone, PartialEq)]
pub enum QuoteStatus {
    Pending,
    Paid,
    Issued,
    Expired,
    Unknown(String),
}
impl From<&str> for QuoteStatus {
    fn from(s: &str) -> Self {
        match s.to_uppercase().as_str() {
            "PENDING" => QuoteStatus::Pending,
            "PAID" => QuoteStatus::Paid,
            "ISSUED" => QuoteStatus::Issued,
            "EXPIRED" => QuoteStatus::Expired,
            other => QuoteStatus::Unknown(other.to_string()),
        }
    }
}
/// Proof state from mint (NUT-17)
/// Follows CDK's ProofState enum
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ProofState {
    /// Proof is unspent
    Unspent,
    /// Proof is pending (in an ongoing transaction)
    Pending,
    /// Proof has been spent
    Spent,
    /// Unknown state (for forward compatibility)
    #[serde(other)]
    Unknown,
}
impl std::fmt::Display for ProofState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProofState::Unspent => write!(f, "UNSPENT"),
            ProofState::Pending => write!(f, "PENDING"),
            ProofState::Spent => write!(f, "SPENT"),
            ProofState::Unknown => write!(f, "UNKNOWN"),
        }
    }
}
impl From<&str> for ProofState {
    fn from(s: &str) -> Self {
        match s.to_uppercase().as_str() {
            "UNSPENT" => ProofState::Unspent,
            "PENDING" => ProofState::Pending,
            "SPENT" => ProofState::Spent,
            _ => ProofState::Unknown,
        }
    }
}
/// Proof state notification from mint
#[derive(Debug, Clone, Deserialize)]
pub struct ProofStateNotification {
    /// Y value (public key point on curve)
    #[serde(rename = "Y")]
    pub y: String,
    /// Current state
    pub state: ProofState,
    /// Witness data if spent
    #[serde(default)]
    pub witness: Option<String>,
}
/// Subscribe to quote status updates via WebSocket
///
/// Returns a [`WsSubscription`] handle that derefs to the status receiver;
/// dropping it ends the subscription. Falls back to HTTP polling if the
/// WebSocket connection fails.
///
/// Following nostr-sdk patterns:
/// - No Closure::forget() - closures stored in thread_local for cleanup
/// - Subscribe sent in onopen callback (no timing races)
/// - WebSocket stored for explicit cleanup
#[cfg(feature = "web")]
pub async fn subscribe_to_quote(
    mint_url: String,
    quote_id: String,
    kind: SubscriptionKind,
) -> Result<WsSubscription<QuoteStatus>, String> {
    let (tx, rx) = mpsc::channel(16);
    let ws_url = mint_url_to_ws(&mint_url)?;
    let sub_id = uuid::Uuid::new_v4().to_string();
    let ws = WebSocket::new(&ws_url).map_err(|e| format!("Failed to create WebSocket: {:?}", e))?;
    ws.set_binary_type(web_sys::BinaryType::Arraybuffer);
    let ws_for_onopen = ws.clone();
    let sub_id_for_onopen = sub_id.clone();
    let quote_id_for_onopen = quote_id.clone();
    let mint_url_for_onopen = mint_url.clone();
    let kind_str = kind.as_str().to_string();
    let onopen_callback = Closure::wrap(Box::new(move |_: web_sys::Event| {
        log::info!("WebSocket connected to {}", mint_url_for_onopen);
        with_ws_connections(|connections| {
            // The subscription itself was registered when the socket was
            // created; a handle dropped meanwhile already removed it, and
            // that path also cleared this handler, so re-creating the
            // entry here would only be wrong.
            if let Some(state) = connections.get_mut(&mint_url_for_onopen) {
                state.connected = true;
            }
        });
        let request = SubscribeRequest {
            jsonrpc: "2.0",
            method: "subscribe",
            params: SubscribeParams {
                kind: kind_str.clone(),
                sub_id: sub_id_for_onopen.clone(),
                filters: vec![quote_id_for_onopen.clone()],
            },
            id: REQUEST_ID.fetch_add(1, Ordering::SeqCst),
        };
        match serde_json::to_string(&request) {
            Ok(json) => {
                if let Err(e) = ws_for_onopen.send_with_str(&json) {
                    log::error!("Failed to send subscribe request: {:?}", e);
                } else {
                    log::debug!("Sent subscribe request for quote {}", quote_id_for_onopen);
                }
            }
            Err(e) => log::error!("Failed to serialize subscribe request: {}", e),
        }
    }) as Box<dyn FnMut(web_sys::Event)>);
    ws.set_onopen(Some(onopen_callback.as_ref().unchecked_ref()));
    let sub_id_for_msg = sub_id.clone();
    let tx_for_msg = tx.clone();
    let onmessage_callback = Closure::wrap(Box::new(move |e: MessageEvent| {
        if let Ok(text) = e.data().dyn_into::<js_sys::JsString>() {
            let text: String = text.into();
            match serde_json::from_str::<WsMessage>(&text) {
                Ok(WsMessage::Notification { params, .. }) => {
                    if params.sub_id == sub_id_for_msg {
                        let status = QuoteStatus::from(params.payload.state.as_str());
                        if let Err(e) = tx_for_msg.try_send(status) {
                            log::warn!(
                                "Channel full, dropping quote status update for {}: {:?}",
                                sub_id_for_msg,
                                e
                            );
                        }
                    }
                }
                Ok(WsMessage::Response { .. }) => {
                    log::debug!("Received WebSocket response");
                }
                Ok(WsMessage::Error { error, .. }) => {
                    log::error!("WebSocket error: {} (code: {})", error.message, error.code);
                }
                Err(e) => {
                    log::debug!("Failed to parse WebSocket message: {}", e);
                }
            }
        }
    }) as Box<dyn FnMut(MessageEvent)>);
    ws.set_onmessage(Some(onmessage_callback.as_ref().unchecked_ref()));
    let mint_url_for_error = mint_url.clone();
    let sub_id_for_error = sub_id.clone();
    let onerror_callback = Closure::wrap(Box::new(move |e: ErrorEvent| {
        log::error!(
            "WebSocket error for {}: {:?}",
            mint_url_for_error,
            e.message()
        );
        unsubscribe(&mint_url_for_error, &sub_id_for_error);
    }) as Box<dyn FnMut(ErrorEvent)>);
    ws.set_onerror(Some(onerror_callback.as_ref().unchecked_ref()));
    let mint_url_for_close = mint_url.clone();
    let sub_id_for_close = sub_id.clone();
    let onclose_callback = Closure::wrap(Box::new(move |e: CloseEvent| {
        log::info!(
            "WebSocket closed for {}: code={}, reason={}",
            mint_url_for_close,
            e.code(),
            e.reason()
        );
        unsubscribe(&mint_url_for_close, &sub_id_for_close);
    }) as Box<dyn FnMut(CloseEvent)>);
    ws.set_onclose(Some(onclose_callback.as_ref().unchecked_ref()));
    WS_CLOSURES.with(|closures| {
        closures.borrow_mut().insert(
            sub_id.clone(),
            WsClosures {
                onopen: onopen_callback,
                onmessage: onmessage_callback,
                onerror: onerror_callback,
                onclose: onclose_callback,
            },
        );
    });
    with_ws_connections(|connections| {
        // Registered before the socket can open: from here on the
        // subscription is findable for teardown even during the connect
        // window, and `subscriptions` / `websockets` stay in step.
        let state = connections
            .entry(mint_url.clone())
            .or_insert_with(|| WsConnectionState {
                connected: false,
                subscriptions: HashMap::new(),
                websockets: HashMap::new(),
            });
        state
            .subscriptions
            .insert(sub_id.clone(), quote_id.clone());
        state.websockets.insert(sub_id.clone(), ws);
    });
    Ok(WsSubscription::new(mint_url, sub_id, rx))
}

/// Subscribe to quote status updates (native stub - WebSocket not available)
#[cfg(not(feature = "web"))]
pub async fn subscribe_to_quote(
    _mint_url: String,
    _quote_id: String,
    _kind: SubscriptionKind,
) -> Result<WsSubscription<QuoteStatus>, String> {
    Err("WebSocket subscriptions not available on native".to_string())
}

/// Convert HTTP mint URL to WebSocket URL
#[cfg(feature = "web")]
fn mint_url_to_ws(mint_url: &str) -> Result<String, String> {
    let mut url = mint_url.trim_end_matches('/').to_string();
    if url.starts_with("https://") {
        url = format!("wss://{}/v1/ws", &url[8..]);
    } else if url.starts_with("http://") {
        url = format!("wss://{}/v1/ws", &url[7..]);
    } else {
        return Err(format!("Invalid mint URL scheme: {}", mint_url));
    }
    Ok(url)
}
/// Poll quote status via HTTP (fallback when WebSocket not available)
pub async fn poll_quote_status(
    mint_url: &str,
    quote_id: &str,
    is_mint_quote: bool,
) -> Result<QuoteStatus, String> {
    let endpoint = if is_mint_quote {
        format!(
            "{}/v1/mint/quote/bolt11/{}",
            mint_url.trim_end_matches('/'),
            quote_id
        )
    } else {
        format!(
            "{}/v1/melt/quote/bolt11/{}",
            mint_url.trim_end_matches('/'),
            quote_id
        )
    };
    let response = crate::platform::http::http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&endpoint)
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("HTTP error: {}", response.status()));
    }
    let json: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))?;
    let state = json
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("UNKNOWN");
    Ok(QuoteStatus::from(state))
}
/// Subscribe to proof state updates via WebSocket
///
/// Subscribes to state changes for multiple proofs identified by their Y values
/// (public key points on the curve). Returns a [`WsSubscription`] handle that
/// derefs to a channel receiver for state updates; dropping it ends the
/// subscription.
///
/// This follows CDK's pattern for proof state monitoring which is useful for:
/// - Detecting when sent proofs are redeemed
/// - Monitoring pending swap/melt operations
/// - Recovery workflows to check proof validity
#[cfg(feature = "web")]
pub async fn subscribe_to_proof_states(
    mint_url: String,
    y_values: Vec<String>,
) -> Result<WsSubscription<ProofStateNotification>, String> {
    if y_values.is_empty() {
        return Err("No Y values provided".to_string());
    }
    let (tx, rx) = mpsc::channel(64);
    let ws_url = mint_url_to_ws(&mint_url)?;
    let sub_id = uuid::Uuid::new_v4().to_string();
    let ws = WebSocket::new(&ws_url).map_err(|e| format!("Failed to create WebSocket: {:?}", e))?;
    ws.set_binary_type(web_sys::BinaryType::Arraybuffer);
    let ws_for_onopen = ws.clone();
    let sub_id_for_onopen = sub_id.clone();
    let mint_url_for_onopen = mint_url.clone();
    let y_values_clone = y_values.clone();
    let onopen_callback = Closure::wrap(Box::new(move |_: web_sys::Event| {
        log::info!(
            "WebSocket connected for proof state subscription to {}",
            mint_url_for_onopen
        );
        with_ws_connections(|connections| {
            // Registered at creation; see `subscribe_to_quote`.
            if let Some(state) = connections.get_mut(&mint_url_for_onopen) {
                state.connected = true;
            }
        });
        let request = SubscribeRequest {
            jsonrpc: "2.0",
            method: "subscribe",
            params: SubscribeParams {
                kind: SubscriptionKind::ProofState.as_str().to_string(),
                sub_id: sub_id_for_onopen.clone(),
                filters: y_values_clone.clone(),
            },
            id: REQUEST_ID.fetch_add(1, Ordering::SeqCst),
        };
        match serde_json::to_string(&request) {
            Ok(json) => {
                if let Err(e) = ws_for_onopen.send_with_str(&json) {
                    log::error!("Failed to send proof state subscribe request: {:?}", e);
                } else {
                    log::debug!(
                        "Sent proof state subscribe request for {} proofs",
                        y_values_clone.len()
                    );
                }
            }
            Err(e) => log::error!("Failed to serialize subscribe request: {}", e),
        }
    }) as Box<dyn FnMut(web_sys::Event)>);
    ws.set_onopen(Some(onopen_callback.as_ref().unchecked_ref()));
    let sub_id_for_msg = sub_id.clone();
    let tx_for_msg = tx.clone();
    let onmessage_callback = Closure::wrap(Box::new(move |e: MessageEvent| {
        if let Ok(text) = e.data().dyn_into::<js_sys::JsString>() {
            let text: String = text.into();
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(&text)
                && msg.get("method").and_then(|v| v.as_str()) == Some("subscribe")
                    && let Some(params) = msg.get("params") {
                        let sub_id_match = params
                            .get("subId")
                            .and_then(|v| v.as_str())
                            .map(|s| s == sub_id_for_msg)
                            .unwrap_or(false);
                        if sub_id_match
                            && let Some(payload) = params.get("payload")
                                && let Ok(notification) =
                                    serde_json::from_value::<ProofStateNotification>(
                                        payload.clone(),
                                    )
                                    && let Err(e) = tx_for_msg.try_send(notification) {
                                        log::warn!(
                                            "Channel full, dropping proof state update: {:?}",
                                            e
                                        );
                                    }
                    }
        }
    }) as Box<dyn FnMut(MessageEvent)>);
    ws.set_onmessage(Some(onmessage_callback.as_ref().unchecked_ref()));
    let mint_url_for_error = mint_url.clone();
    let sub_id_for_error = sub_id.clone();
    let onerror_callback = Closure::wrap(Box::new(move |e: ErrorEvent| {
        log::error!(
            "WebSocket error for {}: {:?}",
            mint_url_for_error,
            e.message()
        );
        unsubscribe(&mint_url_for_error, &sub_id_for_error);
    }) as Box<dyn FnMut(ErrorEvent)>);
    ws.set_onerror(Some(onerror_callback.as_ref().unchecked_ref()));
    let mint_url_for_close = mint_url.clone();
    let sub_id_for_close = sub_id.clone();
    let onclose_callback = Closure::wrap(Box::new(move |e: CloseEvent| {
        log::info!(
            "WebSocket closed for {}: code={}, reason={}",
            mint_url_for_close,
            e.code(),
            e.reason()
        );
        unsubscribe(&mint_url_for_close, &sub_id_for_close);
    }) as Box<dyn FnMut(CloseEvent)>);
    ws.set_onclose(Some(onclose_callback.as_ref().unchecked_ref()));
    WS_CLOSURES.with(|closures| {
        closures.borrow_mut().insert(
            sub_id.clone(),
            WsClosures {
                onopen: onopen_callback,
                onmessage: onmessage_callback,
                onerror: onerror_callback,
                onclose: onclose_callback,
            },
        );
    });
    with_ws_connections(|connections| {
        // Registered at creation; see `subscribe_to_quote`.
        let state = connections
            .entry(mint_url.clone())
            .or_insert_with(|| WsConnectionState {
                connected: false,
                subscriptions: HashMap::new(),
                websockets: HashMap::new(),
            });
        state.subscriptions.insert(sub_id.clone(), "proof_states".to_string());
        state.websockets.insert(sub_id.clone(), ws);
    });
    Ok(WsSubscription::new(mint_url, sub_id, rx))
}

/// Subscribe to proof state updates (native stub - WebSocket not available)
#[cfg(not(feature = "web"))]
pub async fn subscribe_to_proof_states(
    _mint_url: String,
    _y_values: Vec<String>,
) -> Result<WsSubscription<ProofStateNotification>, String> {
    Err("WebSocket subscriptions not available on native".to_string())
}

/// Poll proof states via HTTP (fallback when WebSocket not available)
///
/// Uses the /v1/checkstate endpoint to query proof states.
/// Follows CDK's CheckStateRequest/CheckStateResponse pattern.
pub async fn poll_proof_states(
    mint_url: &str,
    y_values: Vec<String>,
) -> Result<Vec<ProofStateNotification>, String> {
    if y_values.is_empty() {
        return Ok(Vec::new());
    }
    let endpoint = format!("{}/v1/checkstate", mint_url.trim_end_matches('/'));
    let request_body = serde_json::json!({ "Ys" : y_values });
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .post(&endpoint)
        .json(&request_body)
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("HTTP error: {}", response.status()));
    }
    let json: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))?;
    let states = json
        .get("states")
        .and_then(|v| v.as_array())
        .ok_or("Invalid response format: missing 'states' array")?;
    let mut notifications = Vec::new();
    for state_obj in states {
        let y = state_obj
            .get("Y")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let state_str = state_obj
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("UNKNOWN");
        let witness = state_obj
            .get("witness")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        notifications.push(ProofStateNotification {
            y,
            state: ProofState::from(state_str),
            witness,
        });
    }
    Ok(notifications)
}
/// Subscribe to mint quote state updates
///
/// Convenience wrapper that creates a subscription for a mint quote
/// and returns a [`WsSubscription`] handle for state updates.
pub async fn subscribe_to_mint_quote(
    mint_url: String,
    quote_id: String,
) -> Result<WsSubscription<QuoteStatus>, String> {
    subscribe_to_quote(mint_url, quote_id, SubscriptionKind::Bolt11MintQuote).await
}
/// Subscribe to melt quote state updates
///
/// Convenience wrapper that creates a subscription for a melt quote
/// and returns a [`WsSubscription`] handle for state updates.
pub async fn subscribe_to_melt_quote(
    mint_url: String,
    quote_id: String,
) -> Result<WsSubscription<QuoteStatus>, String> {
    subscribe_to_quote(mint_url, quote_id, SubscriptionKind::Bolt11MeltQuote).await
}
/// Start watching a mint quote and call handler on state changes
///
/// This spawns a background task that monitors the quote via WebSocket
/// (with HTTP polling fallback) and calls the handler when state changes.
///
/// The task owns the [`WsSubscription`]; every exit path drops it before
/// user code runs, so the socket is released whether the quote was paid,
/// expired, or the task was cancelled.
pub fn watch_mint_quote<F>(mint_url: String, quote_id: String, on_paid: F)
where
    F: Fn(String) + 'static,
{
    use dioxus::prelude::spawn;
    spawn(async move {
        match subscribe_to_mint_quote(mint_url.clone(), quote_id.clone()).await {
            Ok(mut sub) => {
                log::info!("Watching mint quote {} via WebSocket", quote_id);
                // Single exit: `paid` decides the callback, `sub` is dropped
                // right after the loop on every path.
                let paid = loop {
                    let Some(status) = sub.recv().await else {
                        break false;
                    };
                    log::debug!("Quote {} status: {:?}", quote_id, status);
                    if matches!(status, QuoteStatus::Paid) {
                        log::info!("Quote {} is paid!", quote_id);
                        break true;
                    }
                    if matches!(status, QuoteStatus::Expired) {
                        log::info!("Quote {} expired", quote_id);
                        break false;
                    }
                };
                drop(sub);
                if paid {
                    on_paid(quote_id.clone());
                }
            }
            Err(e) => {
                log::warn!(
                    "WebSocket subscription failed for quote {}: {}, using polling",
                    quote_id,
                    e
                );
                for attempt in 0..60 {
                    if attempt > 0 {
                        crate::platform::timer::sleep_ms(10_000).await;
                    }
                    match poll_quote_status(&mint_url, &quote_id, true).await {
                        Ok(status) => {
                            if matches!(status, QuoteStatus::Paid) {
                                log::info!("Quote {} is paid! (via polling)", quote_id);
                                on_paid(quote_id.clone());
                                break;
                            }
                            if matches!(status, QuoteStatus::Expired) {
                                log::info!("Quote {} expired (via polling)", quote_id);
                                break;
                            }
                        }
                        Err(e) => {
                            log::warn!("Failed to poll quote {}: {}", quote_id, e);
                        }
                    }
                }
            }
        }
    });
}
/// Start watching a melt quote and call handler on state changes
///
/// The task owns the [`WsSubscription`]; every exit path drops it before
/// user code runs (see [`watch_mint_quote`]).
pub fn watch_melt_quote<F>(mint_url: String, quote_id: String, on_completed: F)
where
    F: Fn(String, bool) + 'static,
{
    use dioxus::prelude::spawn;
    spawn(async move {
        match subscribe_to_melt_quote(mint_url.clone(), quote_id.clone()).await {
            Ok(mut sub) => {
                log::info!("Watching melt quote {} via WebSocket", quote_id);
                // Single exit: `Some(paid)` decides the callback (a closed
                // channel is `None` and reports nothing, as before), `sub`
                // is dropped right after the loop on every path.
                let outcome = loop {
                    let Some(status) = sub.recv().await else {
                        break None;
                    };
                    log::debug!("Melt quote {} status: {:?}", quote_id, status);
                    match status {
                        QuoteStatus::Paid => {
                            log::info!("Melt quote {} paid!", quote_id);
                            break Some(true);
                        }
                        QuoteStatus::Expired | QuoteStatus::Unknown(_) => {
                            log::info!("Melt quote {} failed/expired", quote_id);
                            break Some(false);
                        }
                        _ => {}
                    }
                };
                drop(sub);
                if let Some(paid) = outcome {
                    on_completed(quote_id.clone(), paid);
                }
            }
            Err(e) => {
                log::warn!(
                    "WebSocket subscription failed for melt quote {}: {}, using polling",
                    quote_id,
                    e
                );
                for _ in 0..6 {
                    crate::platform::timer::sleep_ms(10_000).await;
                    match poll_quote_status(&mint_url, &quote_id, false).await {
                        Ok(status) => match status {
                            QuoteStatus::Paid => {
                                log::info!("Melt quote {} paid! (via polling)", quote_id);
                                on_completed(quote_id.clone(), true);
                                return;
                            }
                            QuoteStatus::Expired => {
                                log::info!("Melt quote {} expired (via polling)", quote_id);
                                on_completed(quote_id.clone(), false);
                                return;
                            }
                            _ => {}
                        },
                        Err(e) => {
                            log::warn!("Failed to poll melt quote {}: {}", quote_id, e);
                        }
                    }
                }
                log::warn!(
                    "Polling timeout for melt quote {} without resolution",
                    quote_id
                );
                on_completed(quote_id.clone(), false);
            }
        }
    });
}
/// Check if a mint supports NUT-17 WebSocket subscriptions with caching
///
/// Checks the mint info's `nuts.nut17.supported` array. Results are cached
/// for 5 minutes to reduce network requests.
pub async fn mint_supports_websocket(mint_url: &str) -> bool {
    let now = crate::platform::timestamp::now_millis() as f64;
    {
        let cache = MINT_WS_SUPPORT_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((timestamp, supports)) = cache.get(mint_url)
            && now - timestamp < MINT_WS_CACHE_TTL_MS {
                return *supports;
            }
    }
    let supports = fetch_mint_ws_support(mint_url).await;
    MINT_WS_SUPPORT_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(mint_url.to_string(), (now, supports));
    supports
}
/// Internal function to fetch NUT-17 WebSocket support from mint info
async fn fetch_mint_ws_support(mint_url: &str) -> bool {
    use crate::stores::cashu_cdk_bridge::MULTI_WALLET;
    let multi_wallet = match MULTI_WALLET.read().as_ref() {
        Some(w) => w.clone(),
        None => return false,
    };
    let mint_url_parsed: cdk::mint_url::MintUrl = match mint_url.parse() {
        Ok(url) => url,
        Err(_) => return false,
    };
    let wallet = match multi_wallet
        .get_wallet(&mint_url_parsed, &cdk::nuts::CurrencyUnit::Sat)
        .await
    {
        Ok(w) => w,
        Err(_) => return false,
    };
    match wallet.fetch_mint_info().await {
        Ok(Some(info)) => !info.nuts.nut17.supported.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    // Release calls seen on this test thread. Recorded by a `fn` (not a
    // closure) so it has exactly the `fn(&str, &str)` type the handle's
    // lease stores.
    thread_local! {
        static RELEASED: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    }

    fn record_release(mint_url: &str, sub_id: &str) {
        RELEASED.with(|log| {
            log.borrow_mut().push((mint_url.to_string(), sub_id.to_string()));
        });
    }

    fn released() -> Vec<(String, String)> {
        RELEASED.with(|log| log.borrow().clone())
    }

    #[test]
    fn lease_releases_exactly_once_with_the_subscription_identity() {
        let lease = SubscriptionLease::new(
            "https://mint.example".to_string(),
            "sub-1".to_string(),
            record_release,
        );
        assert!(released().is_empty(), "nothing released while alive");
        drop(lease);
        assert_eq!(
            released(),
            vec![("https://mint.example".to_string(), "sub-1".to_string())],
            "released once, with the mint and subscription it was created with"
        );
    }

    #[test]
    fn subscription_handle_derefs_to_the_receiver_and_releases_on_drop() {
        // The handle is built the way `subscribe_to_quote` builds it, minus
        // the JS: this pins the `DerefMut` path every caller relies on
        // (`rx.recv().await`) and the drop teardown, without a browser.
        let (tx, rx) = mpsc::channel(4);
        tx.try_send(QuoteStatus::Pending).unwrap();
        let mut handle = WsSubscription {
            lease: SubscriptionLease::new(
                "https://mint.example".to_string(),
                "sub-2".to_string(),
                record_release,
            ),
            receiver: rx,
        };
        // `try_recv` resolves through `DerefMut` on the receiver.
        assert_eq!(handle.try_recv().unwrap(), QuoteStatus::Pending);
        assert!(
            handle.try_recv().is_err(),
            "channel drained, still open"
        );
        assert!(released().is_empty(), "no release while the handle lives");

        drop(handle);
        assert_eq!(
            released(),
            vec![("https://mint.example".to_string(), "sub-2".to_string())],
            "dropping the handle releases the subscription"
        );
    }

    #[test]
    fn unsubscribe_request_is_the_nut17_wire_format() {
        let request = UnsubscribeRequest {
            jsonrpc: "2.0",
            method: "unsubscribe",
            params: UnsubscribeParams {
                sub_id: "sub-1".to_string(),
            },
            id: 7,
        };
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            r#"{"jsonrpc":"2.0","method":"unsubscribe","params":{"subId":"sub-1"},"id":7}"#
        );
    }

    #[test]
    fn quote_status_and_proof_state_map_the_mint_vocab() {
        assert_eq!(QuoteStatus::from("PAID"), QuoteStatus::Paid);
        assert_eq!(QuoteStatus::from("pending"), QuoteStatus::Pending);
        assert_eq!(QuoteStatus::from("bogus"), QuoteStatus::Unknown("BOGUS".to_string()));
        assert_eq!(ProofState::from("SPENT"), ProofState::Spent);
        assert_eq!(ProofState::from("nonsense"), ProofState::Unknown);
    }

    /// `detach_subscription` is the map surgery behind every teardown path.
    #[cfg(feature = "web")]
    #[test]
    fn detaching_keeps_the_mint_until_its_last_subscription_goes() {
        let mut connections: HashMap<String, WsConnectionState> = HashMap::new();
        connections.insert(
            "https://mint.example".to_string(),
            WsConnectionState {
                connected: true,
                subscriptions: HashMap::from([
                    ("sub-a".to_string(), "quote-a".to_string()),
                    ("sub-b".to_string(), "quote-b".to_string()),
                ]),
                websockets: HashMap::new(),
            },
        );
        let mint = "https://mint.example";

        // Unknown mint: nothing to do, nothing to close.
        assert_eq!(detach_subscription(&mut connections, "https://other", "sub-a"), (None, false));

        // First subscription gone: the mint keeps serving the other one.
        assert_eq!(detach_subscription(&mut connections, mint, "sub-a"), (None, false));
        let state = connections.get(mint).expect("mint entry survives");
        assert_eq!(state.subscriptions.keys().collect::<Vec<_>>(), vec!["sub-b"]);

        // Last subscription gone: the connection entry can go.
        assert_eq!(detach_subscription(&mut connections, mint, "sub-b"), (None, true));
        assert!(connections.get(mint).unwrap().subscriptions.is_empty());

        // A leftover empty entry still reports that it can go, so the next
        // teardown sweeps it instead of leaving it behind.
        assert_eq!(detach_subscription(&mut connections, mint, "sub-a"), (None, true));
    }
}
