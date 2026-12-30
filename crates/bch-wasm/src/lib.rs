//! Lazy-loaded Web Worker WASM sidecar for `nostr.blue` Bitcoin Cash (`/bchwallet`).
//!
//! Runs `nostrblue_bch::BchWalletEngine` and Fulcrum Electrum Cash WSS strictly
//! inside `/bch-worker.js` so initial Web load pays 0 KB for `nostrblue-bch`
//! and HD/UTXO/SPV/Fulcrum sync stays off the main UI thread.

mod fulcrum_worker_ws;

use std::cell::RefCell;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use js_sys::{Function, Promise, Uint8Array};
use nostrblue_bch::{
    verify_payment_to_address_with_headers, BchClock, BchError, BchHeaderChain, BchHeaderStorage,
    BchNetwork, BchResult, BchStorage, BchWalletEngine, FulcrumClient, HeaderPushOutcome,
};
use nostrblue_protocol::bch_types::{
    BchWorkerPushEvent, BchWorkerRequest, BchWorkerResponse,
};
use tokio::sync::Mutex as AsyncMutex;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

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
    idb_load: Function,
    idb_save: Function,
    idb_delete: Function,
    idb_delete_prefix: Function,
    idb_headers_load: Function,
    idb_headers_save: Function,
    idb_headers_delete: Function,
    idb_headers_clear_prefix: Function,
}

struct WorkerBchHolder {
    owner_pubkey: String,
    seed_fingerprint: String,
    engine: BchWalletEngine<WorkerIdbBchStorage, WorkerBchClock>,
}

thread_local! {
    static HOST: RefCell<Option<HostCallbacks>> = const { RefCell::new(None) };
    static ENGINE: Arc<AsyncMutex<Option<WorkerBchHolder>>> = Arc::new(AsyncMutex::new(None));
    static HEADER_CHAIN: Arc<AsyncMutex<Option<BchHeaderChain<WorkerIdbHeaderStorage>>>> =
        Arc::new(AsyncMutex::new(None));
}

pub(crate) fn emit_push_event(evt: &BchWorkerPushEvent) {
    let Ok(json) = serde_json::to_string(evt) else {
        return;
    };
    HOST.with(|c| {
        if let Some(h) = c.borrow().as_ref() {
            let _ = h.emit_event.call1(&JsValue::NULL, &JsValue::from_str(&json));
        }
    });
}

fn engine_cell() -> Arc<AsyncMutex<Option<WorkerBchHolder>>> {
    ENGINE.with(Arc::clone)
}

fn header_chain_cell() -> Arc<AsyncMutex<Option<BchHeaderChain<WorkerIdbHeaderStorage>>>> {
    HEADER_CHAIN.with(Arc::clone)
}

async fn ensure_header_chain(
    guard: &mut Option<BchHeaderChain<WorkerIdbHeaderStorage>>,
) -> BchResult<&mut BchHeaderChain<WorkerIdbHeaderStorage>> {
    if guard.is_none() {
        let opened =
            BchHeaderChain::open(BchNetwork::Mainnet, Arc::new(WorkerIdbHeaderStorage)).await?;
        *guard = Some(opened);
    }
    Ok(guard.as_mut().expect("header chain just initialized"))
}

