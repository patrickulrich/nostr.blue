//! Platform-dispatched Scruple (`XSL` / `℈`) unified engine client:
//! - Desktop & FOSS Android (`feature = "scruple_native"`): invokes
//!   `nostrblue_scruple::worker_dispatch::ScrupleEngineHost` directly in-process
//!   with native `NativeStarkProver` (`spawn_blocking`), OS file locking, and native TLS/Tor.
//! - Web WASM (`target_arch = "wasm32"`): lazily spawns `/scruple-worker.js` which loads
//!   `/scruple-sdk/nostrblue_scruple_wasm_bg.wasm` (`+simd128`) on demand, keeping
//!   `nostrblue-scruple`, `sqisign-rs`, `fips204`, `scruple-cash-core`, and Winterfell
//!   STARK proving completely out of the main Web WASM bundle and off the UI thread.
//! - Host non-native test builds (`--no-default-features --features web` on Linux):
//!   cleanly returns an error if invoked outside a browser worker.

use nostrblue_protocol::scruple_types::{
    ScrupleError, ScrupleProjectedSnapshot, ScrupleWorkerOutcome, ScrupleWorkerRequest,
    ScrupleWorkerResponse,
};

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const SCRUPLE_WORKER_ACTION_WARMUP: &str = "warmup";
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const SCRUPLE_WORKER_FIELD_PAYLOAD: &str = "payloadJson";

/// Non-blocking pre-warm of the lazy Web Worker Scruple WASM sidecar.
/// No-op on native builds.
pub fn warmup_worker() {
    imp::warmup_worker();
}

/// Immediately tear down active in-memory Scruple engines (or terminate the Web Worker) on logout.
pub fn shutdown_sync() {
    imp::shutdown_sync();
}

/// Execute one [`ScrupleWorkerRequest`] and return the full [`ScrupleWorkerOutcome`]
/// (preserving typed [`ScrupleError`] and optional updated snapshot on partial failure).
pub async fn call_scruple_engine(req: ScrupleWorkerRequest) -> ScrupleWorkerOutcome {
    imp::call(req).await
}

/// Convenience helper extracting `Ok(resp)` or applying any attached snapshot before returning `Err(err)`.
pub async fn call_scruple_engine_result(
    req: ScrupleWorkerRequest,
    apply_snapshot_on_err: impl FnOnce(ScrupleProjectedSnapshot),
) -> Result<ScrupleWorkerResponse, ScrupleError> {
    match imp::call(req).await {
        ScrupleWorkerOutcome::Ok { response } => Ok(response),
        ScrupleWorkerOutcome::Err { error, snapshot } => {
            if let Some(snap) = snapshot {
                apply_snapshot_on_err(*snap);
            }
            Err(error)
        }
    }
}

