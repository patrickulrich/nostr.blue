//! Real-time `scruple-electrum` JSON-RPC 2.0 WebSocket push client (`wss://.../ws`).
//!
//! Subscribes to:
//! - `blockchain.headers.subscribe` (live tip height & confirmation advancement)
//! - `blockchain.address.subscribe` (BLAKE3 status hashes for active derived L1 addresses)
//! - `blockchain.dsproof.subscribe` (real-time 0-conf double-spend alerts)
//!
//! Cross-platform & proxy-safe:
//! - **Web WASM** (`feature = "web"`): uses `web_sys::WebSocket` with RAII teardown and
//!   deferred microtask closure release (zero `Closure::forget()`).
//! - **Native Desktop & FOSS Android** (`feature = "scruple_native"`): uses
//!   `tokio-tungstenite` (`rustls-tls-webpki-roots`), automatically tunneling through
//!   `tokio-socks::tcp::Socks5Stream` (remote hostname resolution = zero DNS leak) when a
//!   SOCKS5/Tor proxy is active, or falling back cleanly to proxied HTTP polling when an
//!   HTTP-only proxy is configured (failing closed if the proxy spec is invalid).
//!
//! Automatically triggers debounced incremental L1 + pending mint quote reconciliation
//! whenever a subscribed address status hash changes, with exponential reconnect backoff
//! (`2s..=60s`) and clean session-generation teardown on logout.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;
use serde_json::{json, Value};

use super::init::{recover_ecash_with_block_tracking, sync_signals_from_engines, SCRUPLE_ENGINES};
use super::operation_gate::try_acquire_operation;
use super::signals::{
    ElectrumTransportMode, ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use crate::stores::auth_store;

const MAX_WS_SUBSCRIBED_ADDRESSES: usize = 100;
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
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    web_ws::close_active_socket();
    SCRUPLE_WALLET
        .resolve()
        .electrum_transport_mode()
        .set(ElectrumTransportMode::HttpPolling);
}

/// Start (or restart) the real-time Electrum WebSocket push task for the active session.
pub fn start_electrum_ws() {
    let session_gen = auth_store::session_generation();
    let ws_gen = WS_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    web_ws::close_active_socket();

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
                SCRUPLE_WALLET
                    .resolve()
                    .electrum_transport_mode()
                    .set(ElectrumTransportMode::HttpPolling);
                crate::platform::timer::sleep_ms(30_000).await;
                continue;
            };

            let addr_hashes = collect_active_addr_hashes().await;
            let connected_ok = run_ws_session(&ws_url, &addr_hashes, session_gen, ws_gen).await;
            if !is_generation_live(session_gen, ws_gen) {
                break;
            }
            if connected_ok {
                backoff_ms = 2_000;
            } else {
                backoff_ms = (backoff_ms.saturating_mul(2)).min(60_000);
            }
            crate::platform::timer::sleep_ms(backoff_ms).await;
        }
    });
}

fn is_generation_live(session_gen: u64, ws_gen: u64) -> bool {
    auth_store::session_current(session_gen) && WS_GENERATION.load(Ordering::SeqCst) == ws_gen
}

async fn collect_active_addr_hashes() -> Vec<String> {
    let guard = SCRUPLE_ENGINES.lock().await;
    let Some(pair) = guard.as_ref() else {
        return Vec::new();
    };
    let mut hashes = pair.onchain.active_addr_hashes();
    if hashes.len() > MAX_WS_SUBSCRIBED_ADDRESSES {
        let start = hashes.len() - MAX_WS_SUBSCRIBED_ADDRESSES;
        hashes = hashes.split_off(start);
    }
    hashes
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn build_subscribe_payloads(addr_hashes: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(addr_hashes.len() + 2);
    out.push(
        json!({
            "jsonrpc": "2.0",
            "id": NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed),
            "method": "blockchain.headers.subscribe",
            "params": []
        })
        .to_string(),
    );
    out.push(
        json!({
            "jsonrpc": "2.0",
            "id": NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed),
            "method": "blockchain.dsproof.subscribe",
            "params": []
        })
        .to_string(),
    );
    for h in addr_hashes {
        out.push(
            json!({
                "jsonrpc": "2.0",
                "id": NEXT_RPC_ID.fetch_add(1, Ordering::Relaxed),
                "method": "blockchain.address.subscribe",
                "params": [h]
            })
            .to_string(),
        );
    }
    out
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