pub(crate) fn on_pushed_header(height: u64, header_hex: String) {
    wasm_bindgen_futures::spawn_local(async move {
        let cell = header_chain_cell();
        let mut guard = cell.lock().await;
        let Ok(chain) = ensure_header_chain(&mut guard).await else {
            emit_push_event(&BchWorkerPushEvent::NewTipHeight { height });
            return;
        };
        let clock = WorkerBchClock;
        match chain
            .try_append_pushed_header(height, &header_hex, &clock)
            .await
        {
            Ok(HeaderPushOutcome::Appended { new_tip_height }) => {
                let st = chain.status();
                drop(guard);
                if let Ok(mut eng_guard) = engine_cell().try_lock()
                    && let Some(holder) = eng_guard.as_mut()
                {
                    holder.engine.apply_verified_header_tip(new_tip_height);
                }
                emit_push_event(&BchWorkerPushEvent::HeaderSyncProgress {
                    verified_height: st.verified_height,
                    target_height: st.target_height,
                    synced: st.synced,
                });
                emit_push_event(&BchWorkerPushEvent::NewTipHeight {
                    height: new_tip_height,
                });
            }
            Ok(HeaderPushOutcome::AlreadyKnown) => {}
            Ok(HeaderPushOutcome::NeedsCatchUp { pushed_height, .. })
            | Ok(HeaderPushOutcome::NeedsReorgCheck { pushed_height, .. }) => {
                let st = chain.status();
                drop(guard);
                emit_push_event(&BchWorkerPushEvent::HeaderSyncProgress {
                    verified_height: st.verified_height,
                    target_height: st.target_height.max(pushed_height),
                    synced: false,
                });
                emit_push_event(&BchWorkerPushEvent::NewTipHeight {
                    height: pushed_height,
                });
            }
            Err(_) => {
                // Header failed consensus ASERT / MTP-11 / PoW / timestamp checks;
                // refuse to advance the local tip or notify monitors.
            }
        }
    });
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

#[derive(Debug, Clone, Default)]
struct WorkerBchClock;

impl BchClock for WorkerBchClock {
    fn now_secs(&self) -> u64 {
        (js_sys::Date::now() / 1000.0) as u64
    }
}

#[derive(Debug, Clone, Default)]
struct WorkerIdbBchStorage;

#[async_trait::async_trait(?Send)]
impl BchStorage for WorkerIdbBchStorage {
    async fn load_blob(&self, key: &str) -> BchResult<Option<Vec<u8>>> {
        let safe = sanitize_blob_key(key);
        let func = HOST
            .with(|c| c.borrow().as_ref().map(|h| h.idb_load.clone()))
            .ok_or_else(|| BchError::Storage("BCH worker IDB callbacks not initialized".into()))?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| BchError::Storage(format!("idbLoad call failed: {e:?}")))?;
        let res = JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| BchError::Storage(format!("idbLoad rejected: {e:?}")))?;
        if res.is_null() || res.is_undefined() {
            return Ok(None);
        }
        let Some(b64) = res.as_string() else {
            return Err(BchError::Storage("BCH vault blob was not base64".into()));
        };
        let bytes = BASE64_STD
            .decode(b64.as_bytes())
            .map_err(|e| BchError::Storage(format!("invalid base64 BCH vault blob: {e}")))?;
        Ok(Some(bytes))
    }

    async fn save_blob(&self, key: &str, data: &[u8]) -> BchResult<()> {
        let safe = sanitize_blob_key(key);
        let b64 = BASE64_STD.encode(data);
        let func = HOST
            .with(|c| c.borrow().as_ref().map(|h| h.idb_save.clone()))
            .ok_or_else(|| BchError::Storage("BCH worker IDB callbacks not initialized".into()))?;
        let val = func
            .call2(
                &JsValue::NULL,
                &JsValue::from_str(&safe),
                &JsValue::from_str(&b64),
            )
            .map_err(|e| BchError::Storage(format!("idbSave call failed: {e:?}")))?;
        JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| BchError::Storage(format!("idbSave rejected: {e:?}")))?;
        Ok(())
    }

    async fn delete_blob(&self, key: &str) -> BchResult<()> {
        let safe = sanitize_blob_key(key);
        let func = HOST
            .with(|c| c.borrow().as_ref().map(|h| h.idb_delete.clone()))
            .ok_or_else(|| BchError::Storage("BCH worker IDB callbacks not initialized".into()))?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| BchError::Storage(format!("idbDelete call failed: {e:?}")))?;
        JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| BchError::Storage(format!("idbDelete rejected: {e:?}")))?;
        Ok(())
    }
}