#[cfg(feature = "scruple_native")]
mod imp {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock};

    use nostrblue_protocol::scruple_types::{ScrupleWorkerOutcome, ScrupleWorkerRequest};
    use nostrblue_scruple::worker_dispatch::ScrupleEngineHost;
    use tokio::sync::Mutex;

    use crate::stores::scruple::operation_gate::update_operation_label;
    use crate::stores::scruple::prover::PlatformStarkProver;
    use crate::stores::scruple::storage::{PlatformScrupleStorage, VaultLockHandle};
    use crate::stores::scruple::transport::{PlatformScrupleClock, PlatformScrupleTransport};

    type NativeHost = ScrupleEngineHost<
        PlatformScrupleTransport,
        PlatformScrupleStorage,
        PlatformStarkProver,
        PlatformScrupleClock,
    >;

    /// Keeps the exclusive OS lockfile (`VaultLockHandle`) bound to the same `HOST`
    /// mutex as the active `ScrupleEngineHost` so the file lock can NEVER be dropped
    /// while an in-flight vault write is still running or superseded out-of-band.
    struct NativeHostState {
        host: NativeHost,
        vault_lock: Option<(String, VaultLockHandle)>,
    }

    impl NativeHostState {
        fn clear_all(&mut self) {
            self.host.clear_active();
            self.vault_lock = None;
        }

        fn ensure_vault_lock(&mut self, owner_pubkey: &str) -> Result<(), String> {
            let norm = owner_pubkey.trim().to_ascii_lowercase();
            if self.vault_lock.as_ref().is_some_and(|(pk, _)| pk == &norm) {
                return Ok(());
            }
            // Clear any prior account's engines BEFORE dropping its OS lockfile.
            self.host.clear_active();
            self.vault_lock = None;
            let lock = crate::stores::scruple::storage::try_acquire_vault_lock(&norm)?;
            self.vault_lock = Some((norm, lock));
            Ok(())
        }
    }

    static HOST: LazyLock<Mutex<NativeHostState>> = LazyLock::new(|| {
        Mutex::new(NativeHostState {
            host: ScrupleEngineHost::new_with_electrum_transport(
                Arc::new(PlatformScrupleTransport::ecash()),
                Arc::new(PlatformScrupleTransport::electrum()),
                Arc::new(PlatformScrupleStorage),
                Arc::new(PlatformStarkProver),
                Arc::new(PlatformScrupleClock),
            ),
            vault_lock: None,
        })
    });
    static HOST_GEN: AtomicU64 = AtomicU64::new(0);

    pub fn warmup_worker() {}

    pub fn shutdown_sync() {
        let clear_gen = HOST_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut guard) = HOST.try_lock() {
            guard.clear_all();
        } else {
            crate::platform::spawn::spawn_cleanup_catch_unwind("scruple_clear_host", async move {
                let mut guard = HOST.lock().await;
                if HOST_GEN.load(Ordering::SeqCst) == clear_gen {
                    guard.clear_all();
                }
            });
        }
    }

    fn active_owner_pubkey_hex() -> Option<String> {
        crate::stores::auth_store::mirrored_pubkey().map(|s| s.trim().to_ascii_lowercase())
    }

    pub async fn call(req: ScrupleWorkerRequest) -> ScrupleWorkerOutcome {
        if matches!(req, ScrupleWorkerRequest::Shutdown) {
            HOST_GEN.fetch_add(1, Ordering::SeqCst);
            let mut guard = HOST.lock().await;
            guard.clear_all();
            return ScrupleWorkerOutcome::Ok {
                response: nostrblue_protocol::scruple_types::ScrupleWorkerResponse::Ok,
            };
        }
        if let ScrupleWorkerRequest::Init {
            ref owner_pubkey, ..
        } = req
        {
            let owner_norm = owner_pubkey.trim().to_ascii_lowercase();
            let init_gen = HOST_GEN.fetch_add(1, Ordering::SeqCst) + 1;
            let mut guard = HOST.lock().await;
            if HOST_GEN.load(Ordering::SeqCst) != init_gen {
                return ScrupleWorkerOutcome::Err {
                    error: nostrblue_protocol::scruple_types::ScrupleError::Storage(
                        "Scruple wallet initialization superseded by logout or account switch"
                            .into(),
                    ),
                    snapshot: None,
                };
            }
            if let Err(msg) = guard.ensure_vault_lock(&owner_norm) {
                return ScrupleWorkerOutcome::Err {
                    error: nostrblue_protocol::scruple_types::ScrupleError::Storage(msg),
                    snapshot: None,
                };
            }
            let outcome = guard
                .host
                .dispatch(req, |label| update_operation_label(label))
                .await;
            if HOST_GEN.load(Ordering::SeqCst) != init_gen {
                guard.clear_all();
                return ScrupleWorkerOutcome::Err {
                    error: nostrblue_protocol::scruple_types::ScrupleError::Storage(
                        "Scruple wallet initialization superseded by logout or account switch"
                            .into(),
                    ),
                    snapshot: None,
                };
            }
            if guard.host.active_owner_pubkey().is_none() {
                guard.vault_lock = None;
            }
            return outcome;
        }
        let mut guard = HOST.lock().await;
        if !matches!(req, ScrupleWorkerRequest::Warmup)
            && let Some(owner) = guard.host.active_owner_pubkey()
        {
            let active = active_owner_pubkey_hex();
            if active.as_deref() != Some(owner.trim().to_ascii_lowercase().as_str()) {
                log::warn!("Scruple native host owner mismatch; clearing stale engines");
                guard.clear_all();
            }
        }
        guard
            .host
            .dispatch(req, |label| update_operation_label(label))
            .await
    }
}

