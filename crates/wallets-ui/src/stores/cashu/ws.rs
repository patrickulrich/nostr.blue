//! WebSocket management for Cashu mint subscriptions (NUT-17)
//!
//! Provides real-time quote and proof state updates via a split-platform backend:
//! - **Native (Desktop & FOSS Android)**: uses CDK `0.18.8`'s built-in
//!   `Wallet::subscribe()` / `ActiveSubscription` (with bundled TLS roots,
//!   proxy/Tor routing, auth headers, and CDK's automatic HTTP polling fallback).
//! - **Web (`wasm32`)**: uses `web_sys::WebSocket` directly (avoiding
//!   `cdk-common 0.18.8`'s `tokio::task::spawn_local` + `tokio::time::sleep`
//!   WASM panic), with explicit handler detachment, closure storage, and
//!   unsubscribe-on-drop.
//!
//! Every subscription is owned by a [`WsSubscription`] handle whose drop tears
//! it down cleanly on every exit path.
use cdk::wallet::MintConnector;
use cdk_common::database::WalletDatabase;
use dioxus::prelude::ReadableExt;
use serde::{Deserialize, Serialize};
#[cfg(all(feature = "web", target_arch = "wasm32"))]
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::str::FromStr;
#[cfg(all(feature = "web", target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
use std::sync::{LazyLock, Mutex};
use tokio::sync::mpsc;
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
use tokio::sync::oneshot;
#[cfg(all(feature = "web", target_arch = "wasm32"))]
use wasm_bindgen::prelude::*;
#[cfg(all(feature = "web", target_arch = "wasm32"))]
use wasm_bindgen::JsCast;
#[cfg(all(feature = "web", target_arch = "wasm32"))]
use web_sys::{CloseEvent, ErrorEvent, MessageEvent, WebSocket};

/// Global counter for JSON-RPC request IDs (Web WASM NUT-17 client)
#[cfg(all(feature = "web", target_arch = "wasm32"))]
static REQUEST_ID: AtomicU64 = AtomicU64::new(0);

