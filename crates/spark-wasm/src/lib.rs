//! Lazy-loaded Web Worker WASM sidecar for `nostr.blue` Spark Bitcoin Lightning.
//!
//! Runs `nostrblue_spark::SparkWalletEngine` (`breez-sdk-spark`) strictly inside
//! `/spark-worker.js` so users who never enable Spark pay 0 KB on initial page load
//! and FROST/gRPC/sync work stays off the main UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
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

struct InFlightConnect {
    seq: u64,
    persistent_storage_key: Option<String>,
}

/// Monotonic in-flight connect cancellation tracker.
///
/// Tracks a strictly increasing `connect_seq` and per-handle `cancelled_through`
/// watermark so a late-finishing or cancelled older connect can NEVER clear or
/// un-cancel a newer connect on the same handle (or same persistent `storage_key`).
#[derive(Default)]
struct ConnectTracker {
    next_seq: u64,
    in_flight: HashMap<u64, InFlightConnect>,
    cancelled_through: HashMap<u64, u64>,
}

impl ConnectTracker {
    fn begin_connect(&mut self, handle_id: u64, persistent_storage_key: Option<String>) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1).max(1);
        let seq = self.next_seq;

        // If another handle is concurrently connecting against the same persistent storage_key,
        // supersede it so the older connect cannot commit stale state after we take ownership.
        if let Some(ref key) = persistent_storage_key {
            let dup_handles: Vec<(u64, u64)> = self
                .in_flight
                .iter()
                .filter(|(h, entry)| {
                    **h != handle_id
                        && entry.persistent_storage_key.as_deref() == Some(key.as_str())
                })
                .map(|(h, entry)| (*h, entry.seq))
                .collect();
            for (dup_handle, dup_seq) in dup_handles {
                self.in_flight.remove(&dup_handle);
                let wm = self.cancelled_through.entry(dup_handle).or_insert(0);
                *wm = (*wm).max(dup_seq);
            }
        }

        if let Some(prev) = self.in_flight.insert(
            handle_id,
            InFlightConnect {
                seq,
                persistent_storage_key,
            },
        ) {
            let wm = self.cancelled_through.entry(handle_id).or_insert(0);
            *wm = (*wm).max(prev.seq);
        }
        seq
    }

    fn cancel_handle(&mut self, handle_id: u64) {
        let removed_seq = self.in_flight.remove(&handle_id).map(|entry| entry.seq);
        let cutoff = removed_seq.unwrap_or(self.next_seq);
        let wm = self.cancelled_through.entry(handle_id).or_insert(0);
        *wm = (*wm).max(cutoff);
    }

    fn is_active(&self, handle_id: u64, connect_seq: u64) -> bool {
        let is_current = self
            .in_flight
            .get(&handle_id)
            .is_some_and(|entry| entry.seq == connect_seq);
        if !is_current {
            return false;
        }
        let cancelled = self
            .cancelled_through
            .get(&handle_id)
            .copied()
            .unwrap_or(0)
            >= connect_seq;
        !cancelled
    }

    fn finish_connect(&mut self, handle_id: u64, connect_seq: u64) {
        // ONLY clear tracking state when this exact `connect_seq` is still the live
        // in-flight entry for `handle_id`. A cancelled/superseded older connect must
        // NEVER remove `cancelled_through` or clear a newer connect's entry.
        if self
            .in_flight
            .get(&handle_id)
            .is_some_and(|entry| entry.seq == connect_seq)
        {
            self.in_flight.remove(&handle_id);
            if self
                .cancelled_through
                .get(&handle_id)
                .copied()
                .is_some_and(|wm| wm < connect_seq)
            {
                self.cancelled_through.remove(&handle_id);
            }
        }
    }
}

thread_local! {
    static HOST: RefCell<Option<HostCallbacks>> = const { RefCell::new(None) };
    static ENGINES: RefCell<HashMap<u64, EngineEntry>> = RefCell::new(HashMap::new());
    static CONNECT_TRACKER: RefCell<ConnectTracker> = RefCell::new(ConnectTracker::default());
}

async fn teardown_entry(entry: EngineEntry) {
    if let Some(lid) = entry.listener_id {
        let _ = entry.engine.remove_listener(&lid).await;
    }
    let _ = entry.engine.disconnect().await;
}

