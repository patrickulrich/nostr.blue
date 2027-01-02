//! Unified lazy-loaded Web Worker WASM sidecar for `nostr.blue` Scruple (`XSL` / `℈`).
//!
//! Runs the full `nostrblue-scruple` engine (SIP-0002 Post-Quantum Federated eCash,
//! Winterfell FRI STARK proving via `native-prover` + `+simd128`, SQIsign Round-3 L1
//! HD/Electrum/Multisig, and ML-DSA-65 Mode-2 observer tip verification) strictly inside
//! `/scruple-worker.js` so initial Web load pays 0 KB for `nostrblue-scruple`, `sqisign-rs`,
//! `fips204`, `scruple-cash-core`, and `scruple-cash-zk`, and heavy PQ proving/signing
//! never blocks the browser UI thread.

use std::cell::RefCell;
use std::sync::Arc;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use js_sys::{Function, Promise, Reflect, Uint8Array};
use nostrblue_protocol::scruple_types::{
    ScrupleWorkerOutcome, ScrupleWorkerPushEvent, ScrupleWorkerRequest,
};
use nostrblue_scruple::worker_dispatch::ScrupleEngineHost;
use nostrblue_scruple::{
    HttpResponse, NativeStarkProver, ScrupleClock, ScrupleError, ScrupleResult, ScrupleStorage,
    ScrupleTransport, StarkProveRequest, StarkProverBackend, TransportError,
};
use tokio::sync::Mutex as AsyncMutex;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

const SCRUPLE_HTTP_TIMEOUT_MS: u32 = 30_000;
const MAX_SCRUPLE_HTTP_BODY_BYTES: u32 = 8 * 1024 * 1024;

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

struct HostCallbacks {
    emit_event: Function,
    worker_fetch: Function,
    worker_sleep: Function,
    idb_load: Function,
    idb_load_backup: Function,
    idb_save: Function,
    idb_repair_primary: Function,
    idb_delete: Function,
    idb_has_external_rev_bump: Function,
    idb_promote_staged: Function,
}

type WorkerHost = ScrupleEngineHost<
    WorkerScrupleTransport,
    WorkerIdbScrupleStorage,
    WorkerNativeStarkProver,
    WorkerScrupleClock,
>;

thread_local! {
    static CALLBACKS: RefCell<Option<HostCallbacks>> = const { RefCell::new(None) };
    static ENGINE_HOST: Arc<AsyncMutex<WorkerHost>> = Arc::new(AsyncMutex::new(
        ScrupleEngineHost::new(
            Arc::new(WorkerScrupleTransport),
            Arc::new(WorkerIdbScrupleStorage),
            Arc::new(WorkerNativeStarkProver),
            Arc::new(WorkerScrupleClock),
        )
    ));
}

fn emit_push_event(evt: &ScrupleWorkerPushEvent) {
    let Ok(json) = serde_json::to_string(evt) else {
        return;
    };
    CALLBACKS.with(|c| {
        if let Some(h) = c.borrow().as_ref() {
            let _ = h
                .emit_event
                .call1(&JsValue::NULL, &JsValue::from_str(&json));
        }
    });
}

fn host_cell() -> Arc<AsyncMutex<WorkerHost>> {
    ENGINE_HOST.with(Arc::clone)
}

fn sanitize_blob_key(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn js_err_to_string(err: JsValue) -> String {
    if let Some(s) = err.as_string() {
        return s;
    }
    if let Ok(msg) = Reflect::get(&err, &JsValue::from_str("message"))
        && let Some(s) = msg.as_string()
    {
        return s;
    }
    format!("{err:?}")
}

fn trace_cliff_progress_label(input_count: usize) -> &'static str {
    match input_count {
        0 | 1 => "Proving STARK (16K trace rows · ~1–2s)…",
        2 => "Proving STARK (32K trace rows · ~2–4s)…",
        _ => "Proving STARK (65K trace rows · ~4–8s)…",
    }
}