// Active WebSocket subscriptions by mint URL.
//
// On web (`wasm32`), `WsConnectionState` holds `web_sys::WebSocket` (not `Send`),
// so it lives in a single-threaded `thread_local! RefCell`. On native it holds
// `oneshot::Sender<()>` cancellation handles for CDK `ActiveSubscription` bridge
// tasks in a `LazyLock<Mutex<...>>`. Never drives UI render directly.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
thread_local! {
    static WS_CONNECTIONS: RefCell<HashMap<String, WsConnectionState>> = RefCell::new(
        HashMap::new(),
    );
}
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
static WS_CONNECTIONS: LazyLock<Mutex<HashMap<String, WsConnectionState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn with_ws_connections<R>(f: impl FnOnce(&mut HashMap<String, WsConnectionState>) -> R) -> R {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        WS_CONNECTIONS.with(|c| f(&mut c.borrow_mut()))
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        let mut guard = WS_CONNECTIONS.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
thread_local! {
    static WS_CLOSURES: RefCell<HashMap<String, WsClosures>> = RefCell::new(
        HashMap::new(),
    );
}

/// Stored closures for a WebSocket connection (kept alive so JS event handlers stay rooted).
#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[allow(dead_code)]
struct WsClosures {
    onopen: Closure<dyn FnMut(web_sys::Event)>,
    onmessage: Closure<dyn FnMut(MessageEvent)>,
    onerror: Closure<dyn FnMut(ErrorEvent)>,
    onclose: Closure<dyn FnMut(CloseEvent)>,
}

/// State of active subscriptions for a mint URL.
#[derive(Debug)]
pub struct WsConnectionState {
    /// Whether the connection is active
    pub connected: bool,
    /// Active subscriptions (`sub_id -> topic`). Every subscription is
    /// registered here when created so a handle dropped immediately still
    /// finds its entry.
    pub subscriptions: HashMap<String, String>,
    /// WebSocket handles for explicit cleanup on Web WASM.
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    pub websockets: HashMap<String, WebSocket>,
    /// Cancellation senders for native CDK `ActiveSubscription` bridge tasks.
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    pub cancellations: HashMap<String, oneshot::Sender<()>>,
}

/// Remove one subscription from the connection state without side effects.
///
/// Returns the detached handle (if any) and whether the mint is left with no
/// subscriptions, in which case its connection entry can go.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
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

/// Remove one subscription from the native connection state without side effects.
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn detach_subscription(
    connections: &mut HashMap<String, WsConnectionState>,
    mint_url: &str,
    sub_id: &str,
) -> (Option<oneshot::Sender<()>>, bool) {
    let Some(state) = connections.get_mut(mint_url) else {
        return (None, false);
    };
    state.subscriptions.remove(sub_id);
    let cancel_tx = state.cancellations.remove(sub_id);
    (cancel_tx, state.subscriptions.is_empty())
}

/// Drop the stored closures for `sub_id` on a later microtask, never inline.
///
/// Teardown runs from *inside* the `onerror` / `onclose` callbacks; dropping
/// the executing `Closure` there would free its function-table slot
/// mid-flight ("table index is out of bounds"). JS handlers are detached
/// before this is scheduled, so nothing can invoke the slot again.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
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
#[cfg(all(feature = "web", target_arch = "wasm32"))]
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
#[cfg(all(feature = "web", target_arch = "wasm32"))]
pub fn close_connection(mint_url: &str) {
    let state = with_ws_connections(|connections| connections.remove(mint_url));
    let Some(state) = state else {
        return;
    };
    release_sockets(state.websockets);
    log::info!("Cleaned up WebSocket resources for {}", mint_url);
}

/// Close every active CDK subscription to `mint_url` and signal their bridge tasks to stop.
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
pub fn close_connection(mint_url: &str) {
    let state = with_ws_connections(|connections| connections.remove(mint_url));
    let Some(state) = state else {
        return;
    };
    for cancel_tx in state.cancellations.into_values() {
        let _ = cancel_tx.send(());
    }
    log::info!("Cleaned up WebSocket subscriptions for {}", mint_url);
}

/// Close all active mint WebSocket connections (e.g., on logout / account switch).
pub fn close_all_connections() {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        let drained: Vec<WsConnectionState> = with_ws_connections(|connections| {
            connections.drain().map(|(_, state)| state).collect()
        });
        for state in drained {
            release_sockets(state.websockets);
        }
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        let drained: Vec<WsConnectionState> = with_ws_connections(|connections| {
            connections.drain().map(|(_, state)| state).collect()
        });
        for state in drained {
            for cancel_tx in state.cancellations.into_values() {
                let _ = cancel_tx.send(());
            }
        }
    }
}