fn is_connect_active(handle_id: u64, connect_seq: u64) -> bool {
    CONNECT_TRACKER.with(|t| t.borrow().is_active(handle_id, connect_seq))
}

fn clear_in_flight_connect(handle_id: u64, connect_seq: u64) {
    CONNECT_TRACKER.with(|t| t.borrow_mut().finish_connect(handle_id, connect_seq));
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

/// Zero-sized `Send + Sync` adapter delegating encrypted `NBS2` (backward-compatible
/// with `NBS1`) blobs to the Web Worker's IndexedDB (`nostrblue_spark_v1` / `"vault"`).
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

fn get_engine(handle_id: u64) -> SparkResult<SparkWalletEngine> {
    ENGINES.with(|map| {
        map.borrow()
            .get(&handle_id)
            .map(|e| e.engine.clone())
            .ok_or(SparkError::NotConnected)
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
/// [`SparkWorkerResponse`] (preserving typed [`SparkError`] variants in
/// [`SparkWorkerResponse::Error`]).
#[wasm_bindgen]
pub async fn spark_wasm_call(request_json: String) -> Result<String, JsValue> {
    let request_json = Zeroizing::new(request_json);
    let req: SparkWorkerRequest = serde_json::from_str(request_json.as_str())
        .map_err(|e| JsValue::from_str(&format!("Invalid Spark worker request: {e}")))?;
    drop(request_json);

    let resp = match dispatch_request(req).await {
        Ok(ok) => ok,
        Err(err) => SparkWorkerResponse::Error(err),
    };

    serde_json::to_string(&resp)
        .map_err(|e| JsValue::from_str(&format!("Failed serializing Spark worker response: {e}")))
}

async fn dispatch_request(req: SparkWorkerRequest) -> SparkResult<SparkWorkerResponse> {
    match req {
        SparkWorkerRequest::DeriveIdentityPubkey { mnemonic, network } => {
            let pk = derive_identity_pubkey_hex(&mnemonic, network)?;
            Ok(SparkWorkerResponse::String(pk))
        }
        SparkWorkerRequest::Connect {
            handle_id,
            config,
            emit_events,
        } => {
            let persistent_key = (!config.in_memory_storage).then(|| config.storage_key.clone());
            let connect_seq =
                CONNECT_TRACKER.with(|t| t.borrow_mut().begin_connect(handle_id, persistent_key));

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
                return Err(SparkError::Sdk(
                    "Spark connect cancelled by concurrent disconnect or reconnect".to_string(),
                ));
            }

            let init_cfg = SparkInitConfig {
                mnemonic: Zeroizing::new(config.mnemonic.clone()),
                api_key: config.api_key.clone().map(Zeroizing::new),
                network: config.network,
                lnurl_domain: config.lnurl_domain.clone(),
                proxy: None,
                private_enabled_default: config.private_enabled_default,
                max_deposit_claim_fee: config.max_deposit_claim_fee,
                real_time_sync_enabled: config.real_time_sync_enabled,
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
                    return Err(e);
                }
            };

            if !is_connect_active(handle_id, connect_seq) {
                clear_in_flight_connect(handle_id, connect_seq);
                let _ = engine.disconnect().await;
                return Err(SparkError::Sdk(
                    "Spark connect cancelled by concurrent disconnect or reconnect".to_string(),
                ));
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
                return Err(SparkError::Sdk(
                    "Spark connect cancelled by concurrent disconnect or reconnect".to_string(),
                ));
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
            CONNECT_TRACKER.with(|t| t.borrow_mut().cancel_handle(handle_id));
            let removed = ENGINES.with(|m| m.borrow_mut().remove(&handle_id));
            if let Some(entry) = removed {
                teardown_entry(entry).await;
            }
            Ok(SparkWorkerResponse::Unit)
        }
        SparkWorkerRequest::SyncWallet { handle_id } => {
            let engine = get_engine(handle_id)?;
            engine.sync_wallet().await?;
            Ok(SparkWorkerResponse::Unit)
        }
        SparkWorkerRequest::Snapshot {
            handle_id,
            ensure_synced,
        } => {
            let engine = get_engine(handle_id)?;
            let snap = engine.snapshot(ensure_synced).await?;
            Ok(SparkWorkerResponse::Snapshot(Box::new(snap)))
        }
        SparkWorkerRequest::ListPaymentsPage { handle_id, query } => {
            let engine = get_engine(handle_id)?;
            let page = engine.list_payments_page(query).await?;
            Ok(SparkWorkerResponse::PaymentsPage(page))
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
            let parsed = engine.parse_input(&raw).await?;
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
                .await?;
            Ok(SparkWorkerResponse::SendPreview(preview))
        }
        SparkWorkerRequest::ExecuteSend {
            handle_id,
            input,
            amount_sats,
            comment,
            speed,
            fees_included,
            quote_id,
            idempotency_key,
        } => {
            let engine = get_engine(handle_id)?;
            let row = engine
                .execute_send(
                    &input,
                    amount_sats,
                    comment,
                    speed,
                    fees_included,
                    quote_id,
                    idempotency_key,
                )
                .await?;
            Ok(SparkWorkerResponse::PaymentRow(Box::new(row)))
        }
        SparkWorkerRequest::GetPayment {
            handle_id,
            payment_id,
        } => {
            let engine = get_engine(handle_id)?;
            let row = engine.get_payment(&payment_id).await?;
            Ok(SparkWorkerResponse::OptPaymentRow(row.map(Box::new)))
        }
        SparkWorkerRequest::ClaimLnurlWithdraw {
            handle_id,
            lnurl_input,
            amount_sats,
        } => {
            let engine = get_engine(handle_id)?;
            let row = engine
                .claim_lnurl_withdraw(&lnurl_input, amount_sats)
                .await?;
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
                .await?;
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
                .await?;
            Ok(SparkWorkerResponse::String(inv))
        }
        SparkWorkerRequest::GetSparkAddress { handle_id } => {
            let engine = get_engine(handle_id)?;
            let addr = engine.get_spark_address().await?;
            Ok(SparkWorkerResponse::String(addr))
        }
        SparkWorkerRequest::CheckLightningAddressAvailable {
            handle_id,
            username,
        } => {
            let engine = get_engine(handle_id)?;
            let avail = engine.check_lightning_address_available(&username).await?;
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
                .await?;
            Ok(SparkWorkerResponse::LightningAddress(info))
        }
        SparkWorkerRequest::DeleteLightningAddress { handle_id } => {
            let engine = get_engine(handle_id)?;
            engine.delete_lightning_address().await?;
            Ok(SparkWorkerResponse::Unit)
        }
        SparkWorkerRequest::AuthorizeLightningAddressTransfer {
            handle_id,
            transferee_pubkey,
        } => {
            let engine = get_engine(handle_id)?;
            let auth = engine
                .authorize_lightning_address_transfer(&transferee_pubkey)
                .await?;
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
                .await?;
            Ok(SparkWorkerResponse::LightningAddress(info))
        }
        SparkWorkerRequest::GetBitcoinDepositAddress {
            handle_id,
            new_address,
        } => {
            let engine = get_engine(handle_id)?;
            let addr = engine.get_bitcoin_deposit_address(new_address).await?;
            Ok(SparkWorkerResponse::String(addr))
        }
        SparkWorkerRequest::FetchClaimDepositQuote {
            handle_id,
            txid,
            vout,
        } => {
            let engine = get_engine(handle_id)?;
            let quote = engine.fetch_claim_deposit_quote(&txid, vout).await?;
            Ok(SparkWorkerResponse::ClaimDepositQuote(quote))
        }
        SparkWorkerRequest::ClaimDeposit {
            handle_id,
            txid,
            vout,
            max_fee,
        } => {
            let engine = get_engine(handle_id)?;
            let msg = engine.claim_deposit(&txid, vout, max_fee).await?;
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
                .await?;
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
                .await?;
            Ok(SparkWorkerResponse::WithdrawQuote(quote))
        }
        SparkWorkerRequest::ExecuteQuotedWithdraw {
            handle_id,
            confirmed,
        } => {
            let engine = get_engine(handle_id)?;
            let outcome = engine.execute_quoted_withdraw(&confirmed).await?;
            Ok(SparkWorkerResponse::WithdrawOutcome(outcome))
        }
        SparkWorkerRequest::OptimizeLeaves { handle_id } => {
            let engine = get_engine(handle_id)?;
            let rounds = engine.optimize_leaves().await?;
            Ok(SparkWorkerResponse::U32(rounds))
        }
        SparkWorkerRequest::SetPrivateMode { handle_id, enabled } => {
            let engine = get_engine(handle_id)?;
            engine.set_private_mode(enabled).await?;
            Ok(SparkWorkerResponse::Unit)
        }
        SparkWorkerRequest::ExportUnilateralExitState { handle_id } => {
            let engine = get_engine(handle_id)?;
            let export = engine.export_unilateral_exit_state().await?;
            Ok(SparkWorkerResponse::ExitStateExport(export))
        }
        SparkWorkerRequest::ImportUnilateralExitState {
            handle_id,
            exit_state,
        } => {
            let engine = get_engine(handle_id)?;
            let res = engine.import_unilateral_exit_state(&exit_state).await?;
            Ok(SparkWorkerResponse::ExitStateImport(res))
        }
        SparkWorkerRequest::PrepareRecoverFunds {
            handle_id,
            destination,
            fee_rate_sat_per_vbyte,
            selection,
        } => {
            let engine = get_engine(handle_id)?;
            let quote = engine
                .prepare_recover_funds(&destination, fee_rate_sat_per_vbyte, selection)
                .await?;
            Ok(SparkWorkerResponse::PrepareRecoverFunds(Box::new(quote)))
        }
        SparkWorkerRequest::RecoverFunds {
            handle_id,
            prepared_json,
            cooperative_only,
        } => {
            let engine = get_engine(handle_id)?;
            let built = engine
                .recover_funds(&prepared_json, cooperative_only)
                .await?;
            Ok(SparkWorkerResponse::RecoverFunds(Box::new(built)))
        }
        SparkWorkerRequest::CheckRecoverFunds {
            handle_id,
            recovery_json,
        } => {
            let engine = get_engine(handle_id)?;
            let checked = engine.check_recover_funds(&recovery_json).await?;
            Ok(SparkWorkerResponse::CheckRecoverFunds(Box::new(checked)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_cancelled_connect_cannot_uncancel_newer_connect_on_same_handle() {
        let mut tracker = ConnectTracker::default();
        let seq1 = tracker.begin_connect(7, Some("vault_a".into()));
        assert!(tracker.is_active(7, seq1));

        tracker.cancel_handle(7);
        assert!(!tracker.is_active(7, seq1));

        let seq2 = tracker.begin_connect(7, Some("vault_a".into()));
        assert!(tracker.is_active(7, seq2));

        // Cancel the newer connect before the older connect finishes.
        tracker.cancel_handle(7);
        assert!(!tracker.is_active(7, seq2));

        // Late-finishing seq1 calls finish_connect — MUST NOT un-cancel seq2.
        tracker.finish_connect(7, seq1);
        assert!(!tracker.is_active(7, seq2));
        assert!(!tracker.is_active(7, seq1));

        // A third connect on the same handle works cleanly after cancellations.
        let seq3 = tracker.begin_connect(7, Some("vault_a".into()));
        assert!(tracker.is_active(7, seq3));
        // Late seq2 finish MUST NOT clear active seq3.
        tracker.finish_connect(7, seq2);
        assert!(tracker.is_active(7, seq3));
        tracker.finish_connect(7, seq3);
        assert!(!tracker.is_active(7, seq3));
    }

    #[test]
    fn persistent_connect_on_new_handle_supersedes_same_storage_key() {
        let mut tracker = ConnectTracker::default();
        let seq1 = tracker.begin_connect(1, Some("spark_wallet_pk_fp".into()));
        assert!(tracker.is_active(1, seq1));

        let seq2 = tracker.begin_connect(2, Some("spark_wallet_pk_fp".into()));
        assert!(!tracker.is_active(1, seq1));
        assert!(tracker.is_active(2, seq2));

        // In-memory connects (None storage_key) do not supersede each other.
        let seq3 = tracker.begin_connect(3, None);
        let seq4 = tracker.begin_connect(4, None);
        assert!(tracker.is_active(3, seq3));
        assert!(tracker.is_active(4, seq4));
    }
}
