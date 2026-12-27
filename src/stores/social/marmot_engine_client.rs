//! Platform-dispatched Marmot OpenMLS engine client:
//! - Native (`not(target_arch = "wasm32")`): invokes `nostrblue_marmot::worker_dispatch::dispatch_worker_request`
//!   directly in-process with zero serialization overhead.
//! - Web WASM (`target_arch = "wasm32"`): lazily spawns `/marmot-worker.js` which
//!   loads `/marmot-sdk/nostrblue_marmot_wasm_bg.wasm` on demand, keeping OpenMLS,
//!   HPKE, and `k256` completely out of the initial Web WASM payload.

use nostrblue_protocol::marmot_types::{MarmotWorkerRequest, MarmotWorkerResponse};

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use nostrblue_marmot::marmot::MarmotEngine;
    use nostrblue_marmot::worker_dispatch::dispatch_worker_request;
    use nostrblue_protocol::marmot_types::{MarmotWorkerRequest, MarmotWorkerResponse};
    use std::sync::{Mutex, OnceLock};

    static ENGINE: OnceLock<Mutex<Option<MarmotEngine>>> = OnceLock::new();

    fn engine_lock() -> &'static Mutex<Option<MarmotEngine>> {
        ENGINE.get_or_init(|| Mutex::new(None))
    }

    pub fn is_loaded_for(pubkey_hex: &str) -> bool {
        engine_lock()
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref()
                    .map(|e| e.identity_pubkey_hex().eq_ignore_ascii_case(pubkey_hex))
            })
            .unwrap_or(false)
    }

    pub fn reset_sync() {
        if let Ok(mut guard) = engine_lock().lock() {
            *guard = None;
        }
    }

    pub fn abort_pending_commit_sync(mls_group_id_hex: &str) -> Result<(), String> {
        if let Ok(mut guard) = engine_lock().lock()
            && let Some(engine) = guard.as_mut()
        {
            engine.abort_pending_commit(mls_group_id_hex)?;
        }
        Ok(())
    }

    pub async fn call(req: MarmotWorkerRequest) -> Result<MarmotWorkerResponse, String> {
        let mut guard = engine_lock()
            .lock()
            .map_err(|_| "MLS engine lock poisoned".to_string())?;
        dispatch_worker_request(&mut guard, req)
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use futures::channel::oneshot;
    use futures::FutureExt;
    use js_sys::{Object, Reflect};
    use nostrblue_protocol::marmot_types::{MarmotWorkerRequest, MarmotWorkerResponse};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::time::Duration;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

    const MARMOT_WORKER_SCRIPT_PATH: &str = "/marmot-worker.js";
    const MARMOT_WORKER_TIMEOUT_SECS: u64 = 60;

    struct WorkerState {
        worker: Worker,
        next_id: u64,
        pending: HashMap<u64, oneshot::Sender<Result<String, String>>>,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
        _on_error: Closure<dyn FnMut(ErrorEvent)>,
    }

    thread_local! {
        static WORKER: RefCell<Option<WorkerState>> = const { RefCell::new(None) };
        static LOADED_WORKER_PUBKEY: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    fn terminate_and_reset_worker(reason: &str) {
        LOADED_WORKER_PUBKEY.with(|c| *c.borrow_mut() = None);
        let drained: Vec<oneshot::Sender<Result<String, String>>> = WORKER.with(|c| {
            let mut slot = c.borrow_mut();
            let txs = slot
                .as_mut()
                .map(|st| st.pending.drain().map(|(_, tx)| tx).collect())
                .unwrap_or_default();
            if let Some(st) = slot.take() {
                st.worker.terminate();
            }
            txs
        });
        for tx in drained {
            let _ = tx.send(Err(reason.to_string()));
        }
    }

    fn ensure_worker() -> Result<(), String> {
        WORKER.with(|cell| {
            if cell.borrow().is_some() {
                return Ok(());
            }
            let opts = WorkerOptions::new();
            opts.set_type(WorkerType::Module);
            let worker = Worker::new_with_options(MARMOT_WORKER_SCRIPT_PATH, &opts).map_err(
                |e| format!("Failed to start {MARMOT_WORKER_SCRIPT_PATH}: {e:?}"),
            )?;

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
                    let tx = WORKER.with(|c| {
                        c.borrow_mut()
                            .as_mut()
                            .and_then(|st| st.pending.remove(&req_id))
                    });
                    if let Some(tx) = tx {
                        let res = if ok {
                            Ok(result_str.unwrap_or_default())
                        } else {
                            Err(error_str.unwrap_or_else(|| "Marmot MLS worker error".into()))
                        };
                        let _ = tx.send(res);
                    }
                }
            }) as Box<dyn FnMut(MessageEvent)>);

            let on_error = Closure::wrap(Box::new(move |ev: ErrorEvent| {
                let msg = ev.message();
                terminate_and_reset_worker(&format!("Marmot MLS worker crashed: {msg}"));
            }) as Box<dyn FnMut(ErrorEvent)>);

            worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));

            *cell.borrow_mut() = Some(WorkerState {
                worker,
                next_id: 1,
                pending: HashMap::new(),
                _on_message: on_message,
                _on_error: on_error,
            });
            Ok(())
        })
    }

    pub fn is_loaded_for(pubkey_hex: &str) -> bool {
        WORKER.with(|c| c.borrow().is_some())
            && LOADED_WORKER_PUBKEY.with(|c| {
                c.borrow()
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(pubkey_hex))
            })
    }

    pub fn reset_sync() {
        // Terminate any active worker so zero MLS key material remains in WASM memory on logout.
        terminate_and_reset_worker("Marmot MLS session reset");
    }

    pub fn abort_pending_commit_sync(mls_group_id_hex: &str) -> Result<(), String> {
        let gid = mls_group_id_hex.to_string();
        if WORKER.with(|c| c.borrow().is_none()) {
            return Ok(());
        }
        crate::platform::spawn::spawn_forever_catch_unwind("marmot_abort_commit", async move {
            let _ = call(MarmotWorkerRequest::AbortPendingCommit {
                mls_group_id_hex: gid,
                export_if_clean: false,
            })
            .await;
        });
        Ok(())
    }

    pub async fn call(req: MarmotWorkerRequest) -> Result<MarmotWorkerResponse, String> {
        let track_init_pubkey = match &req {
            MarmotWorkerRequest::Init { pubkey_hex, .. } => Some(pubkey_hex.clone()),
            _ => None,
        };
        let is_reset = matches!(req, MarmotWorkerRequest::Reset);
        if is_reset {
            reset_sync();
            return Ok(MarmotWorkerResponse::Ok);
        }

        ensure_worker()?;
        let payload_json = serde_json::to_string(&req)
            .map_err(|e| format!("Failed serializing Marmot worker request: {e}"))?;

        let (tx, rx) = oneshot::channel();
        let req_id = WORKER.with(|cell| -> Result<u64, String> {
            let mut slot = cell.borrow_mut();
            let st = slot
                .as_mut()
                .ok_or_else(|| "Marmot MLS worker unavailable".to_string())?;
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1).max(1);
            st.pending.insert(id, tx);

            let msg = Object::new();
            let _ = Reflect::set(&msg, &JsValue::from_str("id"), &JsValue::from_f64(id as f64));
            let _ = Reflect::set(
                &msg,
                &JsValue::from_str("payloadJson"),
                &JsValue::from_str(&payload_json),
            );
            if let Err(e) = st.worker.post_message(&msg) {
                st.pending.remove(&id);
                return Err(format!("Failed posting message to Marmot MLS worker: {e:?}"));
            }
            Ok(id)
        })?;

        let timeout = crate::platform::timer::sleep(Duration::from_secs(MARMOT_WORKER_TIMEOUT_SECS));
        let raw_json = futures::select! {
            res = rx.fuse() => {
                res.map_err(|_| "Marmot MLS worker channel closed unexpectedly".to_string())??
            }
            _ = timeout.fuse() => {
                WORKER.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut() {
                        st.pending.remove(&req_id);
                    }
                });
                terminate_and_reset_worker("Marmot MLS worker timed out");
                return Err(format!("Marmot MLS worker timed out after {MARMOT_WORKER_TIMEOUT_SECS}s"));
            }
        };

        let resp: MarmotWorkerResponse = serde_json::from_str(&raw_json)
            .map_err(|e| format!("Failed deserializing Marmot worker response: {e}"))?;
        if let Some(pk) = track_init_pubkey
            && matches!(resp, MarmotWorkerResponse::Init(_))
        {
            LOADED_WORKER_PUBKEY.with(|c| *c.borrow_mut() = Some(pk));
        }
        Ok(resp)
    }
}

pub fn is_engine_loaded_for(pubkey_hex: &str) -> bool {
    imp::is_loaded_for(pubkey_hex)
}

pub fn reset_engine_sync() {
    imp::reset_sync();
}

pub fn abort_pending_commit_sync(mls_group_id_hex: &str) -> Result<(), String> {
    imp::abort_pending_commit_sync(mls_group_id_hex)
}

pub async fn call_marmot_engine(req: MarmotWorkerRequest) -> Result<MarmotWorkerResponse, String> {
    imp::call(req).await
}
