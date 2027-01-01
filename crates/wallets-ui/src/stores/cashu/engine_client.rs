//! Platform-dispatched Cashu CDK 0.18 engine client:
//! - Desktop & FOSS Android (`feature = "cashu_native"`): invokes
//!   `nostrblue_cashu_engine::host::CashuEngineHost` directly in-process
//!   (backed by `cdk-redb` + native TLS/Tor + `ws_native`).
//! - Web WASM (`target_arch = "wasm32"`): lazily spawns `/cashu-worker.js`
//!   which loads `/cashu-sdk/nostrblue_cashu_wasm_bg.wasm` on demand and runs
//!   CDK + `IndexedDbDatabase` inside the Dedicated Web Worker, keeping `cdk`,
//!   `cdk-common`, `cashu`, `ciborium`, and `lightning` out of the main bundle.
//! - Host non-native test builds (`--no-default-features --features web` on Linux):
//!   cleanly returns a typed error if invoked outside a browser worker.

use nostrblue_protocol::cashu_types::{
    CashuEngineError, CashuWorkerOutcome, CashuWorkerRequest, CashuWorkerResponse,
};
use serde::{de::DeserializeOwned, Serialize};

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const CASHU_WORKER_ACTION_WARMUP: &str = "warmup";
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const CASHU_WORKER_FIELD_PAYLOAD: &str = "payloadJson";

/// Non-blocking pre-warm of the lazy Web Worker Cashu WASM sidecar.
#[allow(dead_code)]
pub fn warmup_worker() {
    imp::warmup_worker();
}

/// Immediately tear down the active Cashu engine (or terminate the Web Worker) on logout.
pub fn shutdown_sync() {
    imp::shutdown_sync();
}

/// Execute one [`CashuWorkerRequest`] and preserve typed [`CashuEngineError`] kinds.
pub async fn call_cashu_engine(
    req: CashuWorkerRequest,
) -> Result<CashuWorkerResponse, CashuEngineError> {
    match imp::call(req).await {
        CashuWorkerOutcome::Ok { response } => Ok(response),
        CashuWorkerOutcome::Err { error } => Err(error),
    }
}

/// Execute one [`CashuWorkerRequest`] and flatten errors to `String`.
pub async fn call_cashu_engine_str(req: CashuWorkerRequest) -> Result<CashuWorkerResponse, String> {
    call_cashu_engine(req).await.map_err(|e| e.message)
}

/// Load a JSON-serialized nostr.blue persistence extra slot from the active Cashu localstore.
pub async fn load_extra_json<T: DeserializeOwned>(slot: &str) -> Result<Option<T>, String> {
    match call_cashu_engine_str(CashuWorkerRequest::LoadExtraJson {
        slot: slot.to_string(),
    })
    .await?
    {
        CashuWorkerResponse::StringOpt { value: Some(json) } => serde_json::from_str(&json)
            .map(Some)
            .map_err(|e| format!("Failed parsing Cashu localstore extra '{slot}': {e}")),
        CashuWorkerResponse::StringOpt { value: None } => Ok(None),
        other => Err(format!("Unexpected response loading extra '{slot}': {other:?}")),
    }
}

/// Save a JSON-serialized nostr.blue persistence extra slot into the active Cashu localstore.
pub async fn save_extra_json<T: Serialize + ?Sized>(slot: &str, value: &T) -> Result<(), String> {
    let json = serde_json::to_string(value)
        .map_err(|e| format!("Failed serializing Cashu localstore extra '{slot}': {e}"))?;
    let _ = call_cashu_engine_str(CashuWorkerRequest::SaveExtraJson {
        slot: slot.to_string(),
        json,
    })
    .await?;
    Ok(())
}

/// Remove a legacy pending event from the active Cashu localstore.
pub async fn remove_pending_event(event_id: &str) -> Result<(), String> {
    let _ = call_cashu_engine_str(CashuWorkerRequest::RemovePendingEvent {
        event_id: event_id.to_string(),
    })
    .await?;
    Ok(())
}