async fn sleep_ms(ms: u32) {
    let func_opt = CALLBACKS.with(|c| c.borrow().as_ref().map(|h| h.worker_sleep.clone()));
    if let Some(func) = func_opt
        && let Ok(val) = func.call1(&JsValue::NULL, &JsValue::from_f64(f64::from(ms)))
    {
        let _ = JsFuture::from(Promise::from(val)).await;
    }
}

#[derive(Debug, Clone, Default)]
struct WorkerScrupleClock;

impl ScrupleClock for WorkerScrupleClock {
    fn now_secs(&self) -> u64 {
        (js_sys::Date::now() / 1000.0) as u64
    }
}

#[derive(Debug, Clone, Default)]
struct WorkerNativeStarkProver;

struct ProvingPushGuard;
impl ProvingPushGuard {
    fn new(input_count: usize) -> Self {
        emit_push_event(&ScrupleWorkerPushEvent::ProvingState {
            in_progress: true,
            detail: Some(trace_cliff_progress_label(input_count).to_string()),
        });
        Self
    }
}
impl Drop for ProvingPushGuard {
    fn drop(&mut self) {
        emit_push_event(&ScrupleWorkerPushEvent::ProvingState {
            in_progress: false,
            detail: None,
        });
    }
}

#[async_trait(?Send)]
impl StarkProverBackend for WorkerNativeStarkProver {
    async fn prove_swap_melt(&self, request: &StarkProveRequest) -> ScrupleResult<String> {
        let _guard = ProvingPushGuard::new(request.inputs.len());
        // Yield one macrotask so the UI receives the ProvingState push event before
        // synchronous Winterfell STARK proving saturates the Worker thread.
        sleep_ms(0).await;
        NativeStarkProver::prove_sync(request)
    }
}

#[derive(Debug, Clone, Default)]
struct WorkerScrupleTransport;

impl WorkerScrupleTransport {
    fn map_transport_error(url: &str, msg: String) -> TransportError {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("timeout") || lower.contains("aborterror") {
            return TransportError::Timeout(format!("{url}: {msg}"));
        }
        if lower.contains("failed to fetch")
            || lower.contains("networkerror")
            || lower.contains("load failed")
            || lower.contains("cors")
            || lower.contains("typeerror")
        {
            return TransportError::CorsBlocked {
                url: url.to_string(),
                detail: format!(
                    "{msg} (the federation gateway may not allow browser CORS requests — configure a CORS proxy URL in Federation Settings or use the Desktop/Android app)"
                ),
            };
        }
        TransportError::Network(format!("{url}: {msg}"))
    }

    fn parse_retry_after_secs(header_val: Option<&str>) -> Option<u64> {
        const MAX_REPORTED_RETRY_AFTER_SECS: u64 = 3_600;
        let raw = header_val.map(str::trim).filter(|s| !s.is_empty())?;
        raw.parse::<u64>()
            .ok()
            .map(|secs| secs.clamp(1, MAX_REPORTED_RETRY_AFTER_SECS))
    }

    fn annotate_rate_limit_body(body: Vec<u8>, retry_after_secs: Option<u64>) -> Vec<u8> {
        let Some(secs) = retry_after_secs else {
            return body;
        };
        if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(&body)
            && let Some(obj) = val.as_object_mut()
            && let Some(detail) = obj.get("detail").and_then(|v| v.as_str())
        {
            let lower = detail.to_ascii_lowercase();
            if !lower.contains("retry after") && !lower.contains("retry_after") {
                obj.insert(
                    "detail".to_string(),
                    serde_json::Value::String(format!("{detail}; retry after {secs}s")),
                );
                if let Ok(bytes) = serde_json::to_vec(&val) {
                    return bytes;
                }
            }
            return body;
        }
        let raw_text = String::from_utf8_lossy(&body).trim().to_string();
        let detail = if raw_text.is_empty() {
            format!("rate limited (HTTP 429); retry after {secs}s")
        } else if raw_text.to_ascii_lowercase().contains("retry after") {
            raw_text
        } else {
            format!("{raw_text}; retry after {secs}s")
        };
        serde_json::to_vec(&serde_json::json!({ "detail": detail })).unwrap_or(body)
    }