#[cfg(all(not(feature = "scruple_native"), target_arch = "wasm32"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use dioxus::prelude::{ReadableExt, WritableExt};
    use futures::channel::oneshot;
    use futures::FutureExt;
    use js_sys::{Object, Reflect};
    use nostrblue_protocol::scruple_types::{
        ScrupleError, ScrupleWorkerOutcome, ScrupleWorkerPushEvent, ScrupleWorkerRequest,
    };
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

    use crate::stores::scruple::operation_gate::{
        set_proving_in_progress_with_detail, update_operation_label,
    };
    use crate::stores::scruple::signals::{
        ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
    };

    const DEFAULT_WORKER_TIMEOUT_SECS: u64 = 120;
    const RESTORE_WORKER_TIMEOUT_SECS: u64 = 360;

    static NEXT_WORKER_GEN: AtomicU64 = AtomicU64::new(1);

    struct WorkerState {
        worker_gen: u64,
        worker: Worker,
        owner_pubkey: Option<String>,
        next_id: u64,
        pending: HashMap<u64, oneshot::Sender<Result<String, String>>>,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
        _on_error: Closure<dyn FnMut(ErrorEvent)>,
        _on_message_error: Closure<dyn FnMut(MessageEvent)>,
    }

    fn active_owner_pubkey_hex() -> Option<String> {
        crate::stores::auth_store::mirrored_pubkey().map(|s| s.trim().to_ascii_lowercase())
    }

    fn is_stateless_or_init(req: &ScrupleWorkerRequest) -> bool {
        matches!(
            req,
            ScrupleWorkerRequest::Init { .. }
                | ScrupleWorkerRequest::Warmup
                | ScrupleWorkerRequest::Shutdown
                | ScrupleWorkerRequest::ClearObserverCache
                | ScrupleWorkerRequest::VerifyObserverTipBatch { .. }
                | ScrupleWorkerRequest::VerifyL1PaymentDetailed { .. }
        )
    }

    thread_local! {
        static SCRUPLE_WORKER: RefCell<Option<WorkerState>> = const { RefCell::new(None) };
        /// Client-side FIFO dispatch lock matching the single-flight `ENGINE_HOST` mutex
        /// inside `/scruple-worker.js`. Ensures each request's timeout begins only when it
        /// is actively dispatched so a 120s queued call can NEVER time out and kill an
        /// in-progress 360s `FullWalletRestore`.
        static DISPATCH_LOCK: Rc<tokio::sync::Mutex<()>> = Rc::new(tokio::sync::Mutex::new(()));
    }

    fn terminate_and_reset_worker(
        reason: &str,
        expected_gen: Option<u64>,
        mark_wallet_fault: bool,
    ) {
        let (terminated, drained): (bool, Vec<oneshot::Sender<Result<String, String>>>) =
            SCRUPLE_WORKER.with(|c| {
                let mut slot = c.borrow_mut();
                let matches = match (expected_gen, slot.as_ref()) {
                    (Some(exp), Some(st)) => st.worker_gen == exp,
                    (None, Some(_)) => true,
                    _ => false,
                };
                if !matches {
                    return (false, Vec::new());
                }
                let txs = slot
                    .as_mut()
                    .map(|st| st.pending.drain().map(|(_, tx)| tx).collect())
                    .unwrap_or_default();
                if let Some(st) = slot.take() {
                    st.worker.terminate();
                }
                (true, txs)
            });
        if terminated {
            set_proving_in_progress_with_detail(false, None);
        }
        for tx in drained {
            let _ = tx.send(Err(reason.to_string()));
        }
        if terminated && mark_wallet_fault && dioxus::core::Runtime::try_current().is_some() {
            let store = SCRUPLE_WALLET.resolve();
            let cur = store.status().peek().clone();
            if cur == ScrupleWalletStatus::Ready || cur == ScrupleWalletStatus::Loading {
                store
                    .status()
                    .set(ScrupleWalletStatus::Error(reason.to_string()));
            }
            store.last_error().set(Some(reason.to_string()));
        }
    }

    fn ensure_worker() -> Result<u64, ScrupleError> {
        SCRUPLE_WORKER.with(|cell| {
            if let Some(st) = cell.borrow().as_ref() {
                return Ok(st.worker_gen);
            }
            let worker_gen = NEXT_WORKER_GEN.fetch_add(1, Ordering::SeqCst);
            let opts = WorkerOptions::new();
            opts.set_type(WorkerType::Module);
            let worker = Worker::new_with_options("/scruple-worker.js", &opts).map_err(|e| {
                ScrupleError::Prover(format!("Failed to start /scruple-worker.js: {e:?}"))
            })?;

            let on_message = Closure::wrap(Box::new(move |ev: MessageEvent| {
                let is_current = SCRUPLE_WORKER.with(|c| {
                    c.borrow()
                        .as_ref()
                        .is_some_and(|st| st.worker_gen == worker_gen)
                });
                if !is_current {
                    return;
                }
                let data = ev.data();
                let msg_type = Reflect::get(&data, &JsValue::from_str("type"))
                    .ok()
                    .and_then(|v| v.as_string());

                if msg_type.as_deref() == Some("event") {
                    if let Some(evt_json) = Reflect::get(&data, &JsValue::from_str("eventJson"))
                        .ok()
                        .and_then(|v| v.as_string())
                        && let Ok(evt) = serde_json::from_str::<ScrupleWorkerPushEvent>(&evt_json)
                    {
                        match evt {
                            ScrupleWorkerPushEvent::ProvingState {
                                in_progress,
                                detail,
                            } => {
                                set_proving_in_progress_with_detail(in_progress, detail);
                            }
                            ScrupleWorkerPushEvent::OperationLabel { label } => {
                                update_operation_label(&label);
                            }
                        }
                    }
                    return;
                }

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
                    let tx = SCRUPLE_WORKER.with(|c| {
                        c.borrow_mut()
                            .as_mut()
                            .filter(|st| st.worker_gen == worker_gen)
                            .and_then(|st| st.pending.remove(&req_id))
                    });
                    if let Some(tx) = tx {
                        let res = if ok {
                            Ok(result_str.unwrap_or_default())
                        } else {
                            Err(error_str.unwrap_or_else(|| "Scruple worker error".into()))
                        };
                        let _ = tx.send(res);
                    }
                }
            }) as Box<dyn FnMut(MessageEvent)>);

            let on_error = Closure::wrap(Box::new(move |ev: ErrorEvent| {
                let msg = ev.message();
                terminate_and_reset_worker(
                    &format!("Scruple worker crashed: {msg}"),
                    Some(worker_gen),
                    true,
                );
            }) as Box<dyn FnMut(ErrorEvent)>);

            let on_message_error = Closure::wrap(Box::new(move |_ev: MessageEvent| {
                terminate_and_reset_worker(
                    "Scruple worker message deserialization error",
                    Some(worker_gen),
                    true,
                );
            }) as Box<dyn FnMut(MessageEvent)>);

            worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
            worker.set_onmessageerror(Some(on_message_error.as_ref().unchecked_ref()));

            *cell.borrow_mut() = Some(WorkerState {
                worker_gen,
                worker,
                owner_pubkey: None,
                next_id: 1,
                pending: HashMap::new(),
                _on_message: on_message,
                _on_error: on_error,
                _on_message_error: on_message_error,
            });
            Ok(worker_gen)
        })
    }

    pub fn warmup_worker() {
        if ensure_worker().is_err() {
            return;
        }
        SCRUPLE_WORKER.with(|cell| {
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
                &JsValue::from_str(super::SCRUPLE_WORKER_ACTION_WARMUP),
            );
            let _ = st.worker.post_message(&msg);
        });
    }

    pub fn shutdown_sync() {
        terminate_and_reset_worker("Scruple wallet shut down", None, false);
    }

    pub async fn call(req: ScrupleWorkerRequest) -> ScrupleWorkerOutcome {
        if matches!(req, ScrupleWorkerRequest::Shutdown) {
            shutdown_sync();
            return ScrupleWorkerOutcome::Ok {
                response: nostrblue_protocol::scruple_types::ScrupleWorkerResponse::Ok,
            };
        }
        if matches!(req, ScrupleWorkerRequest::Warmup) {
            warmup_worker();
            return ScrupleWorkerOutcome::Ok {
                response: nostrblue_protocol::scruple_types::ScrupleWorkerResponse::Ok,
            };
        }

        let gen_before_queue =
            SCRUPLE_WORKER.with(|c| c.borrow().as_ref().map(|st| st.worker_gen));

        // Acquire FIFO dispatch lock BEFORE starting this request's timeout so a 120s
        // queued request never times out and kills an active 360s `FullWalletRestore`.
        let dispatch_lock = DISPATCH_LOCK.with(Rc::clone);
        let _dispatch_guard = dispatch_lock.lock().await;

        if let Some(prev_gen) = gen_before_queue
            && !is_stateless_or_init(&req)
        {
            let still_same = SCRUPLE_WORKER.with(|c| {
                c.borrow()
                    .as_ref()
                    .is_some_and(|st| st.worker_gen == prev_gen)
            });
            if !still_same {
                return ScrupleWorkerOutcome::Err {
                    error: ScrupleError::Prover(
                        "Scruple worker was reset while this request was queued; re-initialize wallet"
                            .into(),
                    ),
                    snapshot: None,
                };
            }
        }

        let init_owner = match &req {
            ScrupleWorkerRequest::Init { owner_pubkey, .. } => {
                Some(owner_pubkey.trim().to_ascii_lowercase())
            }
            _ => None,
        };
        let owner_mismatch = SCRUPLE_WORKER.with(|cell| {
            let slot = cell.borrow();
            let Some(st) = slot.as_ref() else {
                return false;
            };
            let Some(worker_owner) = st.owner_pubkey.as_deref() else {
                return false;
            };
            match &init_owner {
                Some(new_owner) => new_owner.as_str() != worker_owner,
                None => active_owner_pubkey_hex().as_deref() != Some(worker_owner),
            }
        });
        if owner_mismatch {
            log::warn!("Scruple Web Worker owner mismatch; terminating stale worker");
            terminate_and_reset_worker("Scruple worker reset after account change", None, false);
        }

        let timeout_secs = match req {
            ScrupleWorkerRequest::FullWalletRestore { .. }
            | ScrupleWorkerRequest::RestoreEcashFederation { .. }
            | ScrupleWorkerRequest::Init { .. } => RESTORE_WORKER_TIMEOUT_SECS,
            _ => DEFAULT_WORKER_TIMEOUT_SECS,
        };

        let worker_gen = match ensure_worker() {
            Ok(g) => g,
            Err(error) => {
                return ScrupleWorkerOutcome::Err {
                    error,
                    snapshot: None,
                };
            }
        };
        if let Some(new_owner) = init_owner {
            SCRUPLE_WORKER.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut()
                    && st.worker_gen == worker_gen
                {
                    st.owner_pubkey = Some(new_owner);
                }
            });
        }
        let payload_json = match serde_json::to_string(&req) {
            Ok(s) => s,
            Err(e) => {
                return ScrupleWorkerOutcome::Err {
                    error: ScrupleError::InvalidArgument(format!(
                        "Failed to serialize Scruple worker request: {e}"
                    )),
                    snapshot: None,
                };
            }
        };

        let (tx, rx) = oneshot::channel();
        let req_id = match SCRUPLE_WORKER.with(|cell| -> Result<u64, ScrupleError> {
            let mut slot = cell.borrow_mut();
            let st = slot
                .as_mut()
                .filter(|st| st.worker_gen == worker_gen)
                .ok_or_else(|| ScrupleError::Prover("Scruple worker unavailable".into()))?;
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1).max(1);
            st.pending.insert(id, tx);

            let msg = Object::new();
            let _ = Reflect::set(&msg, &JsValue::from_str("id"), &JsValue::from_f64(id as f64));
            let _ = Reflect::set(
                &msg,
                &JsValue::from_str(super::SCRUPLE_WORKER_FIELD_PAYLOAD),
                &JsValue::from_str(&payload_json),
            );
            st.worker.post_message(&msg).map_err(|e| {
                st.pending.remove(&id);
                ScrupleError::Prover(format!("postMessage to Scruple worker failed: {e:?}"))
            })?;
            Ok(id)
        }) {
            Ok(id) => id,
            Err(error) => {
                return ScrupleWorkerOutcome::Err {
                    error,
                    snapshot: None,
                };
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
                        return ScrupleWorkerOutcome::Err {
                            error: ScrupleError::Prover(msg),
                            snapshot: None,
                        };
                    }
                    Err(_) => {
                        let msg = "Scruple worker dropped response channel".to_string();
                        terminate_and_reset_worker(&msg, Some(worker_gen), true);
                        return ScrupleWorkerOutcome::Err {
                            error: ScrupleError::Prover(msg),
                            snapshot: None,
                        };
                    }
                }
            }
            _ = timeout_fut => {
                SCRUPLE_WORKER.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut()
                        && st.worker_gen == worker_gen
                    {
                        st.pending.remove(&req_id);
                    }
                });
                let msg = format!(
                    "Scruple worker timed out after {timeout_secs}s (request #{req_id}); worker terminated and reset"
                );
                terminate_and_reset_worker(&msg, Some(worker_gen), true);
                return ScrupleWorkerOutcome::Err {
                    error: ScrupleError::OutcomeAmbiguous {
                        detail: msg,
                        recovery_ref: None,
                    },
                    snapshot: None,
                };
            }
        };

        serde_json::from_str::<ScrupleWorkerOutcome>(&raw_result).unwrap_or_else(|e| {
            ScrupleWorkerOutcome::Err {
                error: ScrupleError::InvalidResponse(format!(
                    "Invalid Scruple worker response JSON: {e}"
                )),
                snapshot: None,
            }
        })
    }
}