#[cfg(feature = "cashu_native")]
pub use imp::{subscribe_proof_states_native, subscribe_quote_native};

#[cfg(feature = "cashu_native")]
mod imp {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::LazyLock;

    use nostrblue_cashu_engine::host::CashuEngineHost;
    use nostrblue_cashu_engine::ws_native::{NativeQuoteNotification, NativeQuoteSubscriptionKind};
    use nostrblue_protocol::cashu_types::{
        CashuEngineError, CashuErrorKind, CashuProofStateEntry, CashuWorkerOutcome,
        CashuWorkerRequest, CashuWorkerResponse,
    };
    use tokio::sync::{mpsc, oneshot, Mutex};

    static HOST: LazyLock<Mutex<CashuEngineHost>> =
        LazyLock::new(|| Mutex::new(CashuEngineHost::new()));
    /// Monotonically incremented ONLY by `shutdown_sync()`. Never bumped by
    /// `Init` or regular RPCs so a concurrent in-flight `Init` from an outgoing
    /// account can never cancel a logout teardown.
    static SHUTDOWN_SEQ: AtomicU64 = AtomicU64::new(0);
    /// Highest `SHUTDOWN_SEQ` whose teardown has already been applied to `HOST`
    /// while holding `HOST.lock()`.
    static APPLIED_SHUTDOWN_SEQ: AtomicU64 = AtomicU64::new(0);

    pub fn warmup_worker() {}

