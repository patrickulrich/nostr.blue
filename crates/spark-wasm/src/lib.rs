//! Lazy-loaded Web Worker WASM sidecar for `nostr.blue` Spark Bitcoin Lightning.
//!
//! Runs `nostrblue_spark::SparkWalletEngine` (`breez-sdk-spark`) strictly inside
//! `/spark-worker.js` so users who never enable Spark pay 0 KB on initial page load
//! and FROST/gRPC/sync work stays off the main UI thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use js_sys::{Function, Promise};
use nostrblue_spark::{
    derive_identity_pubkey_hex, InMemorySparkBlobStore, SparkBlobStore, SparkError,
    SparkInitConfig, SparkResult, SparkWalletEngine, SparkWorkerEvent, SparkWorkerRequest,
    SparkWorkerResponse, Zeroizing,
};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

// Provide `universal-time` clock implementation inside the Web Worker WASM module
// so `Instant::now()` / `SystemTime::now()` never trap on a null TimeProvider.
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
}

struct EngineEntry {
    storage_key: String,
    engine: SparkWalletEngine,
    listener_id: Option<String>,
}

thread_local! {
    static HOST: RefCell<Option<HostCallbacks>> = const { RefCell::new(None) };
    static ENGINES: RefCell<HashMap<u64, EngineEntry>> = RefCell::new(HashMap::new());
    static IN_FLIGHT_CONNECTS: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
    static CANCELLED_HANDLES: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
    static NEXT_CONNECT_SEQ: RefCell<u64> = const { RefCell::new(1) };
}

async fn teardown_entry(entry: EngineEntry) {
    if let Some(lid) = entry.listener_id {
        let _ = entry.engine.remove_listener(&lid).await;
    }
    let _ = entry.engine.disconnect().await;
}

fn is_connect_active(handle_id: u64, connect_seq: u64) -> bool {
    IN_FLIGHT_CONNECTS.with(|m| m.borrow().get(&handle_id).copied() == Some(connect_seq))
        && !CANCELLED_HANDLES.with(|c| c.borrow().contains(&handle_id))
}

fn clear_in_flight_connect(handle_id: u64, connect_seq: u64) {
    IN_FLIGHT_CONNECTS.with(|m| {
        let mut map = m.borrow_mut();
        if map.get(&handle_id).copied() == Some(connect_seq) {
            map.remove(&handle_id);
        }
    });
    CANCELLED_HANDLES.with(|c| {
        c.borrow_mut().remove(&handle_id);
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

/// Zero-sized `Send + Sync` adapter delegating encrypted `NBS1` blobs to the
/// Web Worker's IndexedDB (`nostrblue_spark_v1` / `"vault"`).
struct WorkerIdbBlobStore;

#[cfg_attr(
    not(all(target_family = "wasm", target_os = "unknown")),
    async_trait::async_trait
)]
#[cfg_attr(
    all(target_family = "wasm", target_os = "unknown"),
    async_trait::async_trait(?Send)
)]
impl SparkBlobStore for WorkerIdbBlobStore {
    async fn load_blob(&self, key: &str) -> SparkResult<Option<Vec<u8>>> {
        let safe = sanitize_blob_key(key);
        let func = HOST
            .with(|c| c.borrow().as_ref().map(|h| h.idb_load.clone()))
            .ok_or_else(|| SparkError::Storage("Spark worker IDB callbacks not initialized".into()))?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| SparkError::Storage(format!("idbLoad call failed: {e:?}")))?;
        let promise = Promise::from(val);
        let res = JsFuture::from(promise)
            .await
            .map_err(|e| SparkError::Storage(format!("idbLoad rejected: {e:?}")))?;
        if res.is_null() || res.is_undefined() {
            return Ok(None);
        }
        let Some(b64) = res.as_string() else {
            return Err(SparkError::Storage(
                "Spark vault blob was not a base64 string".into(),
            ));
        };
        let bytes = BASE64_STD
            .decode(b64.as_bytes())
            .map_err(|e| SparkError::Storage(format!("invalid base64 Spark vault blob: {e}")))?;
        Ok(Some(bytes))
    }

    async fn save_blob(&self, key: &str, data: &[u8]) -> SparkResult<()> {
        let safe = sanitize_blob_key(key);
        let b64 = BASE64_STD.encode(data);
        let func = HOST
            .with(|c| c.borrow().as_ref().map(|h| h.idb_save.clone()))
            .ok_or_else(|| SparkError::Storage("Spark worker IDB callbacks not initialized".into()))?;
        let val = func
            .call2(
                &JsValue::NULL,
                &JsValue::from_str(&safe),
                &JsValue::from_str(&b64),
            )
            .map_err(|e| SparkError::Storage(format!("idbSave call failed: {e:?}")))?;
        let promise = Promise::from(val);
        JsFuture::from(promise)
            .await
            .map_err(|e| SparkError::Storage(format!("idbSave rejected: {e:?}")))?;
        Ok(())
    }

    async fn delete_blob(&self, key: &str) -> SparkResult<()> {
        let safe = sanitize_blob_key(key);
        let func = HOST
            .with(|c| c.borrow().as_ref().map(|h| h.idb_delete.clone()))
            .ok_or_else(|| SparkError::Storage("Spark worker IDB callbacks not initialized".into()))?;
        let val = func
            .call1(&JsValue::NULL, &JsValue::from_str(&safe))
            .map_err(|e| SparkError::Storage(format!("idbDelete call failed: {e:?}")))?;
        let promise = Promise::from(val);
        JsFuture::from(promise)
            .await
            .map_err(|e| SparkError::Storage(format!("idbDelete rejected: {e:?}")))?;
        Ok(())
    }
}