    async fn send_request(
        &self,
        method: &str,
        url: &str,
        body_json: Option<&str>,
    ) -> Result<HttpResponse, TransportError> {
        const MAX_AUTO_RETRY_AFTER_SECS: u64 = 10;
        const DEFAULT_RETRY_AFTER_SECS: u64 = 1;
        let func = CALLBACKS
            .with(|c| c.borrow().as_ref().map(|h| h.worker_fetch.clone()))
            .ok_or_else(|| {
                TransportError::Network("Scruple worker fetch callback not initialized".into())
            })?;

        for attempt in 0..2u8 {
            let args = js_sys::Array::new();
            args.push(&JsValue::from_str(method));
            args.push(&JsValue::from_str(url));
            match body_json {
                Some(b) => args.push(&JsValue::from_str(b)),
                None => args.push(&JsValue::NULL),
            };
            args.push(&JsValue::from_f64(f64::from(SCRUPLE_HTTP_TIMEOUT_MS)));
            args.push(&JsValue::from_f64(f64::from(MAX_SCRUPLE_HTTP_BODY_BYTES)));

            let promise_val = func
                .apply(&JsValue::NULL, &args)
                .map_err(|e| Self::map_transport_error(url, js_err_to_string(e)))?;
            let res = JsFuture::from(Promise::from(promise_val))
                .await
                .map_err(|e| Self::map_transport_error(url, js_err_to_string(e)))?;

            let status = Reflect::get(&res, &JsValue::from_str("status"))
                .ok()
                .and_then(|v| v.as_f64())
                .map(|n| n as u16)
                .unwrap_or(0);
            let retry_after = Reflect::get(&res, &JsValue::from_str("retryAfter"))
                .ok()
                .and_then(|v| v.as_string());

            if status == 429 {
                let retry_secs = Self::parse_retry_after_secs(retry_after.as_deref());
                let effective_secs = retry_secs.unwrap_or(DEFAULT_RETRY_AFTER_SECS);
                if attempt == 0 && effective_secs <= MAX_AUTO_RETRY_AFTER_SECS {
                    let delay_ms = effective_secs.saturating_mul(1_000).clamp(250, 10_000) as u32;
                    sleep_ms(delay_ms).await;
                    continue;
                }
                let body_val = Reflect::get(&res, &JsValue::from_str("bodyBytes"))
                    .map_err(|e| Self::map_transport_error(url, js_err_to_string(e)))?;
                let body =
                    Self::annotate_rate_limit_body(Uint8Array::new(&body_val).to_vec(), retry_secs);
                return Ok(HttpResponse { status, body });
            }

            let body_val = Reflect::get(&res, &JsValue::from_str("bodyBytes"))
                .map_err(|e| Self::map_transport_error(url, js_err_to_string(e)))?;
            let body = Uint8Array::new(&body_val).to_vec();
            return Ok(HttpResponse { status, body });
        }

        Err(TransportError::Network(format!(
            "{url}: rate limited (HTTP 429)"
        )))
    }
}

#[async_trait(?Send)]
impl ScrupleTransport for WorkerScrupleTransport {
    async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
        self.send_request("GET", url, None).await
    }

    async fn post_json(&self, url: &str, body_json: &str) -> Result<HttpResponse, TransportError> {
        self.send_request("POST", url, Some(body_json)).await
    }

    async fn sleep_ms(&self, ms: u64) {
        sleep_ms(ms.min(u32::MAX as u64) as u32).await;
    }
}

#[derive(Debug, Clone, Default)]
struct WorkerIdbScrupleStorage;