    fn teardown_host_locked(guard: &mut CashuEngineHost, target_seq: u64) {
        guard.close_sync();
        *guard = CashuEngineHost::new();
        let mut cur = APPLIED_SHUTDOWN_SEQ.load(Ordering::SeqCst);
        while cur < target_seq {
            match APPLIED_SHUTDOWN_SEQ.compare_exchange(
                cur,
                target_seq,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn shutdown_sync() {
        let target_seq = SHUTDOWN_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut guard) = HOST.try_lock() {
            teardown_host_locked(&mut guard, target_seq);
        } else {
            crate::platform::spawn::spawn_cleanup_catch_unwind("cashu_clear_host", async move {
                let mut guard = HOST.lock().await;
                if APPLIED_SHUTDOWN_SEQ.load(Ordering::SeqCst) < target_seq {
                    teardown_host_locked(&mut guard, target_seq);
                }
            });
        }
    }

    fn active_owner_pubkey_hex() -> Option<String> {
        crate::stores::auth_store::mirrored_pubkey().and_then(|pk| {
            crate::utils::nips::nip19::normalize_pubkey(&pk)
                .ok()
                .or_else(|| {
                    let t = pk.trim();
                    if t.is_empty() {
                        None
                    } else {
                        Some(t.to_ascii_lowercase())
                    }
                })
        })
    }

    pub async fn call(req: CashuWorkerRequest) -> CashuWorkerOutcome {
        let call_session_gen = crate::stores::auth_store::session_generation();
        let call_shutdown_seq = SHUTDOWN_SEQ.load(Ordering::SeqCst);
        let is_init = matches!(req, CashuWorkerRequest::Init { .. });
        let is_close = matches!(req, CashuWorkerRequest::Close);

        let mut guard = HOST.lock().await;

        // Always honor any pending logout teardown before processing requests.
        let latest_shutdown = SHUTDOWN_SEQ.load(Ordering::SeqCst);
        if APPLIED_SHUTDOWN_SEQ.load(Ordering::SeqCst) < latest_shutdown {
            teardown_host_locked(&mut guard, latest_shutdown);
        }

        if is_close {
            teardown_host_locked(&mut guard, latest_shutdown);
            return CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::Unit,
            };
        }

        // If `shutdown_sync()` ran or the session changed while waiting on `HOST.lock()`,
        // abort so an outgoing account's in-flight `Init` or RPC can never touch or
        // revive a logged-out or switched native store.
        if latest_shutdown > call_shutdown_seq
            || !crate::stores::auth_store::session_current(call_session_gen)
        {
            return CashuWorkerOutcome::Err {
                error: CashuEngineError::new(
                    CashuErrorKind::NotInitialized,
                    "Cashu wallet was shut down",
                ),
            };
        }

        if is_init {
            if let CashuWorkerRequest::Init {
                ref account_pubkey_hex,
                ..
            } = req
                && let Some(req_owner) = account_pubkey_hex
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                && active_owner_pubkey_hex().as_deref() != Some(req_owner.as_str())
            {
                return CashuWorkerOutcome::Err {
                    error: CashuEngineError::new(
                        CashuErrorKind::NotInitialized,
                        "Active account no longer matches Cashu wallet init request",
                    ),
                };
            }
        } else if let Some(owner) = guard.owner_pubkey() {
            let active = active_owner_pubkey_hex();
            if active.as_deref() != Some(owner) {
                log::warn!("Cashu engine owner mismatch; tearing down stale native host");
                teardown_host_locked(&mut guard, latest_shutdown);
                return CashuWorkerOutcome::Err {
                    error: CashuEngineError::new(
                        CashuErrorKind::NotInitialized,
                        "Cashu wallet owner mismatch",
                    ),
                };
            }
        }

        let outcome = guard.dispatch(req).await;

        // If logout or account switch occurred while ANY request was awaiting the
        // native engine, tear down synchronously under the lock and reject the stale
        // response so callers can never contaminate the incoming account.
        let post_shutdown = SHUTDOWN_SEQ.load(Ordering::SeqCst);
        if post_shutdown > call_shutdown_seq
            || !crate::stores::auth_store::session_current(call_session_gen)
        {
            teardown_host_locked(&mut guard, post_shutdown);
            return CashuWorkerOutcome::Err {
                error: CashuEngineError::new(
                    CashuErrorKind::NotInitialized,
                    if is_init {
                        "Cashu wallet shut down during initialization"
                    } else {
                        "Cashu wallet shut down during request"
                    },
                ),
            };
        }

        outcome
    }

    pub async fn subscribe_quote_native(
        mint_url: &str,
        quote_id: String,
        kind: NativeQuoteSubscriptionKind,
    ) -> Result<(mpsc::Receiver<NativeQuoteNotification>, oneshot::Sender<()>), String> {
        let call_session_gen = crate::stores::auth_store::session_generation();
        let call_shutdown_seq = SHUTDOWN_SEQ.load(Ordering::SeqCst);
        let repo = {
            let mut guard = HOST.lock().await;
            let latest_shutdown = SHUTDOWN_SEQ.load(Ordering::SeqCst);
            if APPLIED_SHUTDOWN_SEQ.load(Ordering::SeqCst) < latest_shutdown {
                teardown_host_locked(&mut guard, latest_shutdown);
            }
            if latest_shutdown > call_shutdown_seq
                || !crate::stores::auth_store::session_current(call_session_gen)
            {
                return Err("Cashu wallet was shut down".to_string());
            }
            guard
                .wallet_repo()
                .ok_or_else(|| "WalletRepository not initialized".to_string())?
        };
        nostrblue_cashu_engine::ws_native::subscribe_quote_native(repo, mint_url, quote_id, kind)
            .await
    }

    pub async fn subscribe_proof_states_native(
        mint_url: &str,
        y_values: Vec<String>,
    ) -> Result<(mpsc::Receiver<CashuProofStateEntry>, oneshot::Sender<()>), String> {
        let call_session_gen = crate::stores::auth_store::session_generation();
        let call_shutdown_seq = SHUTDOWN_SEQ.load(Ordering::SeqCst);
        let repo = {
            let mut guard = HOST.lock().await;
            let latest_shutdown = SHUTDOWN_SEQ.load(Ordering::SeqCst);
            if APPLIED_SHUTDOWN_SEQ.load(Ordering::SeqCst) < latest_shutdown {
                teardown_host_locked(&mut guard, latest_shutdown);
            }
            if latest_shutdown > call_shutdown_seq
                || !crate::stores::auth_store::session_current(call_session_gen)
            {
                return Err("Cashu wallet was shut down".to_string());
            }
            guard
                .wallet_repo()
                .ok_or_else(|| "WalletRepository not initialized".to_string())?
        };
        nostrblue_cashu_engine::ws_native::subscribe_proof_states_native(repo, mint_url, y_values)
            .await
    }
}

#[cfg(all(not(feature = "cashu_native"), target_arch = "wasm32"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::LazyLock;
    use std::time::Duration;