/// Action returned by parsing one incoming JSON-RPC notification frame.
#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
#[derive(Debug, PartialEq, Eq)]
enum WsPushAction {
    None,
    HeaderTip(u64),
    TriggerSync { include_pending_mints: bool },
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
fn handle_ws_message(text: &str, addr_status_cache: &mut HashMap<String, Option<String>>) -> WsPushAction {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return WsPushAction::None;
    };
    let Some(method) = val.get("method").and_then(Value::as_str) else {
        return WsPushAction::None;
    };
    let params = val.get("params");
    match method {
        "blockchain.headers.subscribe" => {
            let height = params
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|obj| obj.get("height"))
                .and_then(Value::as_u64)
                .or_else(|| {
                    params
                        .and_then(Value::as_object)
                        .and_then(|obj| obj.get("height"))
                        .and_then(Value::as_u64)
                });
            if let Some(h) = height {
                WsPushAction::HeaderTip(h)
            } else {
                WsPushAction::None
            }
        }
        "blockchain.address.subscribe" => {
            let Some(arr) = params.and_then(Value::as_array) else {
                return WsPushAction::None;
            };
            let Some(addr_hash) = arr.first().and_then(Value::as_str) else {
                return WsPushAction::None;
            };
            let new_status = arr.get(1).and_then(Value::as_str).map(str::to_string);
            let key = addr_hash.to_ascii_lowercase();
            let changed = match addr_status_cache.get(&key) {
                Some(prev) => prev != &new_status,
                None => true,
            };
            addr_status_cache.insert(key, new_status);
            if changed {
                WsPushAction::TriggerSync {
                    include_pending_mints: true,
                }
            } else {
                WsPushAction::None
            }
        }
        "blockchain.dsproof.subscribe" => WsPushAction::TriggerSync {
            include_pending_mints: false,
        },
        _ => WsPushAction::None,
    }
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
async fn apply_ws_action(action: WsPushAction) {
    match action {
        WsPushAction::None => {}
        WsPushAction::HeaderTip(height) => {
            let prev = *SCRUPLE_WALLET.resolve().l1_chain_height().peek();
            if height > prev {
                SCRUPLE_WALLET.resolve().l1_chain_height().set(height);
                // Refresh confirmations/maturity and pending deposits on new blocks.
                run_incremental_push_sync(true).await;
            }
        }
        WsPushAction::TriggerSync {
            include_pending_mints,
        } => {
            crate::platform::timer::sleep_ms(WS_SYNC_DEBOUNCE_MS).await;
            run_incremental_push_sync(include_pending_mints).await;
        }
    }
}

#[cfg_attr(
    all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))),
    allow(dead_code)
)]
async fn run_incremental_push_sync(include_pending_mints: bool) {
    let Some(_op) = try_acquire_operation("Updating Scruple balance…") else {
        return;
    };
    let mut guard = SCRUPLE_ENGINES.lock().await;
    if let Some(ref mut pair) = *guard {
        let _ = pair.onchain.sync().await;
        if include_pending_mints && !pair.ecash.state().pending_mint_quotes.is_empty() {
            let _ = recover_ecash_with_block_tracking(pair, true).await;
        }
        sync_signals_from_engines(pair);
    }
}