async fn delete_prefix_blobs(base_prefix: &str) -> Result<(), String> {
    let safe = sanitize_blob_key(base_prefix);
    let func = HOST
        .with(|c| c.borrow().as_ref().map(|h| h.idb_delete_prefix.clone()))
        .ok_or_else(|| "BCH worker IDB callbacks not initialized".to_string())?;
    let val = func
        .call1(&JsValue::NULL, &JsValue::from_str(&safe))
        .map_err(|e| format!("idbDeletePrefix call failed: {e:?}"))?;
    JsFuture::from(Promise::from(val))
        .await
        .map_err(|e| format!("idbDeletePrefix rejected: {e:?}"))?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
struct WorkerIdbHeaderStorage;

fn sanitize_header_key(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == ':' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[async_trait::async_trait(?Send)]
impl BchHeaderStorage for WorkerIdbHeaderStorage {
    async fn load_bytes(&self, key: &str) -> BchResult<Option<Vec<u8>>> {
        let safe = sanitize_header_key(key);
        let func = HOST
            .with(|c| c.borrow().as_ref().map(|h| h.idb_headers_load.clone()))
            .ok_or_else(|| {
                BchError::Storage("BCH worker header IDB callbacks not initialized".into())
            })?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| BchError::Storage(format!("idbHeadersLoad call failed: {e:?}")))?;
        let res = JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| BchError::Storage(format!("idbHeadersLoad rejected: {e:?}")))?;
        if res.is_null() || res.is_undefined() {
            return Ok(None);
        }
        let arr = res
            .dyn_into::<Uint8Array>()
            .map_err(|_| BchError::Storage("BCH IDB header value was not Uint8Array".into()))?;
        Ok(Some(arr.to_vec()))
    }

    async fn save_bytes(&self, key: &str, data: &[u8]) -> BchResult<()> {
        let safe = sanitize_header_key(key);
        let func = HOST
            .with(|c| c.borrow().as_ref().map(|h| h.idb_headers_save.clone()))
            .ok_or_else(|| {
                BchError::Storage("BCH worker header IDB callbacks not initialized".into())
            })?;
        let arr = Uint8Array::from(data);
        let val = func
            .call2(&JsValue::NULL, &JsValue::from_str(&safe), arr.as_ref())
            .map_err(|e| BchError::Storage(format!("idbHeadersSave call failed: {e:?}")))?;
        JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| BchError::Storage(format!("idbHeadersSave rejected: {e:?}")))?;
        Ok(())
    }

    async fn delete_bytes(&self, key: &str) -> BchResult<()> {
        let safe = sanitize_header_key(key);
        let func = HOST
            .with(|c| c.borrow().as_ref().map(|h| h.idb_headers_delete.clone()))
            .ok_or_else(|| {
                BchError::Storage("BCH worker header IDB callbacks not initialized".into())
            })?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| BchError::Storage(format!("idbHeadersDelete call failed: {e:?}")))?;
        JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| BchError::Storage(format!("idbHeadersDelete rejected: {e:?}")))?;
        Ok(())
    }

    async fn clear_prefix(&self, prefix: &str) -> BchResult<()> {
        let safe = sanitize_header_key(prefix);
        let func = HOST
            .with(|c| {
                c.borrow()
                    .as_ref()
                    .map(|h| h.idb_headers_clear_prefix.clone())
            })
            .ok_or_else(|| {
                BchError::Storage("BCH worker header IDB callbacks not initialized".into())
            })?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| BchError::Storage(format!("idbHeadersClearPrefix call failed: {e:?}")))?;
        JsFuture::from(Promise::from(val))
            .await
            .map_err(|e| BchError::Storage(format!("idbHeadersClearPrefix rejected: {e:?}")))?;
        Ok(())
    }
}

/// Register JS worker event emitter & IndexedDB callbacks once on load.
#[allow(clippy::too_many_arguments)]
#[wasm_bindgen]
pub fn bch_wasm_init(
    emit_event: Function,
    idb_load: Function,
    idb_save: Function,
    idb_delete: Function,
    idb_delete_prefix: Function,
    idb_headers_load: Function,
    idb_headers_save: Function,
    idb_headers_delete: Function,
    idb_headers_clear_prefix: Function,
) {
    console_error_panic_hook::set_once();
    HOST.with(|c| {
        *c.borrow_mut() = Some(HostCallbacks {
            emit_event,
            idb_load,
            idb_save,
            idb_delete,
            idb_delete_prefix,
            idb_headers_load,
            idb_headers_save,
            idb_headers_delete,
            idb_headers_clear_prefix,
        });
    });
}