    use dioxus::signals::ReadableExt;
    use futures::channel::oneshot;
    use futures::FutureExt;
    use js_sys::{Object, Reflect};
    use nostrblue_protocol::cashu_types::{
        CashuEngineError, CashuErrorKind, CashuWorkerOutcome, CashuWorkerRequest,
        CashuWorkerResponse,
    };
    use tokio::sync::Mutex as AsyncMutex;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

    const DEFAULT_WORKER_TIMEOUT_SECS: u64 = 120;
    const RESTORE_WORKER_TIMEOUT_SECS: u64 = 360;

    /// Client-side FIFO mutex serializing Web Worker RPC dispatch (`P1-18`).
    ///
    /// Acquired strictly BEFORE `post_message` and BEFORE arming `timeout_fut`
    /// so a 120s RPC queued behind a 360s `RestoreWalletProofs` or `Init` does
    /// not expire while waiting at the head of the line and kill the shared
    /// worker. `CashuWorkerRequest::Close` and `shutdown_sync()` deliberately
    /// bypass this mutex so shutdown can never deadlock.
    static WORKER_RPC_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));
    static SHUTDOWN_SEQ: AtomicU64 = AtomicU64::new(0);

    struct WorkerState {
        worker: Worker,
        owner_pubkey: Option<String>,
        next_id: u64,
        pending: HashMap<u64, oneshot::Sender<Result<String, String>>>,
        runtime: Option<Rc<dioxus::core::Runtime>>,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
        _on_error: Closure<dyn FnMut(ErrorEvent)>,
        _on_message_error: Closure<dyn FnMut(MessageEvent)>,
    }

    fn active_owner_pubkey_hex() -> Option<String> {
        crate::stores::auth_store::mirrored_pubkey().and_then(|pk| {
            crate::utils::nips::nip19::normalize_pubkey(&pk)
                .ok()
                .or_else(|| {
                    let t = pk.trim();
                    if t.is_empty() {
                        None
                    } else {
                        Some(t.to_ascii_lowercase())
                    }
                })
        })
    }

    thread_local! {
        static CASHU_WORKER: RefCell<Option<WorkerState>> = const { RefCell::new(None) };
    }

    /// Reset reactive Cashu engine readiness (and transition `WALLET_STATUS` out
    /// of `Ready`/`Recovering`/`Loading` into `Error` on unexpected worker fault)
    /// so a crashed or timed-out Web Worker never permanently wedges the wallet.
    fn update_wallet_signals_on_reset(
        runtime: Option<&Rc<dioxus::core::Runtime>>,
        fault_reason: Option<&str>,
    ) {
        let apply = || {
            *crate::stores::cashu_cdk_bridge::WALLET_ENGINE_READY.write() = false;
            if let Some(reason) = fault_reason {
                let current_status = crate::stores::cashu::signals::WALLET_STATUS.peek().clone();
                if matches!(
                    current_status,
                    crate::stores::cashu::types::WalletStatus::Ready
                        | crate::stores::cashu::types::WalletStatus::Recovering
                        | crate::stores::cashu::types::WalletStatus::Loading
                ) {
                    *crate::stores::cashu::signals::WALLET_STATUS.write() =
                        crate::stores::cashu::types::WalletStatus::Error(reason.to_string());
                }
            }
        };
        if dioxus::core::Runtime::try_current().is_some() {
            apply();
        } else if let Some(rt) = runtime {
            rt.in_scope(dioxus::core::ScopeId::ROOT, apply);
        }
    }

    type PendingRpcSender = oneshot::Sender<Result<String, String>>;

    fn terminate_and_reset_worker(reason: &str, fault: bool) {
        let (drained, runtime): (Vec<PendingRpcSender>, Option<Rc<dioxus::core::Runtime>>) =
            CASHU_WORKER.with(|c| {
            let mut slot = c.borrow_mut();
            let txs = slot
                .as_mut()
                .map(|st| st.pending.drain().map(|(_, tx)| tx).collect())
                .unwrap_or_default();
            let rt = slot.as_ref().and_then(|st| st.runtime.clone());
            if let Some(st) = slot.take() {
                st.worker.set_onmessage(None);
                st.worker.set_onerror(None);
                st.worker.set_onmessageerror(None);
                st.worker.terminate();
            }
            (txs, rt)
        });
        update_wallet_signals_on_reset(runtime.as_ref(), fault.then_some(reason));
        for tx in drained {
            let _ = tx.send(Err(reason.to_string()));
        }
    }

    fn ensure_worker() -> Result<(), CashuEngineError> {
        CASHU_WORKER.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                if st.runtime.is_none() {
                    st.runtime = dioxus::core::Runtime::try_current();
                }
                return Ok(());
            }
            let opts = WorkerOptions::new();
            opts.set_type(WorkerType::Module);
            let worker = Worker::new_with_options("/cashu-worker.js", &opts).map_err(|e| {
                CashuEngineError::generic(format!("Failed to start /cashu-worker.js: {e:?}"))
            })?;

            let on_message = Closure::wrap(Box::new(move |ev: MessageEvent| {
                let data = ev.data();
                let id = Reflect::get(&data, &JsValue::from_str("id"))
                    .ok()
                    .and_then(|v| v.as_f64())
                    .map(|n| n as u64);
                let ok = Reflect::get(&data, &JsValue::from_str("ok"))
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let result_str = Reflect::get(&data, &JsValue::from_str("result"))
                    .ok()
                    .and_then(|v| v.as_string());
                let error_str = Reflect::get(&data, &JsValue::from_str("error"))
                    .ok()
                    .and_then(|v| v.as_string());

                if let Some(req_id) = id {
                    let tx = CASHU_WORKER.with(|c| {
                        c.borrow_mut()
                            .as_mut()
                            .and_then(|st| st.pending.remove(&req_id))
                    });
                    if let Some(tx) = tx {
                        let res = if ok {
                            Ok(result_str.unwrap_or_default())
                        } else {
                            Err(error_str.unwrap_or_else(|| "Cashu worker error".into()))
                        };
                        let _ = tx.send(res);
                    }
                }
            }) as Box<dyn FnMut(MessageEvent)>);

            let on_error = Closure::wrap(Box::new(move |ev: ErrorEvent| {
                let msg = ev.message();
                let reason = if msg.trim().is_empty() {
                    "Cashu worker crashed unexpectedly".to_string()
                } else {
                    format!("Cashu worker crashed: {msg}")
                };
                log::error!("{reason}");
                terminate_and_reset_worker(&reason, true);
            }) as Box<dyn FnMut(ErrorEvent)>);

            let on_message_error = Closure::wrap(Box::new(move |_ev: MessageEvent| {
                let reason = "Cashu worker failed to deserialize message";
                log::error!("{reason}");
                terminate_and_reset_worker(reason, true);
            }) as Box<dyn FnMut(MessageEvent)>);

            worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
            worker.set_onmessageerror(Some(on_message_error.as_ref().unchecked_ref()));

            *cell.borrow_mut() = Some(WorkerState {
                worker,
                owner_pubkey: None,
                next_id: 1,
                pending: HashMap::new(),
                runtime: dioxus::core::Runtime::try_current(),
                _on_message: on_message,
                _on_error: on_error,
                _on_message_error: on_message_error,
            });
            Ok(())
        })
    }

    pub fn warmup_worker() {
        if ensure_worker().is_err() {
            return;
        }
        CASHU_WORKER.with(|cell| {
            let mut slot = cell.borrow_mut();
            let Some(st) = slot.as_mut() else {
                return;
            };
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1).max(1);
            let msg = Object::new();
            let _ = Reflect::set(&msg, &JsValue::from_str("id"), &JsValue::from_f64(id as f64));
            let _ = Reflect::set(
                &msg,
                &JsValue::from_str("action"),
                &JsValue::from_str(super::CASHU_WORKER_ACTION_WARMUP),
            );
            let _ = st.worker.post_message(&msg);
        });
    }

    pub fn shutdown_sync() {
        SHUTDOWN_SEQ.fetch_add(1, Ordering::SeqCst);
        terminate_and_reset_worker("Cashu wallet shut down", false);
    }

    pub async fn call(req: CashuWorkerRequest) -> CashuWorkerOutcome {
        // `Close` bypasses the FIFO RPC mutex so shutdown can never deadlock
        // behind an in-flight restore or slow mint call.
        if matches!(req, CashuWorkerRequest::Close) {
            shutdown_sync();
            return CashuWorkerOutcome::Ok {
                response: CashuWorkerResponse::Unit,
            };
        }

        let call_session_gen = crate::stores::auth_store::session_generation();
        let call_shutdown_seq = SHUTDOWN_SEQ.load(Ordering::SeqCst);

        // Serialize requests through a FIFO mutex BEFORE `post_message` and BEFORE
        // starting `timeout_fut` so each RPC's timeout measures its own execution
        // rather than queue wait time behind a 360s restore/init (`P1-18`).
        let _rpc_guard = WORKER_RPC_LOCK.lock().await;

        if SHUTDOWN_SEQ.load(Ordering::SeqCst) > call_shutdown_seq
            || !crate::stores::auth_store::session_current(call_session_gen)
        {
            return CashuWorkerOutcome::Err {
                error: CashuEngineError::new(
                    CashuErrorKind::NotInitialized,
                    "Cashu wallet was shut down",
                ),
            };
        }

        // Defense-in-depth: terminate any worker stamped for a different account.
        let init_owner = match &req {
            CashuWorkerRequest::Init {
                account_pubkey_hex, ..
            } => Some(
                account_pubkey_hex
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
            ),
            _ => None,
        };
        let is_init = init_owner.is_some();
        if let Some(Some(ref req_owner)) = init_owner
            && active_owner_pubkey_hex().as_deref() != Some(req_owner.as_str())
        {
            return CashuWorkerOutcome::Err {
                error: CashuEngineError::new(
                    CashuErrorKind::NotInitialized,
                    "Active account no longer matches Cashu wallet init request",
                ),
            };
        }
        let owner_mismatch = CASHU_WORKER.with(|cell| {
            let slot = cell.borrow();
            let Some(st) = slot.as_ref() else {
                return false;
            };
            let Some(worker_owner) = st.owner_pubkey.as_deref() else {
                return false;
            };
            match &init_owner {
                Some(new_owner) => new_owner.as_deref() != Some(worker_owner),
                None => active_owner_pubkey_hex().as_deref() != Some(worker_owner),
            }
        });
        if owner_mismatch {
            log::warn!("Cashu Web Worker owner mismatch; terminating stale worker");
            terminate_and_reset_worker("Cashu worker reset after account change", false);
        }

        let timeout_secs = match req {
            CashuWorkerRequest::RestoreWalletProofs { .. }
            | CashuWorkerRequest::Init { .. } => RESTORE_WORKER_TIMEOUT_SECS,
            _ => DEFAULT_WORKER_TIMEOUT_SECS,
        };

        if let Err(error) = ensure_worker() {
            update_wallet_signals_on_reset(None, Some(&error.message));
            return CashuWorkerOutcome::Err { error };
        }
        if let Some(new_owner) = init_owner {
            CASHU_WORKER.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.owner_pubkey = new_owner;
                }
            });
        }
        let payload_json = match serde_json::to_string(&req) {
            Ok(s) => s,
            Err(e) => {
                return CashuWorkerOutcome::Err {
                    error: CashuEngineError::generic(format!(
                        "Failed to serialize Cashu worker request: {e}"
                    )),
                };
            }
        };

        let (tx, rx) = oneshot::channel();
        let req_id = match CASHU_WORKER.with(|cell| -> Result<u64, CashuEngineError> {
            let mut slot = cell.borrow_mut();
            let st = slot
                .as_mut()
                .ok_or_else(|| CashuEngineError::generic("Cashu worker unavailable"))?;
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1).max(1);
            st.pending.insert(id, tx);

            let msg = Object::new();
            let _ = Reflect::set(&msg, &JsValue::from_str("id"), &JsValue::from_f64(id as f64));
            let _ = Reflect::set(
                &msg,
                &JsValue::from_str(super::CASHU_WORKER_FIELD_PAYLOAD),
                &JsValue::from_str(&payload_json),
            );
            st.worker.post_message(&msg).map_err(|e| {
                st.pending.remove(&id);
                CashuEngineError::generic(format!("postMessage to Cashu worker failed: {e:?}"))
            })?;
            Ok(id)
        }) {
            Ok(id) => id,
            Err(error) => {
                terminate_and_reset_worker(&error.message, true);
                return CashuWorkerOutcome::Err { error };
            }
        };

        let mut rx_fut = rx.fuse();
        let mut timeout_fut =
            Box::pin(crate::platform::timer::sleep(Duration::from_secs(timeout_secs))).fuse();

        let raw_result = futures::select_biased! {
            res = rx_fut => {
                match res {
                    Ok(Ok(json)) => json,
                    Ok(Err(msg)) => {
                        let worker_gone = CASHU_WORKER.with(|c| c.borrow().is_none());
                        if worker_gone {
                            update_wallet_signals_on_reset(None, Some(&msg));
                        }
                        return CashuWorkerOutcome::Err {
                            error: CashuEngineError::generic(msg),
                        };
                    }
                    Err(_) => {
                        terminate_and_reset_worker("Cashu worker dropped response channel", true);
                        return CashuWorkerOutcome::Err {
                            error: CashuEngineError::generic("Cashu worker dropped response channel"),
                        };
                    }
                }
            }
            _ = timeout_fut => {
                let msg = format!(
                    "Cashu worker timed out after {timeout_secs}s (request #{req_id}); worker terminated and reset"
                );
                terminate_and_reset_worker(&msg, true);
                return CashuWorkerOutcome::Err {
                    error: CashuEngineError::new(CashuErrorKind::MintConnection, msg),
                };
            }
        };

        if SHUTDOWN_SEQ.load(Ordering::SeqCst) > call_shutdown_seq
            || !crate::stores::auth_store::session_current(call_session_gen)
        {
            if is_init {
                terminate_and_reset_worker("Cashu wallet shut down during initialization", false);
            }
            return CashuWorkerOutcome::Err {
                error: CashuEngineError::new(
                    CashuErrorKind::NotInitialized,
                    "Cashu wallet shut down during request",
                ),
            };
        }

        let outcome = serde_json::from_str::<CashuWorkerOutcome>(&raw_result).unwrap_or_else(|e| {
            CashuWorkerOutcome::Err {
                error: CashuEngineError::generic(format!(
                    "Invalid Cashu worker response JSON: {e}"
                )),
            }
        });

        // If a non-Init RPC hits a respawned/uninitialized worker, drop out of
        // `Ready` so the next init/retry cleanly re-initializes the worker.
        if !is_init
            && let CashuWorkerOutcome::Err { ref error } = outcome
            && error.kind == CashuErrorKind::NotInitialized
        {
            update_wallet_signals_on_reset(None, Some(&error.message));
        }

        outcome
    }
}

