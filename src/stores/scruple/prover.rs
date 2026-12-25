//! Platform Winterfell FRI STARK prover backend for SIP-0002 Scruple eCash:
//! - Desktop & FOSS Android (`feature = "scruple_native"`): offloads `NativeStarkProver::prove_sync`
//!   onto `tokio::task::spawn_blocking` so UI frames stay responsive.
//! - Web WASM (`target_arch = "wasm32"`): lazily spawns `/scruple-prover-worker.js` on the
//!   first swap/melt/claim (zero startup bundle or memory overhead for users who never opt in).

use async_trait::async_trait;
#[cfg(any(feature = "scruple_native", not(target_arch = "wasm32")))]
use nostrblue_scruple::ScrupleError;
use nostrblue_scruple::{ScrupleResult, StarkProveRequest, StarkProverBackend};

use super::operation_gate::set_proving_in_progress;

/// Canonical Web Worker IPC contract shared with `src/js/scruple-prover-worker.js`.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const PROVER_WORKER_ACTION_PROVE: &str = "prove_swap_melt";
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const PROVER_WORKER_FIELD_PAYLOAD: &str = "payloadJson";

/// Platform-dispatched SIP-0002 Winterfell FRI STARK prover.
#[derive(Debug, Clone, Default)]
pub struct PlatformStarkProver;

struct ProvingIndicatorGuard;
impl ProvingIndicatorGuard {
    fn new() -> Self {
        set_proving_in_progress(true);
        Self
    }
}
impl Drop for ProvingIndicatorGuard {
    fn drop(&mut self) {
        set_proving_in_progress(false);
    }
}

#[async_trait(?Send)]
impl StarkProverBackend for PlatformStarkProver {
    async fn prove_swap_melt(&self, request: &StarkProveRequest) -> ScrupleResult<String> {
        let _indicator = ProvingIndicatorGuard::new();

        #[cfg(feature = "scruple_native")]
        {
            let req = request.clone();
            tokio::task::spawn_blocking(move || {
                nostrblue_scruple::NativeStarkProver::prove_sync(&req)
            })
            .await
            .map_err(|e| ScrupleError::Prover(format!("STARK proving thread panicked: {e}")))?
        }

        #[cfg(all(not(feature = "scruple_native"), target_arch = "wasm32"))]
        {
            web_worker::prove_in_worker(request).await
        }

        #[cfg(all(not(feature = "scruple_native"), not(target_arch = "wasm32")))]
        {
            let _ = request;
            Err(ScrupleError::Prover(
                "STARK prover requires native-prover or wasm32 browser worker".into(),
            ))
        }
    }
}

#[cfg(all(not(feature = "scruple_native"), target_arch = "wasm32"))]
mod web_worker {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use futures::channel::oneshot;
    use js_sys::{Object, Reflect};
    use nostrblue_scruple::{ScrupleError, ScrupleResult, StarkProveRequest};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

    struct WorkerState {
        worker: Worker,
        next_id: u64,
        pending: HashMap<u64, oneshot::Sender<Result<String, String>>>,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
        _on_error: Closure<dyn FnMut(ErrorEvent)>,
    }

    thread_local! {
        static PROVER_WORKER: RefCell<Option<WorkerState>> = const { RefCell::new(None) };
    }

    fn ensure_worker() -> ScrupleResult<()> {
        PROVER_WORKER.with(|cell| {
            if cell.borrow().is_some() {
                return Ok(());
            }
            let opts = WorkerOptions::new();
            opts.set_type(WorkerType::Module);
            let worker = Worker::new_with_options("/scruple-prover-worker.js", &opts).map_err(
                |e| {
                    ScrupleError::Prover(format!(
                        "Failed to start /scruple-prover-worker.js: {e:?}"
                    ))
                },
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
                    let tx = PROVER_WORKER.with(|c| {
                        c.borrow_mut()
                            .as_mut()
                            .and_then(|st| st.pending.remove(&req_id))
                    });
                    if let Some(tx) = tx {
                        let res = if ok {
                            Ok(result_str.unwrap_or_default())
                        } else {
                            Err(error_str.unwrap_or_else(|| "STARK prover worker error".into()))
                        };
                        let _ = tx.send(res);
                    }
                }
            }) as Box<dyn FnMut(MessageEvent)>);

            let on_error = Closure::wrap(Box::new(move |ev: ErrorEvent| {
                let msg = ev.message();
                let drained: Vec<oneshot::Sender<Result<String, String>>> =
                    PROVER_WORKER.with(|c| {
                        let mut slot = c.borrow_mut();
                        let txs = slot
                            .as_mut()
                            .map(|st| st.pending.drain().map(|(_, tx)| tx).collect())
                            .unwrap_or_default();
                        // Reset broken worker so next attempt can re-spawn cleanly.
                        if let Some(st) = slot.take() {
                            st.worker.terminate();
                        }
                        txs
                    });
                for tx in drained {
                    let _ = tx.send(Err(format!("STARK prover worker crashed: {msg}")));
                }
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

    pub async fn prove_in_worker(request: &StarkProveRequest) -> ScrupleResult<String> {
        ensure_worker()?;
        let request_json = serde_json::to_string(request)
            .map_err(|e| ScrupleError::Prover(format!("serialize StarkProveRequest: {e}")))?;

        let (tx, rx) = oneshot::channel();
        PROVER_WORKER.with(|cell| -> ScrupleResult<()> {
            let mut slot = cell.borrow_mut();
            let st = slot
                .as_mut()
                .ok_or_else(|| ScrupleError::Prover("prover worker unavailable".into()))?;
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1).max(1);
            st.pending.insert(id, tx);

            let msg = Object::new();
            let _ = Reflect::set(&msg, &JsValue::from_str("id"), &JsValue::from_f64(id as f64));
            let _ = Reflect::set(
                &msg,
                &JsValue::from_str("action"),
                &JsValue::from_str(super::PROVER_WORKER_ACTION_PROVE),
            );
            let _ = Reflect::set(
                &msg,
                &JsValue::from_str(super::PROVER_WORKER_FIELD_PAYLOAD),
                &JsValue::from_str(&request_json),
            );
            st.worker.post_message(&msg).map_err(|e| {
                st.pending.remove(&id);
                ScrupleError::Prover(format!("postMessage to prover worker failed: {e:?}"))
            })?;
            Ok(())
        })?;

        let worker_res = rx
            .await
            .map_err(|_| ScrupleError::Prover("prover worker dropped response channel".into()))?;
        worker_res.map_err(ScrupleError::Prover)
    }
}

#[cfg(test)]
mod tests {
    use super::{PROVER_WORKER_ACTION_PROVE, PROVER_WORKER_FIELD_PAYLOAD};

    /// Contract test: guarantees the Rust Web Worker caller (`prover.rs`) and JS worker
    /// (`src/js/scruple-prover-worker.js`) never drift on action or payload field names again.
    #[test]
    fn prover_worker_ipc_contract_matches_js_worker() {
        let js_src = include_str!("../../js/scruple-prover-worker.js");
        assert!(
            js_src.contains(&format!("\"{PROVER_WORKER_ACTION_PROVE}\""))
                || js_src.contains(&format!("'{PROVER_WORKER_ACTION_PROVE}'")),
            "JS worker missing action constant {PROVER_WORKER_ACTION_PROVE}"
        );
        assert!(
            js_src.contains(PROVER_WORKER_FIELD_PAYLOAD),
            "JS worker missing payload field {PROVER_WORKER_FIELD_PAYLOAD}"
        );
        assert!(
            js_src.contains("proofB64"),
            "JS worker must validate proofB64 from WASM prover result"
        );
    }
}