/// Owned handle for one NUT-17 subscription: the update receiver plus the
/// identity needed to tear the subscription down.
///
/// Dropping the handle ends the subscription — best-effort `unsubscribe` to
/// the mint, socket close / CDK `ActiveSubscription` drop — and removes the
/// mint's connection entry when this was its last subscription.
///
/// Derefs to the receiver, so `sub.recv().await` reads as before.
pub struct WsSubscription<T> {
    // Declared first so the subscription is released before the channel ends.
    #[allow(dead_code)] // RAII drop guard releasing the NUT-17 subscription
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
/// If this was the mint's last subscription, removes the mint connection entry.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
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

/// End one native CDK subscription to `mint_url` and stop its bridge task.
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
pub fn unsubscribe(mint_url: &str, sub_id: &str) {
    let (cancel_tx, mint_has_no_subscriptions_left) =
        with_ws_connections(|connections| detach_subscription(connections, mint_url, sub_id));
    if let Some(tx) = cancel_tx {
        let _ = tx.send(());
    }
    if mint_has_no_subscriptions_left {
        close_connection(mint_url);
    }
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

#[cfg(all(feature = "web", target_arch = "wasm32"))]
impl SubscriptionKind {
    fn as_str(&self) -> &'static str {
        match self {
            SubscriptionKind::Bolt11MintQuote => "bolt11_mint_quote",
            SubscriptionKind::Bolt11MeltQuote => "bolt11_melt_quote",
            SubscriptionKind::ProofState => "proof_state",
        }
    }
}

/// JSON-RPC subscribe request (Web WASM NUT-17 wire format)
#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[derive(Debug, Serialize)]
struct SubscribeRequest {
    jsonrpc: &'static str,
    method: &'static str,
    params: SubscribeParams,
    id: u64,
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[derive(Debug, Serialize)]
struct SubscribeParams {
    kind: String,
    #[serde(rename = "subId")]
    sub_id: String,
    filters: Vec<String>,
}

/// JSON-RPC unsubscribe request (NUT-17: params is just the `subId`)
#[cfg(any(all(feature = "web", target_arch = "wasm32"), test))]
#[derive(Debug, Serialize)]
struct UnsubscribeRequest {
    jsonrpc: &'static str,
    method: &'static str,
    params: UnsubscribeParams,
    id: u64,
}

#[cfg(any(all(feature = "web", target_arch = "wasm32"), test))]
#[derive(Debug, Serialize)]
struct UnsubscribeParams {
    #[serde(rename = "subId")]
    sub_id: String,
}

/// Notification payload for quote status (Web WASM NUT-17 wire format)
#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[derive(Debug, Clone, Deserialize)]
pub struct QuoteNotification {
    #[serde(rename = "subId")]
    pub sub_id: String,
    pub payload: QuotePayload,
}

/// Quote status payload (Web WASM NUT-17 wire format)
#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[allow(dead_code)]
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

/// JSON-RPC message types (Web WASM NUT-17 wire format)
#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[allow(dead_code)]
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

#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[derive(Debug, Deserialize)]
struct WsJsonRpcError {
    code: i32,
    message: String,
}

/// Quote status from notification
#[derive(Debug, Clone, PartialEq)]
pub enum QuoteStatus {
    Unpaid,
    Pending,
    Paid,
    Issued,
    Expired,
    Unknown(String),
}

impl From<&str> for QuoteStatus {
    fn from(s: &str) -> Self {
        match s.to_uppercase().as_str() {
            "UNPAID" => QuoteStatus::Unpaid,
            "PENDING" => QuoteStatus::Pending,
            "PAID" => QuoteStatus::Paid,
            "ISSUED" => QuoteStatus::Issued,
            "EXPIRED" => QuoteStatus::Expired,
            other => QuoteStatus::Unknown(other.to_string()),
        }
    }
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn quote_status_from_mint_state(state: cdk::nuts::MintQuoteState) -> QuoteStatus {
    match state {
        cdk::nuts::MintQuoteState::Unpaid => QuoteStatus::Unpaid,
        cdk::nuts::MintQuoteState::Paid => QuoteStatus::Paid,
        cdk::nuts::MintQuoteState::Issued => QuoteStatus::Issued,
    }
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn quote_status_from_melt_state(state: cdk::nuts::MeltQuoteState) -> QuoteStatus {
    match state {
        cdk::nuts::MeltQuoteState::Unpaid => QuoteStatus::Unpaid,
        cdk::nuts::MeltQuoteState::Pending => QuoteStatus::Pending,
        cdk::nuts::MeltQuoteState::Paid => QuoteStatus::Paid,
        cdk::nuts::MeltQuoteState::Failed => QuoteStatus::Unknown("FAILED".to_string()),
        cdk::nuts::MeltQuoteState::Unknown => QuoteStatus::Unknown("UNKNOWN".to_string()),
    }
}

/// Proof state from mint (NUT-17 / NUT-07)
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

fn proof_state_from_cdk(state: cdk::nuts::State) -> ProofState {
    match state {
        cdk::nuts::State::Unspent => ProofState::Unspent,
        cdk::nuts::State::Pending
        | cdk::nuts::State::Reserved
        | cdk::nuts::State::PendingSpent => ProofState::Pending,
        cdk::nuts::State::Spent => ProofState::Spent,
    }
}

fn proof_notification_from_cdk(ps: cdk::nuts::ProofState) -> ProofStateNotification {
    ProofStateNotification {
        y: ps.y.to_hex(),
        state: proof_state_from_cdk(ps.state),
        witness: ps.witness.and_then(|w| serde_json::to_string(&w).ok()),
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
    /// Witness data if spent (NUT-17 wire field deserialized via serde)
    #[allow(dead_code)]
    #[serde(default)]
    pub witness: Option<String>,
}

/// Convert HTTP/HTTPS mint URL to NUT-17 WebSocket URL (`ws://` for `http://`,
/// `wss://` for `https://`).
#[cfg_attr(not(all(feature = "web", target_arch = "wasm32")), allow(dead_code))]
fn mint_url_to_ws(mint_url: &str) -> Result<String, String> {
    let trimmed = mint_url.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        if rest.is_empty() {
            return Err(format!("Invalid mint URL: {}", mint_url));
        }
        Ok(format!("wss://{}/v1/ws", rest))
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        if rest.is_empty() {
            return Err(format!("Invalid mint URL: {}", mint_url));
        }
        Ok(format!("ws://{}/v1/ws", rest))
    } else {
        Err(format!("Invalid mint URL scheme: {}", mint_url))
    }
}

/// Subscribe to quote status updates via WebSocket (Web WASM backend).
///
/// Returns a [`WsSubscription`] handle that derefs to the status receiver;
/// dropping it ends the subscription.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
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

/// Subscribe to quote status updates via CDK `Wallet::subscribe()` (Native backend:
/// Desktop + FOSS Android). Automatically benefits from CDK's bundled TLS roots,
/// proxy/Tor routing, auth headers, and built-in HTTP polling fallback.
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
pub async fn subscribe_to_quote(
    mint_url: String,
    quote_id: String,
    kind: SubscriptionKind,
) -> Result<WsSubscription<QuoteStatus>, String> {
    let wallet = crate::stores::cashu_cdk_bridge::get_wallet(&mint_url).await?;
    let subscription = match kind {
        SubscriptionKind::Bolt11MintQuote => {
            cdk::wallet::WalletSubscription::Bolt11MintQuoteState(vec![quote_id.clone()])
        }
        SubscriptionKind::Bolt11MeltQuote => {
            cdk::wallet::WalletSubscription::Bolt11MeltQuoteState(vec![quote_id.clone()])
        }
        SubscriptionKind::ProofState => {
            return Err("Use subscribe_to_proof_states for ProofState subscriptions".to_string());
        }
    };
    let mut active_sub = wallet
        .subscribe(subscription)
        .await
        .map_err(|e| format!("Failed to subscribe to quote via CDK: {}", e))?;

    let (tx, rx) = mpsc::channel(16);
    let (cancel_tx, mut cancel_rx) = oneshot::channel();
    let sub_id = uuid::Uuid::new_v4().to_string();

    with_ws_connections(|connections| {
        let state = connections
            .entry(mint_url.clone())
            .or_insert_with(|| WsConnectionState {
                connected: true,
                subscriptions: HashMap::new(),
                cancellations: HashMap::new(),
            });
        state.connected = true;
        state.subscriptions.insert(sub_id.clone(), quote_id.clone());
        state.cancellations.insert(sub_id.clone(), cancel_tx);
    });

    let mint_url_for_task = mint_url.clone();
    let sub_id_for_task = sub_id.clone();
    crate::platform::spawn::spawn_forever_catch_unwind("cashu_cdk_ws_quote_sub", async move {
        loop {
            tokio::select! {
                _ = &mut cancel_rx => {
                    break;
                }
                maybe_event = active_sub.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    let status = match event.into_inner() {
                        cdk::nuts::NotificationPayload::MintQuoteBolt11Response(resp) => {
                            Some(quote_status_from_mint_state(resp.state))
                        }
                        cdk::nuts::NotificationPayload::MeltQuoteBolt11Response(resp) => {
                            Some(quote_status_from_melt_state(resp.state))
                        }
                        cdk::nuts::NotificationPayload::MeltQuoteBolt12Response(resp) => {
                            Some(quote_status_from_melt_state(resp.state))
                        }
                        cdk::nuts::NotificationPayload::MeltQuoteOnchainResponse(resp) => {
                            Some(quote_status_from_melt_state(resp.state))
                        }
                        _ => None,
                    };
                    if let Some(status) = status
                        && tx.send(status).await.is_err()
                    {
                        break;
                    }
                }
            }
        }
        drop(active_sub);
        unsubscribe(&mint_url_for_task, &sub_id_for_task);
    });

    Ok(WsSubscription::new(mint_url, sub_id, rx))
}

/// Subscribe to proof state updates via WebSocket (Web WASM backend).
#[cfg(all(feature = "web", target_arch = "wasm32"))]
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
                && let Some(params) = msg.get("params")
            {
                let sub_id_match = params
                    .get("subId")
                    .and_then(|v| v.as_str())
                    .map(|s| s == sub_id_for_msg)
                    .unwrap_or(false);
                if sub_id_match
                    && let Some(payload) = params.get("payload")
                    && let Ok(notification) =
                        serde_json::from_value::<ProofStateNotification>(payload.clone())
                    && let Err(e) = tx_for_msg.try_send(notification)
                {
                    log::warn!("Channel full, dropping proof state update: {:?}", e);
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
        let state = connections
            .entry(mint_url.clone())
            .or_insert_with(|| WsConnectionState {
                connected: false,
                subscriptions: HashMap::new(),
                websockets: HashMap::new(),
            });
        state
            .subscriptions
            .insert(sub_id.clone(), "proof_states".to_string());
        state.websockets.insert(sub_id.clone(), ws);
    });
    Ok(WsSubscription::new(mint_url, sub_id, rx))
}

/// Subscribe to proof state updates via CDK `Wallet::subscribe()` (Native backend).
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
pub async fn subscribe_to_proof_states(
    mint_url: String,
    y_values: Vec<String>,
) -> Result<WsSubscription<ProofStateNotification>, String> {
    if y_values.is_empty() {
        return Err("No Y values provided".to_string());
    }
    let wallet = crate::stores::cashu_cdk_bridge::get_wallet(&mint_url).await?;
    let mut active_sub = wallet
        .subscribe(cdk::wallet::WalletSubscription::ProofState(y_values))
        .await
        .map_err(|e| format!("Failed to subscribe to proof states via CDK: {}", e))?;

    let (tx, rx) = mpsc::channel(64);
    let (cancel_tx, mut cancel_rx) = oneshot::channel();
    let sub_id = uuid::Uuid::new_v4().to_string();

    with_ws_connections(|connections| {
        let state = connections
            .entry(mint_url.clone())
            .or_insert_with(|| WsConnectionState {
                connected: true,
                subscriptions: HashMap::new(),
                cancellations: HashMap::new(),
            });
        state.connected = true;
        state
            .subscriptions
            .insert(sub_id.clone(), "proof_states".to_string());
        state.cancellations.insert(sub_id.clone(), cancel_tx);
    });

    let mint_url_for_task = mint_url.clone();
    let sub_id_for_task = sub_id.clone();
    crate::platform::spawn::spawn_forever_catch_unwind("cashu_cdk_ws_proof_sub", async move {
        loop {
            tokio::select! {
                _ = &mut cancel_rx => {
                    break;
                }
                maybe_event = active_sub.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    if let cdk::nuts::NotificationPayload::ProofState(ps) = event.into_inner()
                        && tx.send(proof_notification_from_cdk(ps)).await.is_err()
                    {
                        break;
                    }
                }
            }
        }
        drop(active_sub);
        unsubscribe(&mint_url_for_task, &sub_id_for_task);
    });

