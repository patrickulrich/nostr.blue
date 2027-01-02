//! WebSocket management for Cashu mint subscriptions (NUT-17)
//!
//! - **Native (`feature = "cashu_native"`)**: delegates to
//!   `engine_client::{subscribe_quote_native, subscribe_proof_states_native}`
//!   backed by CDK `Wallet::subscribe()` inside `nostrblue-cashu-engine`.
//! - **Web (`target_arch = "wasm32"`)**: uses `web_sys::WebSocket` directly.
//! - **`poll_proof_states`**: dispatches `CheckProofStatesByYs` through the
//!   platform Cashu engine.
use super::engine_client;
use nostrblue_protocol::cashu_types::{
    CashuProofState, CashuProofStateEntry, CashuWorkerRequest, CashuWorkerResponse,
};
use serde::{Deserialize, Serialize};
#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
use std::sync::{LazyLock, Mutex};
use tokio::sync::mpsc;
#[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
use tokio::sync::oneshot;
#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
use wasm_bindgen::prelude::*;
#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
use wasm_bindgen::JsCast;
#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
use web_sys::{CloseEvent, ErrorEvent, MessageEvent, WebSocket};

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
static REQUEST_ID: AtomicU64 = AtomicU64::new(0);

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
thread_local! {
    static WS_CONNECTIONS: RefCell<HashMap<String, WsConnectionState>> = RefCell::new(
        HashMap::new(),
    );
}
#[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
static WS_CONNECTIONS: LazyLock<Mutex<HashMap<String, WsConnectionState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn with_ws_connections<R>(f: impl FnOnce(&mut HashMap<String, WsConnectionState>) -> R) -> R {
    #[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
    {
        WS_CONNECTIONS.with(|c| f(&mut c.borrow_mut()))
    }
    #[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
    {
        let mut guard = WS_CONNECTIONS.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
thread_local! {
    static WS_CLOSURES: RefCell<HashMap<String, WsClosures>> = RefCell::new(
        HashMap::new(),
    );
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
#[allow(dead_code)]
struct WsClosures {
    onopen: Closure<dyn FnMut(web_sys::Event)>,
    onmessage: Closure<dyn FnMut(MessageEvent)>,
    onerror: Closure<dyn FnMut(ErrorEvent)>,
    onclose: Closure<dyn FnMut(CloseEvent)>,
}

#[derive(Debug)]
pub struct WsConnectionState {
    pub connected: bool,
    pub subscriptions: HashMap<String, String>,
    #[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
    pub websockets: HashMap<String, WebSocket>,
    #[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
    pub cancellations: HashMap<String, oneshot::Sender<()>>,
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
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

#[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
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

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
fn schedule_closure_release(sub_id: String) {
    wasm_bindgen_futures::spawn_local(async move {
        WS_CLOSURES.with(|closures| {
            closures.borrow_mut().remove(&sub_id);
        });
    });
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
fn release_sockets(sockets: impl IntoIterator<Item = (String, WebSocket)>) {
    for (sub_id, ws) in sockets {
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
        if let Err(e) = ws.close() {
            log::debug!("WebSocket close failed for subscription {}: {:?}", sub_id, e);
        }
        schedule_closure_release(sub_id);
    }
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
pub fn close_connection(mint_url: &str) {
    let state = with_ws_connections(|connections| connections.remove(mint_url));
    let Some(state) = state else {
        return;
    };
    release_sockets(state.websockets);
    log::info!("Cleaned up WebSocket resources for {}", mint_url);
}

#[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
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

pub fn close_all_connections() {
    #[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
    {
        let drained: Vec<WsConnectionState> = with_ws_connections(|connections| {
            connections.drain().map(|(_, state)| state).collect()
        });
        for state in drained {
            release_sockets(state.websockets);
        }
    }
    #[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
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

pub struct WsSubscription<T> {
    #[allow(dead_code)]
    lease: SubscriptionLease<fn(&str, &str)>,
    receiver: mpsc::Receiver<T>,
}

impl<T> WsSubscription<T> {
    #[cfg_attr(
        all(not(feature = "cashu_native"), not(target_arch = "wasm32")),
        allow(dead_code)
    )]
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

pub(crate) struct SubscriptionLease<R: FnMut(&str, &str)> {
    mint_url: String,
    sub_id: String,
    on_release: R,
}

impl<R: FnMut(&str, &str)> SubscriptionLease<R> {
    #[cfg_attr(
        all(not(feature = "cashu_native"), not(target_arch = "wasm32")),
        allow(dead_code)
    )]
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

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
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

#[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionKind {
    Bolt11MintQuote,
    Bolt11MeltQuote,
    Bolt12MintQuote,
    Bolt12MeltQuote,
    OnchainMintQuote,
    OnchainMeltQuote,
    CustomMintQuote(String),
    CustomMeltQuote(String),
    ProofState,
}

#[cfg(any(all(not(feature = "cashu_native"), target_arch = "wasm32"), test))]
impl SubscriptionKind {
    fn wire_kind(&self) -> Result<String, String> {
        match self {
            SubscriptionKind::Bolt11MintQuote => Ok("bolt11_mint_quote".to_string()),
            SubscriptionKind::Bolt11MeltQuote => Ok("bolt11_melt_quote".to_string()),
            SubscriptionKind::Bolt12MintQuote => Ok("bolt12_mint_quote".to_string()),
            SubscriptionKind::Bolt12MeltQuote => Ok("bolt12_melt_quote".to_string()),
            SubscriptionKind::OnchainMintQuote => Ok("onchain_mint_quote".to_string()),
            SubscriptionKind::OnchainMeltQuote => Ok("onchain_melt_quote".to_string()),
            SubscriptionKind::CustomMintQuote(method) => {
                let trimmed = method.trim();
                let base = trimmed.strip_suffix("_mint_quote").unwrap_or(trimmed).trim();
                if base.is_empty() {
                    return Err("Custom NUT-17 subscription method cannot be empty".to_string());
                }
                Ok(format!("{base}_mint_quote"))
            }
            SubscriptionKind::CustomMeltQuote(method) => {
                let trimmed = method.trim();
                let base = trimmed.strip_suffix("_melt_quote").unwrap_or(trimmed).trim();
                if base.is_empty() {
                    return Err("Custom NUT-17 subscription method cannot be empty".to_string());
                }
                Ok(format!("{base}_melt_quote"))
            }
            SubscriptionKind::ProofState => Ok("proof_state".to_string()),
        }
    }
}

#[cfg(feature = "cashu_native")]
fn to_native_quote_kind(
    kind: SubscriptionKind,
) -> Result<nostrblue_cashu_engine::ws_native::NativeQuoteSubscriptionKind, String> {
    use nostrblue_cashu_engine::ws_native::NativeQuoteSubscriptionKind;
    match kind {
        SubscriptionKind::Bolt11MintQuote => Ok(NativeQuoteSubscriptionKind::Bolt11MintQuote),
        SubscriptionKind::Bolt11MeltQuote => Ok(NativeQuoteSubscriptionKind::Bolt11MeltQuote),
        SubscriptionKind::Bolt12MintQuote => Ok(NativeQuoteSubscriptionKind::Bolt12MintQuote),
        SubscriptionKind::Bolt12MeltQuote => Ok(NativeQuoteSubscriptionKind::Bolt12MeltQuote),
        SubscriptionKind::OnchainMintQuote => Ok(NativeQuoteSubscriptionKind::OnchainMintQuote),
        SubscriptionKind::OnchainMeltQuote => Ok(NativeQuoteSubscriptionKind::OnchainMeltQuote),
        SubscriptionKind::CustomMintQuote(method) => {
            Ok(NativeQuoteSubscriptionKind::CustomMintQuote(method))
        }
        SubscriptionKind::CustomMeltQuote(method) => {
            Ok(NativeQuoteSubscriptionKind::CustomMeltQuote(method))
        }
        SubscriptionKind::ProofState => {
            Err("Use subscribe_to_proof_states for ProofState subscriptions".to_string())
        }
    }
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
#[derive(Debug, Serialize)]
struct SubscribeRequest {
    jsonrpc: &'static str,
    method: &'static str,
    params: SubscribeParams,
    id: u64,
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
#[derive(Debug, Serialize)]
struct SubscribeParams {
    kind: String,
    #[serde(rename = "subId")]
    sub_id: String,
    filters: Vec<String>,
}

#[cfg(any(all(not(feature = "cashu_native"), target_arch = "wasm32"), test))]
#[derive(Debug, Serialize)]
struct UnsubscribeRequest {
    jsonrpc: &'static str,
    method: &'static str,
    params: UnsubscribeParams,
    id: u64,
}

#[cfg(any(all(not(feature = "cashu_native"), target_arch = "wasm32"), test))]
#[derive(Debug, Serialize)]
struct UnsubscribeParams {
    #[serde(rename = "subId")]
    sub_id: String,
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
#[derive(Debug, Clone, Deserialize)]
pub struct QuoteNotification {
    #[serde(rename = "subId")]
    pub sub_id: String,
    pub payload: QuotePayload,
}

#[cfg(any(all(not(feature = "cashu_native"), target_arch = "wasm32"), test))]
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct QuotePayload {
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub expiry: Option<u64>,
    #[serde(default)]
    pub paid: Option<bool>,
    #[serde(default)]
    pub amount_paid: Option<u64>,
    #[serde(default)]
    pub amount_issued: Option<u64>,
}

#[cfg(any(all(not(feature = "cashu_native"), target_arch = "wasm32"), test))]
impl QuotePayload {
    fn to_quote_status(&self) -> QuoteStatus {
        if let Some(state) = self.state.as_deref() {
            return QuoteStatus::from(state);
        }
        if let (Some(paid), Some(issued)) = (self.amount_paid, self.amount_issued) {
            return if paid > issued {
                QuoteStatus::Paid
            } else if issued > 0 {
                QuoteStatus::Issued
            } else {
                QuoteStatus::Unpaid
            };
        }
        match self.paid {
            Some(true) => QuoteStatus::Paid,
            Some(false) => QuoteStatus::Unpaid,
            None => QuoteStatus::Unknown("MISSING_STATE".to_string()),
        }
    }
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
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

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
#[derive(Debug, Deserialize)]
struct WsJsonRpcError {
    code: i32,
    message: String,
}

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

#[cfg(feature = "cashu_native")]
fn quote_status_from_mint_state(
    state: nostrblue_protocol::cashu_types::CashuMintQuoteState,
) -> QuoteStatus {
    use nostrblue_protocol::cashu_types::CashuMintQuoteState;
    match state {
        CashuMintQuoteState::Unpaid => QuoteStatus::Unpaid,
        CashuMintQuoteState::Paid => QuoteStatus::Paid,
        CashuMintQuoteState::Issued => QuoteStatus::Issued,
    }
}

#[cfg(feature = "cashu_native")]
fn quote_status_from_melt_state(
    state: nostrblue_protocol::cashu_types::CashuMeltQuoteState,
) -> QuoteStatus {
    use nostrblue_protocol::cashu_types::CashuMeltQuoteState;
    match state {
        CashuMeltQuoteState::Unpaid => QuoteStatus::Unpaid,
        CashuMeltQuoteState::Pending => QuoteStatus::Pending,
        CashuMeltQuoteState::Paid => QuoteStatus::Paid,
        CashuMeltQuoteState::Failed => QuoteStatus::Unknown("FAILED".to_string()),
        CashuMeltQuoteState::Unknown => QuoteStatus::Unknown("UNKNOWN".to_string()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ProofState {
    Unspent,
    Pending,
    Spent,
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

fn proof_state_from_dto(state: CashuProofState) -> ProofState {
    match state {
        CashuProofState::Unspent => ProofState::Unspent,
        CashuProofState::Pending | CashuProofState::Reserved | CashuProofState::PendingSpent => {
            ProofState::Pending
        }
        CashuProofState::Spent => ProofState::Spent,
    }
}

fn proof_notification_from_entry(entry: CashuProofStateEntry) -> ProofStateNotification {
    ProofStateNotification {
        y: entry.y_hex,
        state: proof_state_from_dto(entry.state),
        witness: entry.witness,
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProofStateNotification {
    #[serde(rename = "Y")]
    pub y: String,
    pub state: ProofState,
    #[allow(dead_code)]
    #[serde(default)]
    pub witness: Option<String>,
}

#[cfg_attr(
    not(all(not(feature = "cashu_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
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

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
pub async fn subscribe_to_quote(
    mint_url: String,
    quote_id: String,
    kind: SubscriptionKind,
) -> Result<WsSubscription<QuoteStatus>, String> {
    if matches!(kind, SubscriptionKind::ProofState) {
        return Err("Use subscribe_to_proof_states for ProofState subscriptions".to_string());
    }
    let kind_str = kind.wire_kind()?;
    let (tx, rx) = mpsc::channel(16);
    let ws_url = mint_url_to_ws(&mint_url)?;
    let sub_id = uuid::Uuid::new_v4().to_string();
    let ws = WebSocket::new(&ws_url).map_err(|e| format!("Failed to create WebSocket: {:?}", e))?;
    ws.set_binary_type(web_sys::BinaryType::Arraybuffer);
    let ws_for_onopen = ws.clone();
    let sub_id_for_onopen = sub_id.clone();
    let quote_id_for_onopen = quote_id.clone();
    let mint_url_for_onopen = mint_url.clone();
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
                        let status = params.payload.to_quote_status();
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
        state.subscriptions.insert(sub_id.clone(), quote_id.clone());
        state.websockets.insert(sub_id.clone(), ws);
    });
    Ok(WsSubscription::new(mint_url, sub_id, rx))
}

#[cfg(feature = "cashu_native")]
pub async fn subscribe_to_quote(
    mint_url: String,
    quote_id: String,
    kind: SubscriptionKind,
) -> Result<WsSubscription<QuoteStatus>, String> {
    let native_kind = to_native_quote_kind(kind)?;
    let (mut inner_rx, inner_cancel) =
        engine_client::subscribe_quote_native(&mint_url, quote_id.clone(), native_kind).await?;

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
        use nostrblue_cashu_engine::ws_native::NativeQuoteNotification;
        loop {
            tokio::select! {
                _ = &mut cancel_rx => {
                    break;
                }
                maybe_event = inner_rx.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    let status = match event {
                        NativeQuoteNotification::Mint(s) => quote_status_from_mint_state(s),
                        NativeQuoteNotification::Melt(s) => quote_status_from_melt_state(s),
                    };
                    if tx.send(status).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = inner_cancel.send(());
        unsubscribe(&mint_url_for_task, &sub_id_for_task);
    });

    Ok(WsSubscription::new(mint_url, sub_id, rx))
}

#[cfg(all(not(feature = "cashu_native"), not(target_arch = "wasm32")))]
pub async fn subscribe_to_quote(
    _mint_url: String,
    _quote_id: String,
    _kind: SubscriptionKind,
) -> Result<WsSubscription<QuoteStatus>, String> {
    Err("Cashu WebSocket subscriptions require wasm32 browser or cashu_native".to_string())
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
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
                kind: SubscriptionKind::ProofState
                    .wire_kind()
                    .unwrap_or_else(|_| "proof_state".to_string()),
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

#[cfg(feature = "cashu_native")]
pub async fn subscribe_to_proof_states(
    mint_url: String,
    y_values: Vec<String>,
) -> Result<WsSubscription<ProofStateNotification>, String> {
    if y_values.is_empty() {
        return Err("No Y values provided".to_string());
    }
    let (mut inner_rx, inner_cancel) =
        engine_client::subscribe_proof_states_native(&mint_url, y_values).await?;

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
                maybe_event = inner_rx.recv() => {
                    let Some(entry) = maybe_event else {
                        break;
                    };
                    if tx.send(proof_notification_from_entry(entry)).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = inner_cancel.send(());
        unsubscribe(&mint_url_for_task, &sub_id_for_task);
    });

    Ok(WsSubscription::new(mint_url, sub_id, rx))
}

#[cfg(all(not(feature = "cashu_native"), not(target_arch = "wasm32")))]
pub async fn subscribe_to_proof_states(
    _mint_url: String,
    _y_values: Vec<String>,
) -> Result<WsSubscription<ProofStateNotification>, String> {
    Err("Cashu WebSocket subscriptions require wasm32 browser or cashu_native".to_string())
}

/// Poll proof states via the Cashu engine (NUT-07 `/v1/checkstate`).
pub async fn poll_proof_states(
    mint_url: &str,
    y_values: Vec<String>,
) -> Result<Vec<ProofStateNotification>, String> {
    if y_values.is_empty() {
        return Ok(Vec::new());
    }
    #[cfg(not(target_arch = "wasm32"))]
    let proxy_url = crate::stores::ui::settings_store::get_proxy_url();
    #[cfg(target_arch = "wasm32")]
    let proxy_url = None;

    let states =
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckProofStatesByYs {
            mint_url: super::utils::normalize_mint_url(mint_url),
            y_hexes: y_values,
            proxy_url,
        })
        .await?
        {
            CashuWorkerResponse::ProofStates { states } => states,
            other => return Err(format!("Unexpected response polling proof states: {other:?}")),
        };
    Ok(states
        .into_iter()
        .map(proof_notification_from_entry)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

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
        assert!(released().is_empty());
        drop(lease);
        assert_eq!(
            released(),
            vec![("https://mint.example".to_string(), "sub-1".to_string())]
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
        assert!(handle.try_recv().is_err());
        assert!(released().is_empty());
        drop(handle);
        assert_eq!(
            released(),
            vec![("https://mint.example".to_string(), "sub-2".to_string())]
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

    #[cfg(not(all(not(feature = "cashu_native"), target_arch = "wasm32")))]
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
        let (detached, empty) = detach_subscription(&mut connections, "https://other", "sub-a");
        assert!(detached.is_none());
        assert!(!empty);

        let (detached, empty) = detach_subscription(&mut connections, mint, "sub-a");
        assert!(!empty);
        detached.expect("sub-a cancel sender returned").send(()).unwrap();
        assert!(rx_a.try_recv().is_ok());
        let state = connections.get(mint).expect("mint entry survives");
        assert_eq!(state.subscriptions.keys().collect::<Vec<_>>(), vec!["sub-b"]);

        let (detached, empty) = detach_subscription(&mut connections, mint, "sub-b");
        assert!(detached.is_some());
        assert!(empty);
        assert!(connections.get(mint).unwrap().subscriptions.is_empty());

        let (detached, empty) = detach_subscription(&mut connections, mint, "sub-a");
        assert!(detached.is_none());
        assert!(empty);
    }

    #[test]
    fn subscription_kind_wire_strings_cover_bolt11_bolt12_onchain_and_custom() {
        assert_eq!(
            SubscriptionKind::Bolt11MintQuote.wire_kind().unwrap(),
            "bolt11_mint_quote"
        );
        assert_eq!(
            SubscriptionKind::Bolt11MeltQuote.wire_kind().unwrap(),
            "bolt11_melt_quote"
        );
        assert_eq!(
            SubscriptionKind::Bolt12MintQuote.wire_kind().unwrap(),
            "bolt12_mint_quote"
        );
        assert_eq!(
            SubscriptionKind::Bolt12MeltQuote.wire_kind().unwrap(),
            "bolt12_melt_quote"
        );
        assert_eq!(
            SubscriptionKind::OnchainMintQuote.wire_kind().unwrap(),
            "onchain_mint_quote"
        );
        assert_eq!(
            SubscriptionKind::OnchainMeltQuote.wire_kind().unwrap(),
            "onchain_melt_quote"
        );
        assert_eq!(
            SubscriptionKind::CustomMintQuote("voucher".to_string())
                .wire_kind()
                .unwrap(),
            "voucher_mint_quote"
        );
        assert_eq!(
            SubscriptionKind::CustomMeltQuote("voucher_melt_quote".to_string())
                .wire_kind()
                .unwrap(),
            "voucher_melt_quote"
        );
        assert_eq!(
            SubscriptionKind::ProofState.wire_kind().unwrap(),
            "proof_state"
        );
        assert!(
            SubscriptionKind::CustomMintQuote(" ".to_string())
                .wire_kind()
                .is_err()
        );
        assert!(
            SubscriptionKind::CustomMeltQuote("_melt_quote".to_string())
                .wire_kind()
                .is_err()
        );
    }

    #[test]
    fn quote_payload_maps_bolt11_state_and_bolt12_onchain_amount_progress() {
        let bolt11: QuotePayload =
            serde_json::from_str(r#"{"quote":"q1","state":"PAID"}"#).unwrap();
        assert_eq!(bolt11.to_quote_status(), QuoteStatus::Paid);

        // BOLT12 & NUT-30 on-chain mint notifications omit `state` and report amount_paid / amount_issued.
        let b12_unpaid: QuotePayload =
            serde_json::from_str(r#"{"quote":"q2","amount_paid":0,"amount_issued":0}"#).unwrap();
        assert_eq!(b12_unpaid.to_quote_status(), QuoteStatus::Unpaid);

        let onchain_paid: QuotePayload =
            serde_json::from_str(r#"{"quote":"q3","amount_paid":5000,"amount_issued":0}"#).unwrap();
        assert_eq!(onchain_paid.to_quote_status(), QuoteStatus::Paid);

        let onchain_issued: QuotePayload =
            serde_json::from_str(r#"{"quote":"q4","amount_paid":5000,"amount_issued":5000}"#)
                .unwrap();
        assert_eq!(onchain_issued.to_quote_status(), QuoteStatus::Issued);
    }

    #[cfg(feature = "cashu_native")]
    #[test]
    fn native_quote_kind_maps_all_quote_variants_and_rejects_proof_state() {
        use nostrblue_cashu_engine::ws_native::NativeQuoteSubscriptionKind;
        assert_eq!(
            to_native_quote_kind(SubscriptionKind::Bolt12MintQuote).unwrap(),
            NativeQuoteSubscriptionKind::Bolt12MintQuote
        );
        assert_eq!(
            to_native_quote_kind(SubscriptionKind::Bolt12MeltQuote).unwrap(),
            NativeQuoteSubscriptionKind::Bolt12MeltQuote
        );
        assert_eq!(
            to_native_quote_kind(SubscriptionKind::OnchainMintQuote).unwrap(),
            NativeQuoteSubscriptionKind::OnchainMintQuote
        );
        assert_eq!(
            to_native_quote_kind(SubscriptionKind::OnchainMeltQuote).unwrap(),
            NativeQuoteSubscriptionKind::OnchainMeltQuote
        );
        assert_eq!(
            to_native_quote_kind(SubscriptionKind::CustomMintQuote("custom".to_string())).unwrap(),
            NativeQuoteSubscriptionKind::CustomMintQuote("custom".to_string())
        );
        assert!(to_native_quote_kind(SubscriptionKind::ProofState).is_err());
    }
}