fn get_engine(handle_id: u64) -> Result<SparkWalletEngine, String> {
    ENGINES.with(|map| {
        map.borrow()
            .get(&handle_id)
            .map(|e| e.engine.clone())
            .ok_or_else(|| "Spark wallet is not connected".to_string())
    })
}

/// Register the JS Worker's event emitter and IndexedDB storage callbacks once on load.
#[wasm_bindgen]
pub fn spark_wasm_init(
    emit_event: Function,
    idb_load: Function,
    idb_save: Function,
    idb_delete: Function,
) {
    console_error_panic_hook::set_once();
    HOST.with(|c| {
        *c.borrow_mut() = Some(HostCallbacks {
            emit_event,
            idb_load,
            idb_save,
            idb_delete,
        });
    });
}

/// Execute a single JSON-encoded [`SparkWorkerRequest`] and return a JSON-encoded
/// [`SparkWorkerResponse`].
#[wasm_bindgen]
pub async fn spark_wasm_call(request_json: String) -> Result<String, JsValue> {
    let req: SparkWorkerRequest = serde_json::from_str(&request_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid Spark worker request: {e}")))?;

    let resp = dispatch_request(req)
        .await
        .map_err(|e| JsValue::from_str(&e))?;

    serde_json::to_string(&resp)
        .map_err(|e| JsValue::from_str(&format!("Failed serializing Spark worker response: {e}")))
}

async fn dispatch_request(req: SparkWorkerRequest) -> Result<SparkWorkerResponse, String> {
    match req {
        SparkWorkerRequest::DeriveIdentityPubkey { mnemonic, network } => {
            let pk = derive_identity_pubkey_hex(&mnemonic, network).map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::String(pk))
        }
        SparkWorkerRequest::Connect {
            handle_id,
            config,
            emit_events,
        } => {
            let connect_seq = NEXT_CONNECT_SEQ.with(|c| {
                let mut slot = c.borrow_mut();
                let seq = *slot;
                *slot = slot.wrapping_add(1).max(1);
                seq
            });
            CANCELLED_HANDLES.with(|c| {
                c.borrow_mut().remove(&handle_id);
            });
            IN_FLIGHT_CONNECTS.with(|m| {
                m.borrow_mut().insert(handle_id, connect_seq);
            });

            // Disconnect any stale engine using the same handle_id or persistent storage_key first.
            let stale_entries: Vec<EngineEntry> = ENGINES.with(|m| {
                let mut map = m.borrow_mut();
                let mut removed = Vec::new();
                if let Some(old) = map.remove(&handle_id) {
                    removed.push(old);
                }
                if !config.in_memory_storage {
                    let dup_handles: Vec<u64> = map
                        .iter()
                        .filter(|(_, e)| e.storage_key == config.storage_key)
                        .map(|(&k, _)| k)
                        .collect();
                    for k in dup_handles {
                        if let Some(old) = map.remove(&k) {
                            removed.push(old);
                        }
                    }
                }
                removed
            });
            for old in stale_entries {
                teardown_entry(old).await;
            }

            if !is_connect_active(handle_id, connect_seq) {
                clear_in_flight_connect(handle_id, connect_seq);
                return Err(
                    "Spark connect cancelled by concurrent disconnect or reconnect".to_string(),
                );
            }

            let init_cfg = SparkInitConfig {
                mnemonic: Zeroizing::new(config.mnemonic.clone()),
                api_key: config.api_key.clone().map(Zeroizing::new),
                network: config.network,
                lnurl_domain: config.lnurl_domain.clone(),
                proxy: None,
                private_enabled_default: config.private_enabled_default,
            };

            let connect_res = if config.in_memory_storage {
                SparkWalletEngine::connect(
                    init_cfg,
                    config.storage_key.clone(),
                    Arc::new(InMemorySparkBlobStore::new()),
                )
                .await
            } else {
                SparkWalletEngine::connect(
                    init_cfg,
                    config.storage_key.clone(),
                    Arc::new(WorkerIdbBlobStore),
                )
                .await
            };
            let engine = match connect_res {
                Ok(engine) => engine,
                Err(e) => {
                    clear_in_flight_connect(handle_id, connect_seq);
                    return Err(e.to_string());
                }
            };

            if !is_connect_active(handle_id, connect_seq) {
                clear_in_flight_connect(handle_id, connect_seq);
                let _ = engine.disconnect().await;
                return Err(
                    "Spark connect cancelled by concurrent disconnect or reconnect".to_string(),
                );
            }

            let listener_id = if emit_events {
                let lid = engine
                    .add_listener(Arc::new(move |event| {
                        let envelope = SparkWorkerEvent { handle_id, event };
                        if let Ok(json) = serde_json::to_string(&envelope) {
                            HOST.with(|c| {
                                if let Some(host) = c.borrow().as_ref() {
                                    let _ = host
                                        .emit_event
                                        .call1(&JsValue::NULL, &JsValue::from_str(&json));
                                }
                            });
                        }
                    }))
                    .await;
                Some(lid)
            } else {
                None
            };

            if !is_connect_active(handle_id, connect_seq) {
                clear_in_flight_connect(handle_id, connect_seq);
                teardown_entry(EngineEntry {
                    storage_key: config.storage_key.clone(),
                    engine,
                    listener_id,
                })
                .await;
                return Err(
                    "Spark connect cancelled by concurrent disconnect or reconnect".to_string(),
                );
            }
            clear_in_flight_connect(handle_id, connect_seq);

            let overwritten = ENGINES.with(|m| {
                m.borrow_mut().insert(
                    handle_id,
                    EngineEntry {
                        storage_key: config.storage_key.clone(),
                        engine,
                        listener_id,
                    },
                )
            });
            if let Some(prev) = overwritten {
                teardown_entry(prev).await;
            }
            Ok(SparkWorkerResponse::Unit)
        }
        SparkWorkerRequest::Disconnect { handle_id } => {
            IN_FLIGHT_CONNECTS.with(|m| {
                if m.borrow().contains_key(&handle_id) {
                    CANCELLED_HANDLES.with(|c| {
                        c.borrow_mut().insert(handle_id);
                    });
                }
            });
            let removed = ENGINES.with(|m| m.borrow_mut().remove(&handle_id));
            if let Some(entry) = removed {
                teardown_entry(entry).await;
            }
            Ok(SparkWorkerResponse::Unit)
        }
        SparkWorkerRequest::SyncWallet { handle_id } => {
            let engine = get_engine(handle_id)?;
            engine.sync_wallet().await.map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::Unit)
        }
        SparkWorkerRequest::Snapshot {
            handle_id,
            ensure_synced,
        } => {
            let engine = get_engine(handle_id)?;
            let snap = engine
                .snapshot(ensure_synced)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::Snapshot(Box::new(snap)))
        }
        SparkWorkerRequest::PayBolt11Verified {
            handle_id,
            bolt11,
            amount_sats_override,
            idempotency_key,
            timeout_secs,
        } => {
            let engine = get_engine(handle_id)?;
            let outcome = engine
                .pay_bolt11_verified(&bolt11, amount_sats_override, idempotency_key, timeout_secs)
                .await;
            Ok(SparkWorkerResponse::PayOutcome(outcome))
        }
        SparkWorkerRequest::ParseInput { handle_id, raw } => {
            let engine = get_engine(handle_id)?;
            let parsed = engine.parse_input(&raw).await.map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::ParsedInput(parsed))
        }
        SparkWorkerRequest::PreviewSend {
            handle_id,
            input,
            amount_sats,
            comment,
            fees_included,
        } => {
            let engine = get_engine(handle_id)?;
            let preview = engine
                .preview_send(&input, amount_sats, comment, fees_included)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::SendPreview(preview))
        }
        SparkWorkerRequest::ExecuteSend {
            handle_id,
            input,
            amount_sats,
            comment,
            speed,
            fees_included,
        } => {
            let engine = get_engine(handle_id)?;
            let row = engine
                .execute_send(&input, amount_sats, comment, speed, fees_included)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::PaymentRow(Box::new(row)))
        }
        SparkWorkerRequest::ClaimLnurlWithdraw {
            handle_id,
            lnurl_input,
            amount_sats,
        } => {
            let engine = get_engine(handle_id)?;
            let row = engine
                .claim_lnurl_withdraw(&lnurl_input, amount_sats)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::OptPaymentRow(row.map(Box::new)))
        }
        SparkWorkerRequest::CreateBolt11Invoice {
            handle_id,
            amount_sats,
            description,
            expiry_secs,
        } => {
            let engine = get_engine(handle_id)?;
            let inv = engine
                .create_bolt11_invoice(amount_sats, description, expiry_secs)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::String(inv))
        }
        SparkWorkerRequest::CreateSparkInvoice {
            handle_id,
            amount_sats,
            description,
            expiry_time,
        } => {
            let engine = get_engine(handle_id)?;
            let inv = engine
                .create_spark_invoice(amount_sats, description, expiry_time)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::String(inv))
        }
        SparkWorkerRequest::GetSparkAddress { handle_id } => {
            let engine = get_engine(handle_id)?;
            let addr = engine.get_spark_address().await.map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::String(addr))
        }
        SparkWorkerRequest::CheckLightningAddressAvailable {
            handle_id,
            username,
        } => {
            let engine = get_engine(handle_id)?;
            let avail = engine
                .check_lightning_address_available(&username)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::Bool(avail))
        }
        SparkWorkerRequest::RegisterLightningAddress {
            handle_id,
            username,
            description,
        } => {
            let engine = get_engine(handle_id)?;
            let info = engine
                .register_lightning_address(&username, description)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::LightningAddress(info))
        }
        SparkWorkerRequest::DeleteLightningAddress { handle_id } => {
            let engine = get_engine(handle_id)?;
            engine
                .delete_lightning_address()
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::Unit)
        }
        SparkWorkerRequest::AuthorizeLightningAddressTransfer {
            handle_id,
            transferee_pubkey,
        } => {
            let engine = get_engine(handle_id)?;
            let auth = engine
                .authorize_lightning_address_transfer(&transferee_pubkey)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::TransferAuth(auth))
        }
        SparkWorkerRequest::ClaimLightningAddressTransfer {
            handle_id,
            authorization,
            description,
        } => {
            let engine = get_engine(handle_id)?;
            let info = engine
                .claim_lightning_address_transfer(authorization, description)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::LightningAddress(info))
        }
        SparkWorkerRequest::GetBitcoinDepositAddress {
            handle_id,
            new_address,
        } => {
            let engine = get_engine(handle_id)?;
            let addr = engine
                .get_bitcoin_deposit_address(new_address)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::String(addr))
        }
        SparkWorkerRequest::ClaimDeposit {
            handle_id,
            txid,
            vout,
            leeway_sat_per_vbyte,
        } => {
            let engine = get_engine(handle_id)?;
            let msg = engine
                .claim_deposit(&txid, vout, leeway_sat_per_vbyte)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::String(msg))
        }
        SparkWorkerRequest::RefundDeposit {
            handle_id,
            txid,
            vout,
            destination_address,
            fee_sat_per_vbyte,
        } => {
            let engine = get_engine(handle_id)?;
            let rtx = engine
                .refund_deposit(&txid, vout, &destination_address, fee_sat_per_vbyte)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::String(rtx))
        }
        SparkWorkerRequest::QuoteFullDrainWithdraw {
            handle_id,
            destination_address,
            speed,
        } => {
            let engine = get_engine(handle_id)?;
            let quote = engine
                .quote_full_drain_withdraw(&destination_address, speed)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::WithdrawQuote(quote))
        }
        SparkWorkerRequest::ExecuteQuotedWithdraw {
            handle_id,
            confirmed,
        } => {
            let engine = get_engine(handle_id)?;
            let outcome = engine
                .execute_quoted_withdraw(&confirmed)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::WithdrawOutcome(outcome))
        }
        SparkWorkerRequest::OptimizeLeaves { handle_id } => {
            let engine = get_engine(handle_id)?;
            let rounds = engine.optimize_leaves().await.map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::U32(rounds))
        }
        SparkWorkerRequest::SetPrivateMode { handle_id, enabled } => {
            let engine = get_engine(handle_id)?;
            engine
                .set_private_mode(enabled)
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::Unit)
        }
        SparkWorkerRequest::ExportUnilateralExitState { handle_id } => {
            let engine = get_engine(handle_id)?;
            let json = engine
                .export_unilateral_exit_state()
                .await
                .map_err(|e| e.to_string())?;
            Ok(SparkWorkerResponse::String(json))
        }
    }
}