#[async_trait(?Send)]
impl ScrupleStorage for WorkerIdbScrupleStorage {
    async fn load_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        let safe = sanitize_blob_key(key);
        let func = CALLBACKS
            .with(|c| c.borrow().as_ref().map(|h| h.idb_load.clone()))
            .ok_or_else(|| ScrupleError::Storage("Scruple worker IDB callbacks not initialized".into()))?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| ScrupleError::Storage(format!("idbLoad call failed: {}", js_err_to_string(e))))?;
        let res = JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| ScrupleError::Storage(format!("idbLoad rejected: {}", js_err_to_string(e))))?;
        if res.is_null() || res.is_undefined() {
            return Ok(None);
        }
        let Some(b64) = res.as_string() else {
            return Err(ScrupleError::Storage("Scruple vault blob was not base64".into()));
        };
        let bytes = BASE64_STD
            .decode(b64.as_bytes())
            .map_err(|e| ScrupleError::Storage(format!("invalid base64 vault blob: {e}")))?;
        Ok(Some(bytes))
    }

    async fn load_backup_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        let safe = sanitize_blob_key(key);
        let func = CALLBACKS
            .with(|c| c.borrow().as_ref().map(|h| h.idb_load_backup.clone()))
            .ok_or_else(|| ScrupleError::Storage("Scruple worker IDB callbacks not initialized".into()))?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| ScrupleError::Storage(format!("idbLoadBackup call failed: {}", js_err_to_string(e))))?;
        let res = JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| ScrupleError::Storage(format!("idbLoadBackup rejected: {}", js_err_to_string(e))))?;
        if res.is_null() || res.is_undefined() {
            return Ok(None);
        }
        let Some(b64) = res.as_string() else {
            return Err(ScrupleError::Storage("Scruple backup vault blob was not base64".into()));
        };
        let bytes = BASE64_STD
            .decode(b64.as_bytes())
            .map_err(|e| ScrupleError::Storage(format!("invalid base64 backup vault blob: {e}")))?;
        Ok(Some(bytes))
    }

    async fn save_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
        let safe = sanitize_blob_key(key);
        let b64 = BASE64_STD.encode(data);
        let func = CALLBACKS
            .with(|c| c.borrow().as_ref().map(|h| h.idb_save.clone()))
            .ok_or_else(|| ScrupleError::Storage("Scruple worker IDB callbacks not initialized".into()))?;
        let val = func
            .call2(
                &JsValue::NULL,
                &JsValue::from_str(&safe),
                &JsValue::from_str(&b64),
            )
            .map_err(|e| ScrupleError::Storage(format!("idbSave call failed: {}", js_err_to_string(e))))?;
        JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| ScrupleError::Storage(format!("idbSave rejected: {}", js_err_to_string(e))))?;
        Ok(())
    }

    async fn repair_primary_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
        let safe = sanitize_blob_key(key);
        let b64 = BASE64_STD.encode(data);
        let func = CALLBACKS
            .with(|c| c.borrow().as_ref().map(|h| h.idb_repair_primary.clone()))
            .ok_or_else(|| ScrupleError::Storage("Scruple worker IDB callbacks not initialized".into()))?;
        let val = func
            .call2(
                &JsValue::NULL,
                &JsValue::from_str(&safe),
                &JsValue::from_str(&b64),
            )
            .map_err(|e| ScrupleError::Storage(format!("idbRepairPrimary call failed: {}", js_err_to_string(e))))?;
        JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| ScrupleError::Storage(format!("idbRepairPrimary rejected: {}", js_err_to_string(e))))?;
        Ok(())
    }

    async fn delete_blob(&self, key: &str) -> ScrupleResult<()> {
        let safe = sanitize_blob_key(key);
        let func = CALLBACKS
            .with(|c| c.borrow().as_ref().map(|h| h.idb_delete.clone()))
            .ok_or_else(|| ScrupleError::Storage("Scruple worker IDB callbacks not initialized".into()))?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| ScrupleError::Storage(format!("idbDelete call failed: {}", js_err_to_string(e))))?;
        JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| ScrupleError::Storage(format!("idbDelete rejected: {}", js_err_to_string(e))))?;
        Ok(())
    }

    async fn has_external_revision_bump(&self, owner_pubkey: &str) -> bool {
        let pk = owner_pubkey.trim().to_ascii_lowercase();
        let Some(func) = CALLBACKS.with(|c| {
            c.borrow()
                .as_ref()
                .map(|h| h.idb_has_external_rev_bump.clone())
        }) else {
            return false;
        };
        let Ok(val) = func.call1(&JsValue::NULL, &JsValue::from_str(&pk)) else {
            return false;
        };
        JsFuture::from(Promise::from(val))
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    async fn promote_staged_vault_blobs(
        &self,
        _owner_pubkey: &str,
        ecash_live_key: &str,
        ecash_stage_key: &str,
        onchain_live_key: &str,
        onchain_stage_key: &str,
    ) -> ScrupleResult<()> {
        let func = CALLBACKS
            .with(|c| c.borrow().as_ref().map(|h| h.idb_promote_staged.clone()))
            .ok_or_else(|| {
                ScrupleError::Storage("Scruple worker IDB callbacks not initialized".into())
            })?;
        let args = js_sys::Array::new();
        args.push(&JsValue::from_str(&sanitize_blob_key(ecash_live_key)));
        args.push(&JsValue::from_str(&sanitize_blob_key(ecash_stage_key)));
        args.push(&JsValue::from_str(&sanitize_blob_key(onchain_live_key)));
        args.push(&JsValue::from_str(&sanitize_blob_key(onchain_stage_key)));
        let val = func.apply(&JsValue::NULL, &args).map_err(|e| {
            ScrupleError::Storage(format!(
                "idbPromoteStaged call failed: {}",
                js_err_to_string(e)
            ))
        })?;
        JsFuture::from(Promise::from(val)).await.map_err(|e| {
            ScrupleError::Storage(format!(
                "idbPromoteStaged rejected: {}",
                js_err_to_string(e)
            ))
        })?;
        Ok(())
    }
}