    Ok(WsSubscription::new(mint_url, sub_id, rx))
}

/// Poll proof states via CDK (NUT-07 `/v1/checkstate`), respecting proxy/Tor configuration.
///
/// Uses `Wallet::check_proofs_spent()` for proofs present in `SHARED_LOCALSTORE`
/// (which also keeps local proof state synchronized) and CDK's proxy-aware
/// `HttpClient::post_check_state()` for any remaining Y values not in localstore.
pub async fn poll_proof_states(
    mint_url: &str,
    y_values: Vec<String>,
) -> Result<Vec<ProofStateNotification>, String> {
    if y_values.is_empty() {
        return Ok(Vec::new());
    }
    let parsed_ys: Vec<cdk::nuts::PublicKey> = y_values
        .iter()
        .map(|y| {
            cdk::nuts::PublicKey::from_hex(y)
                .map_err(|e| format!("Invalid proof Y '{}': {}", y, e))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut notifications = Vec::with_capacity(parsed_ys.len());
    let mut checked_ys: HashSet<cdk::nuts::PublicKey> = HashSet::new();

    // First check proofs we already hold in SHARED_LOCALSTORE through the pooled CDK Wallet.
    let localstore_opt = super::signals::SHARED_LOCALSTORE.peek().clone();
    if let Some(localstore) = localstore_opt
        && let Ok(wallet) = crate::stores::cashu_cdk_bridge::get_wallet(mint_url).await
        && let Ok(stored_infos) = localstore.get_proofs_by_ys(parsed_ys.clone()).await
    {
        let stored_proofs: Vec<cdk::nuts::Proof> = stored_infos
            .into_iter()
            .filter(|info| super::utils::mint_matches(&info.mint_url.to_string(), mint_url))
            .map(|info| info.proof)
            .collect();
        if !stored_proofs.is_empty() {
            let states = wallet
                .check_proofs_spent(stored_proofs)
                .await
                .map_err(|e| format!("Failed to check proof states via CDK: {}", e))?;
            for ps in states {
                checked_ys.insert(ps.y);
                notifications.push(proof_notification_from_cdk(ps));
            }
        }
    }

    // Check any remaining Ys (e.g., proofs no longer in localstore) via CDK's proxy-aware HttpClient.
    let remaining_ys: Vec<cdk::nuts::PublicKey> = parsed_ys
        .into_iter()
        .filter(|y| !checked_ys.contains(y))
        .collect();
    if !remaining_ys.is_empty() {
        let mint_url_parsed = cdk::mint_url::MintUrl::from_str(mint_url)
            .map_err(|e| format!("Invalid mint URL '{}': {}", mint_url, e))?;
        let client = super::mint_mgmt::read_only_mint_http_client(&mint_url_parsed)?;
        let response = client
            .post_check_state(cdk::nuts::CheckStateRequest { ys: remaining_ys })
            .await
            .map_err(|e| format!("Failed to check proof states: {}", e))?;
        for ps in response.states {
            notifications.push(proof_notification_from_cdk(ps));
        }
    }

    Ok(notifications)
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
            log.borrow_mut()
                .push((mint_url.to_string(), sub_id.to_string()));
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
        assert_eq!(handle.try_recv().unwrap(), QuoteStatus::Pending);
        assert!(handle.try_recv().is_err(), "channel drained, still open");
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
        assert_eq!(QuoteStatus::from("UNPAID"), QuoteStatus::Unpaid);
        assert_eq!(QuoteStatus::from("unpaid"), QuoteStatus::Unpaid);
        assert_eq!(QuoteStatus::from("PAID"), QuoteStatus::Paid);
        assert_eq!(QuoteStatus::from("pending"), QuoteStatus::Pending);
        assert_eq!(QuoteStatus::from("ISSUED"), QuoteStatus::Issued);
        assert_eq!(QuoteStatus::from("EXPIRED"), QuoteStatus::Expired);
        assert_eq!(
            QuoteStatus::from("bogus"),
            QuoteStatus::Unknown("BOGUS".to_string())
        );
        assert_eq!(ProofState::from("UNSPENT"), ProofState::Unspent);
        assert_eq!(ProofState::from("PENDING"), ProofState::Pending);
        assert_eq!(ProofState::from("SPENT"), ProofState::Spent);
        assert_eq!(ProofState::from("nonsense"), ProofState::Unknown);
    }

    #[test]
    fn mint_url_to_ws_maps_http_and_https_schemes_correctly() {
        assert_eq!(
            mint_url_to_ws("https://mint.example").unwrap(),
            "wss://mint.example/v1/ws"
        );
        assert_eq!(
            mint_url_to_ws("https://mint.example/").unwrap(),
            "wss://mint.example/v1/ws"
        );
        assert_eq!(
            mint_url_to_ws("http://localhost:3338").unwrap(),
            "ws://localhost:3338/v1/ws"
        );
        assert_eq!(
            mint_url_to_ws("http://127.0.0.1:3338/").unwrap(),
            "ws://127.0.0.1:3338/v1/ws"
        );
        assert!(mint_url_to_ws("ftp://mint.example").is_err());
        assert!(mint_url_to_ws("http://").is_err());
        assert!(mint_url_to_ws("https://").is_err());
    }

    /// `detach_subscription` is the map surgery behind every teardown path.
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    #[test]
    fn detaching_keeps_the_mint_until_its_last_subscription_goes() {
        let (tx_a, mut rx_a) = oneshot::channel();
        let (tx_b, _rx_b) = oneshot::channel();
        let mut connections: HashMap<String, WsConnectionState> = HashMap::new();
        connections.insert(
            "https://mint.example".to_string(),
            WsConnectionState {
                connected: true,
                subscriptions: HashMap::from([
                    ("sub-a".to_string(), "quote-a".to_string()),
                    ("sub-b".to_string(), "quote-b".to_string()),
                ]),
                cancellations: HashMap::from([
                    ("sub-a".to_string(), tx_a),
                    ("sub-b".to_string(), tx_b),
                ]),
            },
        );
        let mint = "https://mint.example";

        // Unknown mint: nothing to do, nothing to close.
        let (detached, empty) = detach_subscription(&mut connections, "https://other", "sub-a");
        assert!(detached.is_none());
        assert!(!empty);

        // First subscription gone: cancellation handle returned, mint keeps serving the other.
        let (detached, empty) = detach_subscription(&mut connections, mint, "sub-a");
        assert!(!empty);
        detached.expect("sub-a cancel sender returned").send(()).unwrap();
        assert!(rx_a.try_recv().is_ok());
        let state = connections.get(mint).expect("mint entry survives");
        assert_eq!(state.subscriptions.keys().collect::<Vec<_>>(), vec!["sub-b"]);

        // Last subscription gone: connection entry can go.
        let (detached, empty) = detach_subscription(&mut connections, mint, "sub-b");
        assert!(detached.is_some());
        assert!(empty);
        assert!(connections.get(mint).unwrap().subscriptions.is_empty());

        // Leftover empty entry still reports empty so next teardown sweeps it.
        let (detached, empty) = detach_subscription(&mut connections, mint, "sub-a");
        assert!(detached.is_none());
        assert!(empty);
    }
}