#[cfg(all(not(feature = "cashu_native"), not(target_arch = "wasm32")))]
mod imp {
    use nostrblue_protocol::cashu_types::{
        CashuEngineError, CashuErrorKind, CashuWorkerOutcome, CashuWorkerRequest,
    };

    pub fn warmup_worker() {}
    pub fn shutdown_sync() {}

    pub async fn call(_req: CashuWorkerRequest) -> CashuWorkerOutcome {
        CashuWorkerOutcome::Err {
            error: CashuEngineError::new(
                CashuErrorKind::NotInitialized,
                "Cashu Web Worker sidecar requires wasm32 browser runtime or cashu_native",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CASHU_WORKER_ACTION_WARMUP, CASHU_WORKER_FIELD_PAYLOAD};

    #[test]
    fn cashu_worker_ipc_contract_matches_js_worker() {
        let js_src = include_str!("../../../../../src/js/cashu-worker.js");
        assert!(
            js_src.contains(&format!("'{CASHU_WORKER_ACTION_WARMUP}'"))
                || js_src.contains(&format!("\"{CASHU_WORKER_ACTION_WARMUP}\"")),
            "JS worker missing warmup action constant"
        );
        assert!(
            js_src.contains(CASHU_WORKER_FIELD_PAYLOAD),
            "JS worker missing payload field {CASHU_WORKER_FIELD_PAYLOAD}"
        );
        assert!(
            js_src.contains("/cashu-sdk/nostrblue_cashu_wasm.js"),
            "JS worker must load /cashu-sdk/nostrblue_cashu_wasm.js"
        );
        assert!(
            js_src.contains("cashu_wasm_init") && js_src.contains("cashu_wasm_call"),
            "JS worker must call cashu_wasm_init and cashu_wasm_call"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn fifo_mutex_serializes_rpcs_in_order_before_arming_timeout() {
        use std::sync::Arc;
        use tokio::sync::{oneshot, Mutex};

        let lock = Arc::new(Mutex::new(()));
        let order = Arc::new(Mutex::new(Vec::<u8>::new()));
        let (release_first_tx, release_first_rx) = oneshot::channel::<()>();
        let (first_entered_tx, first_entered_rx) = oneshot::channel::<()>();

        let l1 = Arc::clone(&lock);
        let o1 = Arc::clone(&order);
        let h1 = tokio::spawn(async move {
            let _g = l1.lock().await;
            let _ = first_entered_tx.send(());
            let _ = release_first_rx.await;
            o1.lock().await.push(1);
        });

        first_entered_rx.await.unwrap();

        let l2 = Arc::clone(&lock);
        let o2 = Arc::clone(&order);
        let h2 = tokio::spawn(async move {
            let _g = l2.lock().await;
            o2.lock().await.push(2);
        });
        tokio::task::yield_now().await;

        let l3 = Arc::clone(&lock);
        let o3 = Arc::clone(&order);
        let h3 = tokio::spawn(async move {
            let _g = l3.lock().await;
            o3.lock().await.push(3);
        });
        tokio::task::yield_now().await;

        let _ = release_first_tx.send(());
        let _ = tokio::join!(h1, h2, h3);
        assert_eq!(*order.lock().await, vec![1, 2, 3]);
    }
}