/// Register JS worker event emitter, fetch, sleep, and IndexedDB callbacks once on load.
#[allow(clippy::too_many_arguments)]
#[wasm_bindgen]
pub fn scruple_wasm_init(
    emit_event: Function,
    worker_fetch: Function,
    worker_sleep: Function,
    idb_load: Function,
    idb_load_backup: Function,
    idb_save: Function,
    idb_repair_primary: Function,
    idb_delete: Function,
    idb_has_external_rev_bump: Function,
    idb_promote_staged: Function,
) {
    console_error_panic_hook::set_once();
    CALLBACKS.with(|c| {
        *c.borrow_mut() = Some(HostCallbacks {
            emit_event,
            worker_fetch,
            worker_sleep,
            idb_load,
            idb_load_backup,
            idb_save,
            idb_repair_primary,
            idb_delete,
            idb_has_external_rev_bump,
            idb_promote_staged,
        });
    });
}

/// Execute a single JSON-encoded [`ScrupleWorkerRequest`] and return a JSON-encoded
/// [`ScrupleWorkerOutcome`] preserving typed `ScrupleError` variants.
#[wasm_bindgen]
pub async fn scruple_wasm_call(request_json: String) -> Result<String, JsValue> {
    let req: ScrupleWorkerRequest = serde_json::from_str(&request_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid Scruple worker request: {e}")))?;

    let cell = host_cell();
    let mut host = cell.lock().await;
    let outcome: ScrupleWorkerOutcome = host
        .dispatch(req, |label| {
            emit_push_event(&ScrupleWorkerPushEvent::OperationLabel {
                label: label.to_string(),
            });
        })
        .await;

    serde_json::to_string(&outcome)
        .map_err(|e| JsValue::from_str(&format!("Failed serializing Scruple worker outcome: {e}")))
}