#[cfg(feature = "scruple_native")]
async fn run_ws_session(
    ws_url: &str,
    addr_hashes: &[String],
    session_gen: u64,
    ws_gen: u64,
) -> bool {
    use crate::platform::http::{active_socks5_proxy, Socks5ProxyTarget};

    let parsed = match reqwest::Url::parse(ws_url) {
        Ok(u) => u,
        Err(_) => {
            SCRUPLE_WALLET
                .resolve()
                .electrum_transport_mode()
                .set(ElectrumTransportMode::HttpPolling);
            return false;
        }
    };
    let target_host = parsed.host_str().unwrap_or_default().to_string();
    let target_port = parsed.port_or_known_default().unwrap_or(443);
    let is_onion = target_host.ends_with(".onion");

    let proxy = active_socks5_proxy();
    match proxy {
        Socks5ProxyTarget::FailedClosed(reason) => {
            log::warn!("Scruple Electrum WS disabled (proxy failed closed): {reason}");
            SCRUPLE_WALLET
                .resolve()
                .electrum_transport_mode()
                .set(ElectrumTransportMode::Offline);
            false
        }
        Socks5ProxyTarget::NonSocksProxy => {
            SCRUPLE_WALLET
                .resolve()
                .electrum_transport_mode()
                .set(ElectrumTransportMode::ProxiedHttpPolling);
            // Stay cleanly on proxied HTTP polling without direct clearnet WS leakage.
            crate::platform::timer::sleep_ms(30_000).await;
            true
        }
        Socks5ProxyTarget::Socks5h {
            host,
            port,
            onion_only,
        } if !onion_only || is_onion => {
            let tcp = match tokio_socks::tcp::Socks5Stream::connect(
                (host.as_str(), port),
                (target_host.as_str(), target_port),
            )
            .await
            {
                Ok(s) => s.into_inner(),
                Err(e) => {
                    log::debug!("Scruple Electrum WS SOCKS5h connect failed: {e}");
                    SCRUPLE_WALLET
                        .resolve()
                        .electrum_transport_mode()
                        .set(ElectrumTransportMode::ProxiedHttpPolling);
                    return false;
                }
            };
            let stream = match tokio_tungstenite::client_async_tls(ws_url, tcp).await {
                Ok((ws, _)) => ws,
                Err(e) => {
                    log::debug!("Scruple Electrum WS TLS handshake over SOCKS5h failed: {e}");
                    SCRUPLE_WALLET
                        .resolve()
                        .electrum_transport_mode()
                        .set(ElectrumTransportMode::ProxiedHttpPolling);
                    return false;
                }
            };
            SCRUPLE_WALLET
                .resolve()
                .electrum_transport_mode()
                .set(ElectrumTransportMode::LiveWebSocketTor);
            pump_native_ws(stream, addr_hashes, session_gen, ws_gen).await
        }
        Socks5ProxyTarget::Direct | Socks5ProxyTarget::Socks5h { .. } => {
            if is_onion {
                SCRUPLE_WALLET
                    .resolve()
                    .electrum_transport_mode()
                    .set(ElectrumTransportMode::Offline);
                return false;
            }
            let stream = match tokio_tungstenite::connect_async(ws_url).await {
                Ok((ws, _)) => ws,
                Err(e) => {
                    log::debug!("Scruple Electrum WS connect failed: {e}");
                    SCRUPLE_WALLET
                        .resolve()
                        .electrum_transport_mode()
                        .set(ElectrumTransportMode::HttpPolling);
                    return false;
                }
            };
            SCRUPLE_WALLET
                .resolve()
                .electrum_transport_mode()
                .set(ElectrumTransportMode::LiveWebSocket);
            pump_native_ws(stream, addr_hashes, session_gen, ws_gen).await
        }
    }
}