#[cfg(all(not(feature = "scruple_native"), not(target_arch = "wasm32")))]
mod imp {
    use nostrblue_protocol::scruple_types::{
        ScrupleError, ScrupleWorkerOutcome, ScrupleWorkerRequest,
    };

    pub fn warmup_worker() {}
    pub fn shutdown_sync() {}

    pub async fn call(_req: ScrupleWorkerRequest) -> ScrupleWorkerOutcome {
        ScrupleWorkerOutcome::Err {
            error: ScrupleError::Prover(
                "Scruple Web Worker sidecar requires wasm32 browser runtime or scruple_native"
                    .into(),
            ),
            snapshot: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SCRUPLE_WORKER_ACTION_WARMUP, SCRUPLE_WORKER_FIELD_PAYLOAD};

    #[test]
    fn scruple_worker_ipc_contract_matches_js_worker() {
        let js_src = include_str!("../../../../../src/js/scruple-worker.js");
        assert!(
            js_src.contains(&format!("'{SCRUPLE_WORKER_ACTION_WARMUP}'"))
                || js_src.contains(&format!("\"{SCRUPLE_WORKER_ACTION_WARMUP}\"")),
            "JS worker missing warmup action constant"
        );
        assert!(
            js_src.contains(SCRUPLE_WORKER_FIELD_PAYLOAD),
            "JS worker missing payload field {SCRUPLE_WORKER_FIELD_PAYLOAD}"
        );
        assert!(
            js_src.contains("nostrblue_scruple_v1"),
            "JS worker must preserve existing nostrblue_scruple_v1 IndexedDB vault DB name"
        );
        assert!(
            js_src.contains("nostrblue_scruple_vault_sync_v1"),
            "JS worker must preserve BroadcastChannel cross-tab vault sync name"
        );
        assert!(
            js_src.contains("/scruple-sdk/nostrblue_scruple_wasm.js"),
            "JS worker must load unified /scruple-sdk/nostrblue_scruple_wasm.js"
        );
        assert!(
            js_src.contains("activeVaultKeys") && js_src.contains("isLiveVaultKeyForOwner"),
            "JS worker idbHasExternalRevBump must track active SIP-0003 compartment storage keys"
        );
    }
}
