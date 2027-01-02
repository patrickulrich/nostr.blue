//! Lazy-loaded Web Worker WASM sidecar for `nostr.blue` Cashu ecash (`cdk 0.18.8`).
//!
//! Runs the full `nostrblue-cashu-engine` (`WalletRepository`, `IndexedDbDatabase`
//! via `WorkerGlobalScope::indexed_db()`, NUT-00..30 wallet flows, and CDK HTTP
//! client via Worker `fetch`) strictly inside `/cashu-worker.js` so initial Web
//! load pays 0 KB for `cdk`, `cdk-common`, `cashu`, `ciborium`, or `lightning`.

use std::sync::Arc;

use nostrblue_cashu_engine::host::CashuEngineHost;
use nostrblue_protocol::cashu_types::{CashuWorkerOutcome, CashuWorkerRequest};
use tokio::sync::Mutex as AsyncMutex;
use wasm_bindgen::prelude::*;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod worker_time {
    use core::time::Duration;
    use js_sys::Reflect;
    use universal_time::{define_time_provider, Instant, MonotonicClock, SystemTime, WallClock};
    use wasm_bindgen::{JsCast, JsValue};

    struct WorkerTimeProvider;

    fn monotonic_millis() -> f64 {
        let global = js_sys::global();
        if let Ok(perf) = Reflect::get(&global, &JsValue::from_str("performance"))
            && let Ok(now_fn) = Reflect::get(&perf, &JsValue::from_str("now"))
            && let Some(func) = now_fn.dyn_ref::<js_sys::Function>()
            && let Ok(val) = func.call0(&perf)
            && let Some(ms) = val.as_f64()
        {
            return ms;
        }
        js_sys::Date::now()
    }

    impl WallClock for WorkerTimeProvider {
        fn system_time(&self) -> SystemTime {
            SystemTime::from_unix_duration(Duration::from_secs_f64(
                js_sys::Date::now() / 1000.0,
            ))
        }
    }

    impl MonotonicClock for WorkerTimeProvider {
        fn instant(&self) -> Instant {
            Instant::from_ticks(Duration::from_secs_f64(monotonic_millis() / 1000.0))
        }
    }

    define_time_provider!(WorkerTimeProvider);
}

thread_local! {
    static ENGINE_HOST: Arc<AsyncMutex<CashuEngineHost>> =
        Arc::new(AsyncMutex::new(CashuEngineHost::new()));
}

fn host_cell() -> Arc<AsyncMutex<CashuEngineHost>> {
    ENGINE_HOST.with(Arc::clone)
}

/// Initialize the Cashu WASM worker panic hook once on module load.
#[wasm_bindgen]
pub fn cashu_wasm_init() {
    console_error_panic_hook::set_once();
}

/// Execute a single JSON-encoded [`CashuWorkerRequest`] and return a JSON-encoded
/// [`CashuWorkerOutcome`] preserving typed [`CashuEngineError`] kinds.
#[wasm_bindgen]
pub async fn cashu_wasm_call(request_json: String) -> Result<String, JsValue> {
    let req: CashuWorkerRequest = serde_json::from_str(&request_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid Cashu worker request: {e}")))?;

    let cell = host_cell();
    let mut host = cell.lock().await;
    let outcome: CashuWorkerOutcome = host.dispatch(req).await;

    serde_json::to_string(&outcome)
        .map_err(|e| JsValue::from_str(&format!("Failed serializing Cashu worker outcome: {e}")))
}