#[cfg(feature = "scruple_native")]
async fn pump_native_ws<S>(
    mut ws: tokio_tungstenite::WebSocketStream<S>,
    addr_hashes: &[String],
    session_gen: u64,
    ws_gen: u64,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    for payload in build_subscribe_payloads(addr_hashes) {
        if ws.send(Message::Text(payload.into())).await.is_err() {
            return false;
        }
    }

    let mut addr_status_cache = HashMap::new();
    let mut last_ping_ms = crate::platform::timestamp::now_millis();

    loop {
        if !is_generation_live(session_gen, ws_gen) {
            let _ = ws.close(None).await;
            return true;
        }

        let next_frame = tokio::select! {
            msg = ws.next() => msg,
            _ = crate::platform::timer::sleep_ms(WS_PING_INTERVAL_MS) => {
                if !is_generation_live(session_gen, ws_gen) {
                    let _ = ws.close(None).await;
                    return true;
                }
                if ws.send(Message::Text(build_ping_payload().into())).await.is_err() {
                    break;
                }
                last_ping_ms = crate::platform::timestamp::now_millis();
                continue;
            }
        };

        match next_frame {
            Some(Ok(Message::Text(txt))) => {
                let action = handle_ws_message(txt.as_str(), &mut addr_status_cache);
                apply_ws_action(action).await;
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

        let now_ms = crate::platform::timestamp::now_millis();
        if now_ms.saturating_sub(last_ping_ms) >= u64::from(WS_PING_INTERVAL_MS) {
            if ws.send(Message::Text(build_ping_payload().into())).await.is_err() {
                break;
            }
            last_ping_ms = now_ms;
        }
    }
    SCRUPLE_WALLET
        .resolve()
        .electrum_transport_mode()
        .set(ElectrumTransportMode::HttpPolling);
    true
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
mod web_ws {
    use super::*;
    use std::cell::RefCell;
    use tokio::sync::mpsc;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::JsCast;
    use web_sys::{CloseEvent, ErrorEvent, MessageEvent, WebSocket};

    #[allow(dead_code)]
    struct ActiveWebSocket {
        socket: WebSocket,
        _onopen: Closure<dyn FnMut(web_sys::Event)>,
        _onmessage: Closure<dyn FnMut(MessageEvent)>,
        _onerror: Closure<dyn FnMut(ErrorEvent)>,
        _onclose: Closure<dyn FnMut(CloseEvent)>,
    }

    thread_local! {
        static ACTIVE_WS: RefCell<Option<ActiveWebSocket>> = const { RefCell::new(None) };
    }

    pub fn close_active_socket() {
        let prev = ACTIVE_WS.with(|cell| cell.borrow_mut().take());
        if let Some(active) = prev {
            active.socket.set_onopen(None);
            active.socket.set_onmessage(None);
            active.socket.set_onerror(None);
            active.socket.set_onclose(None);
            let _ = active.socket.close();
            // Drop closures safely on the next microtask so an in-flight JS event handler
            // cannot free its own wasm function table slot mid-call.
            wasm_bindgen_futures::spawn_local(async move {
                drop(active);
            });
        }
    }

    pub async fn run_web_ws_session(
        ws_url: &str,
        addr_hashes: &[String],
        session_gen: u64,
        ws_gen: u64,
    ) -> bool {
        close_active_socket();
        let Ok(ws) = WebSocket::new(ws_url) else {
            SCRUPLE_WALLET
                .resolve()
                .electrum_transport_mode()
                .set(ElectrumTransportMode::HttpPolling);
            return false;
        };

        let (tx, mut rx) = mpsc::channel::<Option<String>>(64);
        let subscribe_payloads = build_subscribe_payloads(addr_hashes);
        let ws_open = ws.clone();
        let onopen = Closure::wrap(Box::new(move |_ev: web_sys::Event| {
            SCRUPLE_WALLET
                .resolve()
                .electrum_transport_mode()
                .set(ElectrumTransportMode::LiveWebSocket);
            for payload in &subscribe_payloads {
                let _ = ws_open.send_with_str(payload);
            }
        }) as Box<dyn FnMut(web_sys::Event)>);

        let tx_msg = tx.clone();
        let onmessage = Closure::wrap(Box::new(move |ev: MessageEvent| {
            if let Some(txt) = ev.data().as_string() {
                let _ = tx_msg.try_send(Some(txt));
            }
        }) as Box<dyn FnMut(MessageEvent)>);

        let tx_err = tx.clone();
        let onerror = Closure::wrap(Box::new(move |_ev: ErrorEvent| {
            let _ = tx_err.try_send(None);
        }) as Box<dyn FnMut(ErrorEvent)>);

        let tx_close = tx;
        let onclose = Closure::wrap(Box::new(move |_ev: CloseEvent| {
            let _ = tx_close.try_send(None);
        }) as Box<dyn FnMut(CloseEvent)>);

        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
        ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        ACTIVE_WS.with(|cell| {
            *cell.borrow_mut() = Some(ActiveWebSocket {
                socket: ws.clone(),
                _onopen: onopen,
                _onmessage: onmessage,
                _onerror: onerror,
                _onclose: onclose,
            });
        });

        let mut addr_status_cache = HashMap::new();
        let mut saw_message_or_open = false;

        loop {
            if !is_generation_live(session_gen, ws_gen) {
                close_active_socket();
                return true;
            }
            use futures::FutureExt;
            let recv_fut = rx.recv().fuse();
            let ping_fut = crate::platform::timer::sleep_ms(WS_PING_INTERVAL_MS).fuse();
            futures::pin_mut!(recv_fut, ping_fut);
            futures::select! {
                msg = recv_fut => {
                    match msg {
                        Some(Some(txt)) => {
                            saw_message_or_open = true;
                            let action = handle_ws_message(&txt, &mut addr_status_cache);
                            apply_ws_action(action).await;
                        }
                        Some(None) | None => break,
                    }
                }
                _ = ping_fut => {
                    if !is_generation_live(session_gen, ws_gen) {
                        break;
                    }
                    if ws.ready_state() == WebSocket::OPEN {
                        saw_message_or_open = true;
                        if ws.send_with_str(&build_ping_payload()).is_err() {
                            break;
                        }
                    } else if ws.ready_state() != WebSocket::CONNECTING {
                        break;
                    }
                }
            }
        }

        close_active_socket();
        SCRUPLE_WALLET
            .resolve()
            .electrum_transport_mode()
            .set(ElectrumTransportMode::HttpPolling);
        saw_message_or_open
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
async fn run_ws_session(
    ws_url: &str,
    addr_hashes: &[String],
    session_gen: u64,
    ws_gen: u64,
) -> bool {
    web_ws::run_web_ws_session(ws_url, addr_hashes, session_gen, ws_gen).await
}

#[cfg(all(not(feature = "scruple_native"), not(all(feature = "web", target_arch = "wasm32"))))]
async fn run_ws_session(
    _ws_url: &str,
    _addr_hashes: &[String],
    _session_gen: u64,
    _ws_gen: u64,
) -> bool {
    SCRUPLE_WALLET
        .resolve()
        .electrum_transport_mode()
        .set(ElectrumTransportMode::HttpPolling);
    crate::platform::timer::sleep_ms(30_000).await;
    false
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
    fn parses_header_address_and_dsproof_notifications_with_status_diff() {
        let mut cache = HashMap::new();
        assert_eq!(
            handle_ws_message(
                r#"{"jsonrpc":"2.0","method":"blockchain.headers.subscribe","params":[{"height":142810,"hash":"aa"}]}"#,
                &mut cache
            ),
            WsPushAction::HeaderTip(142_810)
        );
        let addr_msg = r#"{"jsonrpc":"2.0","method":"blockchain.address.subscribe","params":["aabb","status1"]}"#;
        assert_eq!(
            handle_ws_message(addr_msg, &mut cache),
            WsPushAction::TriggerSync {
                include_pending_mints: true
            }
        );
        // Same status hash does not re-trigger sync.
        assert_eq!(handle_ws_message(addr_msg, &mut cache), WsPushAction::None);
        // Updated status hash triggers sync immediately.
        assert_eq!(
            handle_ws_message(
                r#"{"jsonrpc":"2.0","method":"blockchain.address.subscribe","params":["aabb","status2"]}"#,
                &mut cache
            ),
            WsPushAction::TriggerSync {
                include_pending_mints: true
            }
        );
        assert_eq!(
            handle_ws_message(
                r#"{"jsonrpc":"2.0","method":"blockchain.dsproof.subscribe","params":[{}]}"#,
                &mut cache
            ),
            WsPushAction::TriggerSync {
                include_pending_mints: false
            }
        );
    }
}