/// Execute a single JSON-encoded [`BchWorkerRequest`] and return a JSON-encoded
/// [`BchWorkerResponse`].
#[wasm_bindgen]
pub async fn bch_wasm_call(request_json: String) -> Result<String, JsValue> {
    let req: BchWorkerRequest = serde_json::from_str(&request_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid BCH worker request: {e}")))?;

    let resp = dispatch_request(req)
        .await
        .map_err(|e| JsValue::from_str(&e))?;

    serde_json::to_string(&resp)
        .map_err(|e| JsValue::from_str(&format!("Failed serializing BCH worker response: {e}")))
}

async fn dispatch_request(req: BchWorkerRequest) -> Result<BchWorkerResponse, String> {
    match req {
        BchWorkerRequest::Init {
            owner_pubkey,
            seed_fingerprint,
            mnemonic,
            storage_key,
            legacy_storage_key,
        } => {
            let cell = engine_cell();
            // Hold the async `ENGINE` mutex across IndexedDB migration and
            // `BchWalletEngine::load_or_create` so concurrent `Init`, `Sync`,
            // `Shutdown`, and `PurgeAccountBlobs` requests serialize cleanly
            // instead of racing on an uninitialized `None` slot or double-loading.
            let mut guard = cell.lock().await;
            if let Some(holder) = guard.as_ref()
                && holder.owner_pubkey == owner_pubkey
                && holder.seed_fingerprint == seed_fingerprint
            {
                return Ok(BchWorkerResponse::Snapshot {
                    snapshot: holder.engine.projected_snapshot(),
                });
            }
            *guard = None;

            let storage = Arc::new(WorkerIdbBchStorage);
            let clock = Arc::new(WorkerBchClock);
            if matches!(storage.load_blob(&storage_key).await, Ok(None))
                && let Ok(Some(legacy_blob)) = storage.load_blob(&legacy_storage_key).await
                && BchWalletEngine::load_or_create(
                    &mnemonic,
                    BchNetwork::Mainnet,
                    legacy_storage_key,
                    storage.clone(),
                    clock.clone(),
                )
                .await
                .is_ok()
            {
                let _ = storage.save_blob(&storage_key, &legacy_blob).await;
            }

            let engine = BchWalletEngine::load_or_create(
                &mnemonic,
                BchNetwork::Mainnet,
                storage_key,
                storage,
                clock,
            )
            .await
            .map_err(|e| e.to_string())?;

            let snapshot = engine.projected_snapshot();
            *guard = Some(WorkerBchHolder {
                owner_pubkey,
                seed_fingerprint,
                engine,
            });
            Ok(BchWorkerResponse::Snapshot { snapshot })
        }
        BchWorkerRequest::Sync { custom_server } => {
            let transport =
                fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let holder = guard
                .as_mut()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
            holder
                .engine
                .sync(&transport)
                .await
                .map_err(|e| e.to_string())?;
            transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
            Ok(BchWorkerResponse::Snapshot {
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::FullRescan { custom_server } => {
            let transport =
                fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let holder = guard
                .as_mut()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            holder
                .engine
                .full_rescan(&transport)
                .await
                .map_err(|e| e.to_string())?;
            transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
            Ok(BchWorkerResponse::Snapshot {
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::AllocateReceiveAddress => {
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let holder = guard
                .as_mut()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            let next = holder
                .engine
                .next_fresh_receive_address()
                .await
                .map_err(|e| e.to_string())?;
            if let Some(tr) = fulcrum_worker_ws::try_get_active_transport() {
                tr.subscribe_scripthashes(holder.engine.watched_scripthashes());
            }
            Ok(BchWorkerResponse::AddressWithSnapshot {
                cashaddr: next.cashaddr,
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::RotatePublishedTipAddress => {
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let holder = guard
                .as_mut()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            let next = holder
                .engine
                .rotate_published_tip_address()
                .await
                .map_err(|e| e.to_string())?;
            if let Some(tr) = fulcrum_worker_ws::try_get_active_transport() {
                tr.subscribe_scripthashes(holder.engine.watched_scripthashes());
            }
            Ok(BchWorkerResponse::AddressWithSnapshot {
                cashaddr: next.cashaddr,
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::SetUtxoFrozen { outpoint, frozen } => {
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let holder = guard
                .as_mut()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            holder
                .engine
                .set_utxo_frozen(&outpoint, frozen)
                .await
                .map_err(|e| e.to_string())?;
            Ok(BchWorkerResponse::Snapshot {
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::SetUtxoLabel { outpoint, label } => {
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let holder = guard
                .as_mut()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            holder
                .engine
                .set_utxo_label(&outpoint, label)
                .await
                .map_err(|e| e.to_string())?;
            Ok(BchWorkerResponse::Snapshot {
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::SetTxMemo { txid, memo } => {
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let holder = guard
                .as_mut()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            holder
                .engine
                .set_tx_memo(&txid, memo)
                .await
                .map_err(|e| e.to_string())?;
            Ok(BchWorkerResponse::Snapshot {
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::DisconnectFulcrum => {
            fulcrum_worker_ws::disconnect_fulcrum_ws().await;
            Ok(BchWorkerResponse::Ok)
        }
        BchWorkerRequest::SyncHeaders {
            custom_server,
            max_batches,
        } => {
            let transport =
                fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
            let client = FulcrumClient::new(&transport);
            let clock = WorkerBchClock;
            let status = {
                let cell = header_chain_cell();
                let mut guard = cell.lock().await;
                let chain = ensure_header_chain(&mut guard)
                    .await
                    .map_err(|e| e.to_string())?;
                chain
                    .sync_headers_step(&client, &clock, max_batches)
                    .await
                    .map_err(|e| e.to_string())?
            };
            emit_push_event(&BchWorkerPushEvent::HeaderSyncProgress {
                verified_height: status.verified_height,
                target_height: status.target_height,
                synced: status.synced,
            });
            if status.reorg_fork_height.is_some() || status.verified_height > 0 {
                let cell = engine_cell();
                let mut eng_guard = cell.lock().await;
                if let Some(holder) = eng_guard.as_mut() {
                    if let Some(fork_h) = status.reorg_fork_height {
                        let _ = holder.engine.invalidate_headers_above(fork_h).await;
                    }
                    if status.verified_height > 0 {
                        holder
                            .engine
                            .apply_verified_header_tip(status.verified_height);
                    }
                }
            }
            Ok(BchWorkerResponse::HeaderSyncStatus { status })
        }
        BchWorkerRequest::ResetHeaders => {
            let cell = header_chain_cell();
            let mut guard = cell.lock().await;
            let chain = ensure_header_chain(&mut guard)
                .await
                .map_err(|e| e.to_string())?;
            chain.reset().await.map_err(|e| e.to_string())?;
            drop(guard);
            emit_push_event(&BchWorkerPushEvent::HeaderSyncProgress {
                verified_height: 0,
                target_height: 0,
                synced: false,
            });
            Ok(BchWorkerResponse::Ok)
        }
        BchWorkerRequest::EstimateSendFee {
            recipient_cashaddr,
            amount_sats,
            op_return_data,
            fee_rate_override,
            sig_scheme,
        } => {
            let cell = engine_cell();
            let guard = cell.lock().await;
            let holder = guard
                .as_ref()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            let estimate = holder
                .engine
                .estimate_fee_with_scheme(
                    &recipient_cashaddr,
                    amount_sats,
                    op_return_data.as_deref(),
                    fee_rate_override,
                    sig_scheme,
                )
                .map_err(|e| e.to_string())?;
            Ok(BchWorkerResponse::FeeEstimate { estimate })
        }
        BchWorkerRequest::EstimateSendMaxFee {
            recipient_cashaddr,
            fee_rate_override,
            sig_scheme,
        } => {
            let cell = engine_cell();
            let guard = cell.lock().await;
            let holder = guard
                .as_ref()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            let estimate = holder
                .engine
                .estimate_send_max_with_scheme(
                    &recipient_cashaddr,
                    None,
                    fee_rate_override,
                    sig_scheme,
                )
                .map_err(|e| e.to_string())?;
            Ok(BchWorkerResponse::FeeEstimate { estimate })
        }
        BchWorkerRequest::Send {
            custom_server,
            recipient_cashaddr,
            amount_sats,
            op_return_data,
            local_memo,
            fee_rate_override,
            sig_scheme,
        } => {
            let transport = match fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref()).await {
                Ok(t) => t,
                Err(e) => {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(e),
                        snapshot: None,
                    });
                }
            };
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let Some(holder) = guard.as_mut() else {
                return Ok(BchWorkerResponse::SendResult {
                    result: Err(BchError::InvalidArgument(
                        "Bitcoin Cash wallet is not initialized".into(),
                    )),
                    snapshot: None,
                });
            };
            let res = holder
                .engine
                .send_with_scheme(
                    &transport,
                    &recipient_cashaddr,
                    amount_sats,
                    op_return_data.as_deref(),
                    local_memo,
                    fee_rate_override,
                    sig_scheme,
                )
                .await;
            transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
            Ok(BchWorkerResponse::SendResult {
                result: res,
                snapshot: Some(holder.engine.projected_snapshot()),
            })
        }
        BchWorkerRequest::SendMany {
            custom_server,
            recipients,
            op_return_data,
            local_memo,
            fee_rate_override,
            sig_scheme,
        } => {
            let transport = match fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref()).await {
                Ok(t) => t,
                Err(e) => {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(e),
                        snapshot: None,
                    });
                }
            };
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let Some(holder) = guard.as_mut() else {
                return Ok(BchWorkerResponse::SendResult {
                    result: Err(BchError::InvalidArgument(
                        "Bitcoin Cash wallet is not initialized".into(),
                    )),
                    snapshot: None,
                });
            };
            let res = holder
                .engine
                .send_many_with_scheme(
                    &transport,
                    &recipients,
                    op_return_data.as_deref(),
                    local_memo,
                    fee_rate_override,
                    sig_scheme,
                )
                .await;
            transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
            Ok(BchWorkerResponse::SendResult {
                result: res,
                snapshot: Some(holder.engine.projected_snapshot()),
            })
        }
        BchWorkerRequest::RebroadcastPendingTx {
            custom_server,
            txid,
        } => {
            let transport =
                fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let holder = guard
                .as_mut()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            let res = holder
                .engine
                .rebroadcast_pending_tx(&transport, &txid)
                .await
                .map_err(|e| e.to_string())?;
            Ok(BchWorkerResponse::StringWithSnapshot {
                value: res,
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::ReleaseAmbiguousTx {
            custom_server,
            txid,
        } => {
            let transport =
                fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let holder = guard
                .as_mut()
                .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
            let res = holder
                .engine
                .release_ambiguous_tx(&transport, &txid)
                .await
                .map_err(|e| e.to_string())?;
            Ok(BchWorkerResponse::BoolWithSnapshot {
                value: res,
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::SendMax {
            custom_server,
            recipient_cashaddr,
            local_memo,
            fee_rate_override,
            sig_scheme,
        } => {
            let transport = match fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref()).await {
                Ok(t) => t,
                Err(e) => {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(e),
                        snapshot: None,
                    });
                }
            };
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let Some(holder) = guard.as_mut() else {
                return Ok(BchWorkerResponse::SendResult {
                    result: Err(BchError::InvalidArgument(
                        "Bitcoin Cash wallet is not initialized".into(),
                    )),
                    snapshot: None,
                });
            };
            let res = holder
                .engine
                .send_max_with_scheme(
                    &transport,
                    &recipient_cashaddr,
                    None,
                    local_memo,
                    fee_rate_override,
                    sig_scheme,
                )
                .await;
            transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
            Ok(BchWorkerResponse::SendResult {
                result: res,
                snapshot: Some(holder.engine.projected_snapshot()),
            })
        }
        BchWorkerRequest::ConsolidateUtxos {
            custom_server,
            sig_scheme,
        } => {
            let transport = match fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref()).await {
                Ok(t) => t,
                Err(e) => {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(e),
                        snapshot: None,
                    });
                }
            };
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let Some(holder) = guard.as_mut() else {
                return Ok(BchWorkerResponse::SendResult {
                    result: Err(BchError::InvalidArgument(
                        "Bitcoin Cash wallet is not initialized".into(),
                    )),
                    snapshot: None,
                });
            };
            let res = holder
                .engine
                .consolidate_utxos_with_scheme(&transport, None, sig_scheme)
                .await;
            transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
            Ok(BchWorkerResponse::SendResult {
                result: res,
                snapshot: Some(holder.engine.projected_snapshot()),
            })
        }
        BchWorkerRequest::SweepWif {
            custom_server,
            wif,
            sig_scheme,
        } => {
            let transport = match fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref()).await {
                Ok(t) => t,
                Err(e) => {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(e),
                        snapshot: None,
                    });
                }
            };
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let Some(holder) = guard.as_mut() else {
                return Ok(BchWorkerResponse::SendResult {
                    result: Err(BchError::InvalidArgument(
                        "Bitcoin Cash wallet is not initialized".into(),
                    )),
                    snapshot: None,
                });
            };
            let res = holder
                .engine
                .sweep_wif_with_scheme(&transport, &wif, None, sig_scheme)
                .await;
            transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
            Ok(BchWorkerResponse::SendResult {
                result: res,
                snapshot: Some(holder.engine.projected_snapshot()),
            })
        }
        BchWorkerRequest::SweepExternalMnemonic {
            custom_server,
            external_mnemonic,
            scheme,
            sig_scheme,
        } => {
            let transport = match fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref()).await {
                Ok(t) => t,
                Err(e) => {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(e),
                        snapshot: None,
                    });
                }
            };
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let Some(holder) = guard.as_mut() else {
                return Ok(BchWorkerResponse::SendResult {
                    result: Err(BchError::InvalidArgument(
                        "Bitcoin Cash wallet is not initialized".into(),
                    )),
                    snapshot: None,
                });
            };
            let res = holder
                .engine
                .sweep_external_mnemonic_with_scheme(
                    &transport,
                    &external_mnemonic,
                    scheme,
                    None,
                    sig_scheme,
                )
                .await;
            transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
            Ok(BchWorkerResponse::SendResult {
                result: res,
                snapshot: Some(holder.engine.projected_snapshot()),
            })
        }
        BchWorkerRequest::RecordStrandedReceipt { receipt } => {
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let Some(holder) = guard.as_mut() else {
                return Ok(BchWorkerResponse::Ok);
            };
            let _ = holder.engine.record_stranded_receipt(receipt).await;
            Ok(BchWorkerResponse::Snapshot {
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::ClearStrandedReceipt { txid } => {
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            let Some(holder) = guard.as_mut() else {
                return Ok(BchWorkerResponse::Ok);
            };
            let _ = holder.engine.clear_stranded_receipt(&txid).await;
            Ok(BchWorkerResponse::Snapshot {
                snapshot: holder.engine.projected_snapshot(),
            })
        }
        BchWorkerRequest::VerifyPayment {
            custom_server,
            txid,
            expected_addresses,
            expected_vout,
            min_sats,
            require_spv_if_confirmed,
        } => {
            let transport =
                fulcrum_worker_ws::get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
            let clock = WorkerBchClock;
            let (verification, hdr_progress) = {
                let cell = header_chain_cell();
                let mut guard = cell.lock().await;
                let chain = ensure_header_chain(&mut guard)
                    .await
                    .map_err(|e| e.to_string())?;
                let ver = verify_payment_to_address_with_headers(
                    &transport,
                    chain,
                    &clock,
                    BchNetwork::Mainnet,
                    &txid,
                    &expected_addresses,
                    min_sats,
                    expected_vout,
                    require_spv_if_confirmed,
                )
                .await
                .map_err(|e| e.to_string())?;
                let prog = chain.is_initialized().then(|| chain.status());
                (ver, prog)
            };
            if let Some(st) = hdr_progress {
                emit_push_event(&BchWorkerPushEvent::HeaderSyncProgress {
                    verified_height: st.verified_height,
                    target_height: st.target_height,
                    synced: st.synced,
                });
            }
            Ok(BchWorkerResponse::Verification { verification })
        }
        BchWorkerRequest::PurgeAccountBlobs { base_prefix } => {
            let cell = engine_cell();
            let _guard = cell.lock().await;
            delete_prefix_blobs(&base_prefix).await?;
            Ok(BchWorkerResponse::Ok)
        }
        BchWorkerRequest::Shutdown => {
            let cell = engine_cell();
            let mut guard = cell.lock().await;
            fulcrum_worker_ws::disconnect_fulcrum_ws().await;
            *guard = None;
            drop(guard);
            // Release in-memory header ring/LRU cache on logout without deleting persisted IDB headers.
            let hdr_cell = header_chain_cell();
            let mut hdr_guard = hdr_cell.lock().await;
            *hdr_guard = None;
            Ok(BchWorkerResponse::Ok)
        }
    }
}
