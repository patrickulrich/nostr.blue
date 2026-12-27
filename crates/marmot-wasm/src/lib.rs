//! Lazy-loaded Web Worker WASM sidecar for `nostr.blue` Marmot / OpenMLS
//! encrypted group messaging.
//!
//! Runs `nostrblue_marmot::marmot::MarmotEngine` (`openmls`,
//! `openmls_rust_crypto`, `hpke-rs-rust-crypto`, `k256`) strictly inside
//! `/marmot-worker.js` so initial page load pays 0 KB for OpenMLS/HPKE/k256
//! and MLS crypto stays off the main UI thread.

use std::cell::RefCell;

use nostrblue_marmot::marmot::MarmotEngine;
use nostrblue_marmot::worker_dispatch::dispatch_worker_request;
use nostrblue_protocol::marmot_types::MarmotWorkerRequest;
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
    static ENGINE: RefCell<Option<MarmotEngine>> = const { RefCell::new(None) };
}

/// Initialize panic hook once on worker load.
#[wasm_bindgen]
pub fn marmot_wasm_init() {
    console_error_panic_hook::set_once();
}

/// Execute a single JSON-encoded [`MarmotWorkerRequest`] against the worker's
/// in-memory [`MarmotEngine`] and return a JSON-encoded `MarmotWorkerResponse`.
#[wasm_bindgen]
pub fn marmot_wasm_call(request_json: String) -> Result<String, JsValue> {
    let req: MarmotWorkerRequest = serde_json::from_str(&request_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid Marmot worker request: {e}")))?;

    let resp = ENGINE
        .with(|cell| {
            let mut slot = cell.borrow_mut();
            dispatch_worker_request(&mut slot, req)
        })
        .map_err(|e| JsValue::from_str(&e))?;

    serde_json::to_string(&resp)
        .map_err(|e| JsValue::from_str(&format!("Failed serializing Marmot worker response: {e}")))
}
