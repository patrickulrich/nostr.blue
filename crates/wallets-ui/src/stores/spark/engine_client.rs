//! Platform-dispatched Spark engine client:
//! - Desktop & FOSS Android (`feature = "spark_native"`): invokes
//!   `nostrblue_spark::SparkWalletEngine` directly in-process with atomic encrypted
//!   file storage (`PlatformSparkBlobStore`).
//! - Web WASM (`target_arch = "wasm32"`): lazily spawns `/spark-worker.js` which
//!   loads `/spark-sdk/nostrblue_spark_wasm_bg.wasm` on demand, keeping initial
//!   page load free of the Spark SDK and running FROST/gRPC/sync off the UI thread.
//! - Host non-native test builds (`--no-default-features --features web` on Linux):
//!   cleanly returns an error if invoked outside a browser worker.

use std::sync::Arc;

use nostrblue_spark::{SparkEventSummary, SparkWorkerRequest};

/// Canonical Web Worker IPC contract shared with `src/js/spark-worker.js`.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const SPARK_WORKER_SCRIPT_PATH: &str = "/spark-worker.js";
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const SPARK_WORKER_FIELD_PAYLOAD: &str = "payloadJson";
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const SPARK_WORKER_EVENT_TYPE: &str = "event";
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const SPARK_WORKER_RESPONSE_TYPE: &str = "response";

pub type SparkEventCallback = Arc<dyn Fn(SparkEventSummary) + Send + Sync>;

/// Returns `true` for Spark worker RPCs that initiate or finalize fund movements
/// whose network timeout must be surfaced strictly as an ambiguous outcome rather
/// than terminating the shared worker (`W1-P1-08`).
#[cfg_attr(
    not(all(not(feature = "spark_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
fn is_payment_worker_rpc(req: &SparkWorkerRequest) -> bool {
    matches!(
        req,
        SparkWorkerRequest::PayBolt11Verified { .. }
            | SparkWorkerRequest::ExecuteSend { .. }
            | SparkWorkerRequest::ExecuteQuotedWithdraw { .. }
            | SparkWorkerRequest::ClaimLnurlWithdraw { .. }
            | SparkWorkerRequest::ClaimDeposit { .. }
            | SparkWorkerRequest::RefundDeposit { .. }
            | SparkWorkerRequest::RecoverFunds { .. }
    )
}

/// Returns `true` for Spark worker RPCs that mutate wallet/session state and must
/// be serialized through the async worker mutex so concurrent mutations cannot
/// race or corrupt shared worker state (`W1-P1-08`).
#[cfg_attr(
    not(all(not(feature = "spark_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
fn is_mutating_worker_rpc(req: &SparkWorkerRequest) -> bool {
    is_payment_worker_rpc(req)
        || matches!(
            req,
            SparkWorkerRequest::Connect { .. }
                | SparkWorkerRequest::Disconnect { .. }
                | SparkWorkerRequest::SyncWallet { .. }
                | SparkWorkerRequest::Snapshot {
                    ensure_synced: true,
                    ..
                }
                | SparkWorkerRequest::CreateBolt11Invoice { .. }
                | SparkWorkerRequest::CreateSparkInvoice { .. }
                | SparkWorkerRequest::RegisterLightningAddress { .. }
                | SparkWorkerRequest::DeleteLightningAddress { .. }
                | SparkWorkerRequest::AuthorizeLightningAddressTransfer { .. }
                | SparkWorkerRequest::ClaimLightningAddressTransfer { .. }
                | SparkWorkerRequest::GetBitcoinDepositAddress {
                    new_address: true,
                    ..
                }
                | SparkWorkerRequest::OptimizeLeaves { .. }
                | SparkWorkerRequest::SetPrivateMode { .. }
                | SparkWorkerRequest::ImportUnilateralExitState { .. }
                | SparkWorkerRequest::PrepareRecoverFunds { .. }
        )
}

#[cfg_attr(
    not(all(not(feature = "spark_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerTimeoutAction {
    /// Timed-out payment RPC: never kill the worker; surface strict ambiguity so the user
    /// inspects payment history and late events/responses can still settle.
    KeepWorkerAliveAmbiguous,
    /// Non-payment RPC timed out while unrelated requests are still in flight: keep the shared
    /// worker alive so sibling requests (especially payments) are not aborted.
    KeepWorkerAlive,
    /// Non-payment RPC timed out and no other worker requests remain in flight: safe to recycle.
    TerminateAndResetWorker,
}

#[cfg_attr(
    not(all(not(feature = "spark_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
fn decide_worker_timeout_action(
    timed_out_is_payment: bool,
    remaining_pending_count: usize,
    remaining_payment_count: usize,
) -> WorkerTimeoutAction {
    if timed_out_is_payment {
        WorkerTimeoutAction::KeepWorkerAliveAmbiguous
    } else if remaining_pending_count > 0 || remaining_payment_count > 0 {
        WorkerTimeoutAction::KeepWorkerAlive
    } else {
        WorkerTimeoutAction::TerminateAndResetWorker
    }
}

#[cfg(feature = "spark_native")]
mod imp {
    use std::sync::Arc;

    use nostrblue_spark::{
        derive_identity_pubkey_hex, InMemorySparkBlobStore, SparkCheckRecoverFundsResult,
        SparkClaimDepositQuote, SparkDepositMaxFee, SparkExitStateExport,
        SparkExitStateImportResult, SparkInitConfig, SparkLightningAddress, SparkNetwork,
        SparkOnchainSpeed, SparkParsedInput, SparkPayOutcome, SparkPaymentRow, SparkPaymentsPage,
        SparkPaymentsPageQuery, SparkPrepareRecoverFundsResult, SparkRecoverFundsResult,
        SparkRecoverySelection, SparkResult, SparkSendPreview, SparkTransferAuth,
        SparkWalletEngine, SparkWalletSnapshot, SparkWithdrawOutcome, SparkWithdrawQuote,
    };

    use super::SparkEventCallback;
    use crate::stores::spark::storage::PlatformSparkBlobStore;

    #[derive(Clone)]
    pub struct SparkEngineClient {
        engine: SparkWalletEngine,
    }

    impl SparkEngineClient {
        pub fn terminate_worker_sync(_reason: &str) {}

        pub async fn derive_identity_pubkey_hex(
            mnemonic: &str,
            network: SparkNetwork,
        ) -> SparkResult<String> {
            derive_identity_pubkey_hex(mnemonic, network)
        }

        pub async fn connect(
            init: SparkInitConfig,
            storage_key: String,
            in_memory_storage: bool,
            listener: Option<SparkEventCallback>,
        ) -> SparkResult<(Self, Option<String>)> {
            let engine = if in_memory_storage {
                SparkWalletEngine::connect(
                    init,
                    storage_key,
                    Arc::new(InMemorySparkBlobStore::new()),
                )
                .await?
            } else {
                SparkWalletEngine::connect(init, storage_key, Arc::new(PlatformSparkBlobStore))
                    .await?
            };
            let lid = if let Some(cb) = listener {
                Some(engine.add_listener(cb).await)
            } else {
                None
            };
            Ok((Self { engine }, lid))
        }

        pub async fn disconnect(&self, listener_id: Option<&str>) -> SparkResult<()> {
            if let Some(lid) = listener_id {
                let _ = self.engine.remove_listener(lid).await;
            }
            self.engine.disconnect().await
        }

        pub async fn sync_wallet(&self) -> SparkResult<()> {
            self.engine.sync_wallet().await
        }

        pub async fn snapshot(&self, ensure_synced: bool) -> SparkResult<SparkWalletSnapshot> {
            self.engine.snapshot(ensure_synced).await
        }

        pub async fn list_payments_page(
            &self,
            query: SparkPaymentsPageQuery,
        ) -> SparkResult<SparkPaymentsPage> {
            self.engine.list_payments_page(query).await
        }

        pub async fn pay_bolt11_verified(
            &self,
            bolt11: &str,
            amount_sats_override: Option<u64>,
            idempotency_key: Option<String>,
            timeout_secs: Option<u32>,
        ) -> SparkPayOutcome {
            self.engine
                .pay_bolt11_verified(bolt11, amount_sats_override, idempotency_key, timeout_secs)
                .await
        }

        pub async fn parse_input(&self, raw: &str) -> SparkResult<SparkParsedInput> {
            self.engine.parse_input(raw).await
        }

        pub async fn preview_send(
            &self,
            input: &str,
            amount_sats: Option<u64>,
            comment: Option<String>,
            fees_included: bool,
        ) -> SparkResult<SparkSendPreview> {
            self.engine
                .preview_send(input, amount_sats, comment, fees_included)
                .await
        }

        #[allow(clippy::too_many_arguments)]
        pub async fn execute_send(
            &self,
            input: &str,
            amount_sats: Option<u64>,
            comment: Option<String>,
            speed: SparkOnchainSpeed,
            fees_included: bool,
            quote_id: Option<String>,
            idempotency_key: Option<String>,
        ) -> SparkResult<SparkPaymentRow> {
            self.engine
                .execute_send(
                    input,
                    amount_sats,
                    comment,
                    speed,
                    fees_included,
                    quote_id,
                    idempotency_key,
                )
                .await
        }

        pub async fn get_payment(&self, payment_id: &str) -> SparkResult<Option<SparkPaymentRow>> {
            self.engine.get_payment(payment_id).await
        }

        pub async fn claim_lnurl_withdraw(
            &self,
            lnurl_input: &str,
            amount_sats: u64,
        ) -> SparkResult<Option<SparkPaymentRow>> {
            self.engine
                .claim_lnurl_withdraw(lnurl_input, amount_sats)
                .await
        }

        pub async fn create_bolt11_invoice(
            &self,
            amount_sats: Option<u64>,
            description: Option<String>,
            expiry_secs: Option<u32>,
        ) -> SparkResult<String> {
            self.engine
                .create_bolt11_invoice(amount_sats, description, expiry_secs)
                .await
        }

        pub async fn create_spark_invoice(
            &self,
            amount_sats: Option<u64>,
            description: Option<String>,
            expiry_time: Option<u64>,
        ) -> SparkResult<String> {
            self.engine
                .create_spark_invoice(amount_sats, description, expiry_time)
                .await
        }

        pub async fn get_spark_address(&self) -> SparkResult<String> {
            self.engine.get_spark_address().await
        }

        pub async fn check_lightning_address_available(&self, username: &str) -> SparkResult<bool> {
            self.engine.check_lightning_address_available(username).await
        }

        pub async fn register_lightning_address(
            &self,
            username: &str,
            description: Option<String>,
        ) -> SparkResult<SparkLightningAddress> {
            self.engine
                .register_lightning_address(username, description)
                .await
        }

        pub async fn delete_lightning_address(&self) -> SparkResult<()> {
            self.engine.delete_lightning_address().await
        }

        pub async fn authorize_lightning_address_transfer(
            &self,
            transferee_pubkey: &str,
        ) -> SparkResult<SparkTransferAuth> {
            self.engine
                .authorize_lightning_address_transfer(transferee_pubkey)
                .await
        }

        pub async fn claim_lightning_address_transfer(
            &self,
            authorization: SparkTransferAuth,
            description: Option<String>,
        ) -> SparkResult<SparkLightningAddress> {
            self.engine
                .claim_lightning_address_transfer(authorization, description)
                .await
        }

        pub async fn get_bitcoin_deposit_address(&self, new_address: bool) -> SparkResult<String> {
            self.engine.get_bitcoin_deposit_address(new_address).await
        }

        pub async fn fetch_claim_deposit_quote(
            &self,
            txid: &str,
            vout: u32,
        ) -> SparkResult<SparkClaimDepositQuote> {
            self.engine.fetch_claim_deposit_quote(txid, vout).await
        }

        pub async fn claim_deposit(
            &self,
            txid: &str,
            vout: u32,
            max_fee: SparkDepositMaxFee,
        ) -> SparkResult<String> {
            self.engine.claim_deposit(txid, vout, max_fee).await
        }

        pub async fn refund_deposit(
            &self,
            txid: &str,
            vout: u32,
            destination_address: &str,
            fee_sat_per_vbyte: u64,
        ) -> SparkResult<String> {
            self.engine
                .refund_deposit(txid, vout, destination_address, fee_sat_per_vbyte)
                .await
        }

        pub async fn quote_full_drain_withdraw(
            &self,
            destination_address: &str,
            speed: SparkOnchainSpeed,
        ) -> SparkResult<SparkWithdrawQuote> {
            self.engine
                .quote_full_drain_withdraw(destination_address, speed)
                .await
        }

        pub async fn execute_quoted_withdraw(
            &self,
            confirmed: &SparkWithdrawQuote,
        ) -> SparkResult<SparkWithdrawOutcome> {
            self.engine.execute_quoted_withdraw(confirmed).await
        }

        pub async fn optimize_leaves(&self) -> SparkResult<u32> {
            self.engine.optimize_leaves().await
        }

        pub async fn set_private_mode(&self, enabled: bool) -> SparkResult<()> {
            self.engine.set_private_mode(enabled).await
        }

        pub async fn export_unilateral_exit_state(&self) -> SparkResult<SparkExitStateExport> {
            self.engine.export_unilateral_exit_state().await
        }

        pub async fn import_unilateral_exit_state(
            &self,
            exit_state: &str,
        ) -> SparkResult<SparkExitStateImportResult> {
            self.engine.import_unilateral_exit_state(exit_state).await
        }

        pub async fn prepare_recover_funds(
            &self,
            destination: &str,
            fee_rate_sat_per_vbyte: u64,
            selection: SparkRecoverySelection,
        ) -> SparkResult<SparkPrepareRecoverFundsResult> {
            self.engine
                .prepare_recover_funds(destination, fee_rate_sat_per_vbyte, selection)
                .await
        }

        pub async fn recover_funds(
            &self,
            prepared_json: &str,
            cooperative_only: bool,
        ) -> SparkResult<SparkRecoverFundsResult> {
            self.engine
                .recover_funds(prepared_json, cooperative_only)
                .await
        }

        pub async fn check_recover_funds(
            &self,
            recovery_json: &str,
        ) -> SparkResult<SparkCheckRecoverFundsResult> {
            self.engine.check_recover_funds(recovery_json).await
        }
    }
}

#[cfg(all(not(feature = "spark_native"), target_arch = "wasm32"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::LazyLock;

    use futures::channel::oneshot;
    use js_sys::{Object, Reflect};
    use nostrblue_spark::{
        SecretRpcString, SparkCheckRecoverFundsResult, SparkClaimDepositQuote, SparkConnectRpc,
        SparkDepositMaxFee, SparkError, SparkExitStateExport, SparkExitStateImportResult,
        SparkInitConfig, SparkLightningAddress, SparkNetwork, SparkOnchainSpeed, SparkParsedInput,
        SparkPayOutcome, SparkPaymentRow, SparkPaymentsPage, SparkPaymentsPageQuery,
        SparkPrepareRecoverFundsResult, SparkRecoverFundsResult, SparkRecoverySelection,
        SparkResult, SparkSendPreview, SparkTransferAuth, SparkWalletSnapshot,
        SparkWithdrawOutcome, SparkWithdrawQuote, SparkWorkerEvent, SparkWorkerRequest,
        SparkWorkerResponse, Zeroizing,
    };
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

    use super::{
        decide_worker_timeout_action, is_mutating_worker_rpc, is_payment_worker_rpc,
        SparkEventCallback, WorkerTimeoutAction, SPARK_WORKER_EVENT_TYPE,
        SPARK_WORKER_FIELD_PAYLOAD, SPARK_WORKER_RESPONSE_TYPE, SPARK_WORKER_SCRIPT_PATH,
    };

    static NEXT_HANDLE_ID: AtomicU64 = AtomicU64::new(1);
    static NEXT_WORKER_GEN: AtomicU64 = AtomicU64::new(1);
    /// Serializes mutating Spark Web Worker RPCs so concurrent sends, claims, connects,
    /// and syncs cannot race against shared worker state (`W1-P1-08`).
    static MUTATING_RPC_LOCK: LazyLock<tokio::sync::Mutex<()>> =
        LazyLock::new(|| tokio::sync::Mutex::new(()));

    struct PendingRpc {
        tx: oneshot::Sender<Result<String, String>>,
        is_payment: bool,
    }

    struct WorkerState {
        worker_gen: u64,
        worker: Worker,
        next_req_id: u64,
        pending: HashMap<u64, PendingRpc>,
        listeners: HashMap<u64, SparkEventCallback>,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
        _on_error: Closure<dyn FnMut(ErrorEvent)>,
        _on_message_error: Closure<dyn FnMut(MessageEvent)>,
    }

    thread_local! {
        static SPARK_WORKER: RefCell<Option<WorkerState>> = const { RefCell::new(None) };
    }

    fn terminate_and_reset_worker(
        reason: &str,
        expected_gen: Option<u64>,
        mark_wallet_fault: bool,
    ) {
        let (terminated, drained): (bool, Vec<oneshot::Sender<Result<String, String>>>) =
            SPARK_WORKER.with(|c| {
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
                    .map(|st| st.pending.drain().map(|(_, entry)| entry.tx).collect())
                    .unwrap_or_default();
                if let Some(st) = slot.take() {
                    st.worker.terminate();
                }
                (true, txs)
            });
        for tx in drained {
            let _ = tx.send(Err(reason.to_string()));
        }
        if terminated && mark_wallet_fault {
            crate::stores::spark::init::clear_engine_on_worker_fault(reason);
        }
    }

    fn ensure_worker() -> SparkResult<u64> {
        SPARK_WORKER.with(|cell| {
            if let Some(st) = cell.borrow().as_ref() {
                return Ok(st.worker_gen);
            }
            let worker_gen = NEXT_WORKER_GEN.fetch_add(1, Ordering::SeqCst);
            let opts = WorkerOptions::new();
            opts.set_type(WorkerType::Module);
            let worker =
                Worker::new_with_options(SPARK_WORKER_SCRIPT_PATH, &opts).map_err(|e| {
                    SparkError::Sdk(format!(
                        "Failed to start {SPARK_WORKER_SCRIPT_PATH}: {e:?}"
                    ))
                })?;

            let on_message = Closure::wrap(Box::new(move |ev: MessageEvent| {
                let is_current = SPARK_WORKER.with(|c| {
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
                    .and_then(|v| v.as_string())
                    .unwrap_or_default();

                if msg_type == SPARK_WORKER_EVENT_TYPE {
                    if let Some(event_json) = Reflect::get(&data, &JsValue::from_str("eventJson"))
                        .ok()
                        .and_then(|v| v.as_string())
                        && let Ok(env) = serde_json::from_str::<SparkWorkerEvent>(&event_json)
                    {
                        let cb = SPARK_WORKER.with(|c| {
                            c.borrow()
                                .as_ref()
                                .filter(|st| st.worker_gen == worker_gen)
                                .and_then(|st| st.listeners.get(&env.handle_id).cloned())
                        });
                        if let Some(cb) = cb {
                            cb(env.event);
                        }
                    }
                    return;
                }

                if msg_type == SPARK_WORKER_RESPONSE_TYPE {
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
                        let entry = SPARK_WORKER.with(|c| {
                            c.borrow_mut()
                                .as_mut()
                                .filter(|st| st.worker_gen == worker_gen)
                                .and_then(|st| st.pending.remove(&req_id))
                        });
                        if let Some(entry) = entry {
                            let res = if ok {
                                Ok(result_str.unwrap_or_default())
                            } else {
                                Err(error_str
                                    .unwrap_or_else(|| "Spark worker request failed".into()))
                            };
                            let _ = entry.tx.send(res);
                        }
                    }
                }
            }) as Box<dyn FnMut(MessageEvent)>);

            let on_error = Closure::wrap(Box::new(move |ev: ErrorEvent| {
                let msg = ev.message();
                terminate_and_reset_worker(
                    &format!("Spark worker crashed: {msg}"),
                    Some(worker_gen),
                    true,
                );
            }) as Box<dyn FnMut(ErrorEvent)>);

            let on_message_error = Closure::wrap(Box::new(move |_ev: MessageEvent| {
                terminate_and_reset_worker(
                    "Spark worker message deserialization error",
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
                next_req_id: 1,
                pending: HashMap::new(),
                listeners: HashMap::new(),
                _on_message: on_message,
                _on_error: on_error,
                _on_message_error: on_message_error,
            });
            Ok(worker_gen)
        })
    }

    const SPARK_WORKER_RPC_TIMEOUT_MS: u32 = 60_000;
    const SPARK_WORKER_RECOVERY_TIMEOUT_MS: u32 = 120_000;

    fn rpc_timeout_ms_for(req: &SparkWorkerRequest) -> u32 {
        match req {
            SparkWorkerRequest::PayBolt11Verified {
                timeout_secs: Some(secs),
                ..
            } => secs
                .saturating_add(15)
                .saturating_mul(1_000)
                .max(SPARK_WORKER_RPC_TIMEOUT_MS),
            SparkWorkerRequest::PrepareRecoverFunds { .. }
            | SparkWorkerRequest::RecoverFunds { .. }
            | SparkWorkerRequest::CheckRecoverFunds { .. } => SPARK_WORKER_RECOVERY_TIMEOUT_MS,
            _ => SPARK_WORKER_RPC_TIMEOUT_MS,
        }
    }

    async fn call_worker(
        expected_worker_gen: Option<u64>,
        req: SparkWorkerRequest,
    ) -> SparkResult<SparkWorkerResponse> {
        let is_payment = is_payment_worker_rpc(&req);
        let is_mutating = is_mutating_worker_rpc(&req);
        let _mutating_guard = if is_mutating {
            Some(MUTATING_RPC_LOCK.lock().await)
        } else {
            None
        };

        let timeout_ms = rpc_timeout_ms_for(&req);
        let active_gen = match expected_worker_gen {
            Some(exp) => {
                let alive = SPARK_WORKER.with(|c| {
                    c.borrow()
                        .as_ref()
                        .is_some_and(|st| st.worker_gen == exp)
                });
                if !alive {
                    return Err(SparkError::Sdk(
                        "Spark worker was reset; please reconnect Spark wallet".into(),
                    ));
                }
                exp
            }
            None => ensure_worker()?,
        };
        let payload_json = Zeroizing::new(
            serde_json::to_string(&req)
                .map_err(|e| SparkError::Sdk(format!("serialize Spark worker request: {e}")))?,
        );

        let (tx, rx) = oneshot::channel();
        let req_id: u64 = SPARK_WORKER.with(|cell| -> SparkResult<u64> {
            let mut slot = cell.borrow_mut();
            let st = slot
                .as_mut()
                .filter(|st| st.worker_gen == active_gen)
                .ok_or_else(|| SparkError::Sdk("Spark worker unavailable".into()))?;
            let id = st.next_req_id;
            st.next_req_id = st.next_req_id.wrapping_add(1).max(1);
            st.pending.insert(id, PendingRpc { tx, is_payment });

            let msg = Object::new();
            let _ = Reflect::set(&msg, &JsValue::from_str("id"), &JsValue::from_f64(id as f64));
            let _ = Reflect::set(
                &msg,
                &JsValue::from_str(SPARK_WORKER_FIELD_PAYLOAD),
                &JsValue::from_str(payload_json.as_str()),
            );
            st.worker.post_message(&msg).map_err(|e| {
                st.pending.remove(&id);
                SparkError::Sdk(format!("postMessage to Spark worker failed: {e:?}"))
            })?;
            Ok(id)
        })?;
        drop(payload_json);

        let raw_res = {
            use futures::future::{select, Either};
            use std::pin::pin;
            let recv_fut = pin!(rx);
            let timeout_fut = pin!(crate::platform::timer::sleep_ms(timeout_ms));
            match select(recv_fut, timeout_fut).await {
                Either::Left((res, _)) => match res {
                    Ok(Ok(s)) => s,
                    Ok(Err(e)) => return Err(SparkError::Sdk(e)),
                    Err(_) => {
                        let msg = if is_payment {
                            "Payment status is ambiguous: Spark worker dropped response channel; check payment history before retrying"
                                .to_string()
                        } else {
                            "Spark worker dropped response channel".to_string()
                        };
                        let remaining_pending = SPARK_WORKER.with(|cell| {
                            cell.borrow()
                                .as_ref()
                                .filter(|st| st.worker_gen == active_gen)
                                .map(|st| st.pending.len())
                                .unwrap_or(0)
                        });
                        if !is_payment && remaining_pending == 0 {
                            terminate_and_reset_worker(&msg, Some(active_gen), true);
                        }
                        return Err(SparkError::Sdk(msg));
                    }
                },
                Either::Right((_, _)) => {
                    let (remaining_pending, remaining_payments) = SPARK_WORKER.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut()
                            && st.worker_gen == active_gen
                        {
                            st.pending.remove(&req_id);
                            let rem_all = st.pending.len();
                            let rem_pay = st.pending.values().filter(|p| p.is_payment).count();
                            (rem_all, rem_pay)
                        } else {
                            (0, 0)
                        }
                    });
                    match decide_worker_timeout_action(
                        is_payment,
                        remaining_pending,
                        remaining_payments,
                    ) {
                        WorkerTimeoutAction::KeepWorkerAliveAmbiguous => {
                            return Err(SparkError::Sdk(format!(
                                "Payment status is ambiguous: Spark worker RPC timed out after {}s; check payment history before retrying",
                                timeout_ms / 1_000
                            )));
                        }
                        WorkerTimeoutAction::KeepWorkerAlive => {
                            return Err(SparkError::Sdk(format!(
                                "Spark worker RPC timed out after {}s while {remaining_pending} other worker request(s) remained in flight",
                                timeout_ms / 1_000
                            )));
                        }
                        WorkerTimeoutAction::TerminateAndResetWorker => {
                            let msg = format!(
                                "Spark worker RPC timed out after {}s",
                                timeout_ms / 1_000
                            );
                            terminate_and_reset_worker(&msg, Some(active_gen), true);
                            return Err(SparkError::Sdk(msg));
                        }
                    }
                }
            }
        };

        match serde_json::from_str::<SparkWorkerResponse>(&raw_res)
            .map_err(|e| SparkError::Sdk(format!("parse Spark worker response: {e}")))?
        {
            SparkWorkerResponse::Error(err) => Err(err),
            other => Ok(other),
        }
    }

    #[derive(Clone)]
    pub struct SparkEngineClient {
        handle_id: u64,
        worker_gen: u64,
    }

    impl SparkEngineClient {
        pub fn terminate_worker_sync(reason: &str) {
            terminate_and_reset_worker(reason, None, false);
        }

        pub async fn derive_identity_pubkey_hex(
            mnemonic: &str,
            network: SparkNetwork,
        ) -> SparkResult<String> {
            match call_worker(
                None,
                SparkWorkerRequest::DeriveIdentityPubkey {
                    mnemonic: SecretRpcString::from(mnemonic.to_string()),
                    network,
                },
            )
            .await?
            {
                SparkWorkerResponse::String(s) => Ok(s),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn connect(
            init: SparkInitConfig,
            storage_key: String,
            in_memory_storage: bool,
            listener: Option<SparkEventCallback>,
        ) -> SparkResult<(Self, Option<String>)> {
            let handle_id = NEXT_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
            let worker_gen = ensure_worker()?;
            let emit_events = listener.is_some();
            if let Some(cb) = listener {
                SPARK_WORKER.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut()
                        && st.worker_gen == worker_gen
                    {
                        st.listeners.insert(handle_id, cb);
                    }
                });
            }

            let config = SparkConnectRpc {
                mnemonic: init.mnemonic.to_string(),
                api_key: init.api_key.map(|k| k.to_string()),
                network: init.network,
                lnurl_domain: init.lnurl_domain,
                private_enabled_default: init.private_enabled_default,
                max_deposit_claim_fee: init.max_deposit_claim_fee,
                real_time_sync_enabled: init.real_time_sync_enabled,
                storage_key,
                in_memory_storage,
            };

            let res = call_worker(
                Some(worker_gen),
                SparkWorkerRequest::Connect {
                    handle_id,
                    config,
                    emit_events,
                },
            )
            .await;

            if let Err(err) = res {
                SPARK_WORKER.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut()
                        && st.worker_gen == worker_gen
                    {
                        st.listeners.remove(&handle_id);
                    }
                });
                return Err(err);
            }

            Ok((
                Self {
                    handle_id,
                    worker_gen,
                },
                emit_events.then(|| format!("worker_listener_{handle_id}")),
            ))
        }

        pub async fn disconnect(&self, _listener_id: Option<&str>) -> SparkResult<()> {
            let same_worker = SPARK_WORKER.with(|c| {
                let mut slot = c.borrow_mut();
                if let Some(st) = slot.as_mut()
                    && st.worker_gen == self.worker_gen
                {
                    st.listeners.remove(&self.handle_id);
                    return true;
                }
                false
            });
            if !same_worker {
                return Ok(());
            }
            let _ = call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::Disconnect {
                    handle_id: self.handle_id,
                },
            )
            .await;
            Ok(())
        }

        pub async fn sync_wallet(&self) -> SparkResult<()> {
            call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::SyncWallet {
                    handle_id: self.handle_id,
                },
            )
            .await?;
            Ok(())
        }

        pub async fn snapshot(&self, ensure_synced: bool) -> SparkResult<SparkWalletSnapshot> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::Snapshot {
                    handle_id: self.handle_id,
                    ensure_synced,
                },
            )
            .await?
            {
                SparkWorkerResponse::Snapshot(snap) => Ok(*snap),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn list_payments_page(
            &self,
            query: SparkPaymentsPageQuery,
        ) -> SparkResult<SparkPaymentsPage> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::ListPaymentsPage {
                    handle_id: self.handle_id,
                    query,
                },
            )
            .await?
            {
                SparkWorkerResponse::PaymentsPage(page) => Ok(page),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn pay_bolt11_verified(
            &self,
            bolt11: &str,
            amount_sats_override: Option<u64>,
            idempotency_key: Option<String>,
            timeout_secs: Option<u32>,
        ) -> SparkPayOutcome {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::PayBolt11Verified {
                    handle_id: self.handle_id,
                    bolt11: bolt11.to_string(),
                    amount_sats_override,
                    idempotency_key,
                    timeout_secs,
                },
            )
            .await
            {
                Ok(SparkWorkerResponse::PayOutcome(out)) => out,
                Ok(other) => SparkPayOutcome::Ambiguous {
                    payment_id: None,
                    reason: format!("Unexpected Spark worker response: {other:?}"),
                },
                Err(e) => SparkPayOutcome::Ambiguous {
                    payment_id: None,
                    reason: format!("Spark worker communication error: {e}"),
                },
            }
        }

        pub async fn parse_input(&self, raw: &str) -> SparkResult<SparkParsedInput> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::ParseInput {
                    handle_id: self.handle_id,
                    raw: raw.to_string(),
                },
            )
            .await?
            {
                SparkWorkerResponse::ParsedInput(p) => Ok(p),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn preview_send(
            &self,
            input: &str,
            amount_sats: Option<u64>,
            comment: Option<String>,
            fees_included: bool,
        ) -> SparkResult<SparkSendPreview> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::PreviewSend {
                    handle_id: self.handle_id,
                    input: input.to_string(),
                    amount_sats,
                    comment,
                    fees_included,
                },
            )
            .await?
            {
                SparkWorkerResponse::SendPreview(pv) => Ok(pv),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        #[allow(clippy::too_many_arguments)]
        pub async fn execute_send(
            &self,
            input: &str,
            amount_sats: Option<u64>,
            comment: Option<String>,
            speed: SparkOnchainSpeed,
            fees_included: bool,
            quote_id: Option<String>,
            idempotency_key: Option<String>,
        ) -> SparkResult<SparkPaymentRow> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::ExecuteSend {
                    handle_id: self.handle_id,
                    input: input.to_string(),
                    amount_sats,
                    comment,
                    speed,
                    fees_included,
                    quote_id,
                    idempotency_key,
                },
            )
            .await?
            {
                SparkWorkerResponse::PaymentRow(row) => Ok(*row),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn get_payment(&self, payment_id: &str) -> SparkResult<Option<SparkPaymentRow>> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::GetPayment {
                    handle_id: self.handle_id,
                    payment_id: payment_id.to_string(),
                },
            )
            .await?
            {
                SparkWorkerResponse::OptPaymentRow(opt) => Ok(opt.map(|b| *b)),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn claim_lnurl_withdraw(
            &self,
            lnurl_input: &str,
            amount_sats: u64,
        ) -> SparkResult<Option<SparkPaymentRow>> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::ClaimLnurlWithdraw {
                    handle_id: self.handle_id,
                    lnurl_input: lnurl_input.to_string(),
                    amount_sats,
                },
            )
            .await?
            {
                SparkWorkerResponse::OptPaymentRow(opt) => Ok(opt.map(|b| *b)),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn create_bolt11_invoice(
            &self,
            amount_sats: Option<u64>,
            description: Option<String>,
            expiry_secs: Option<u32>,
        ) -> SparkResult<String> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::CreateBolt11Invoice {
                    handle_id: self.handle_id,
                    amount_sats,
                    description,
                    expiry_secs,
                },
            )
            .await?
            {
                SparkWorkerResponse::String(s) => Ok(s),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn create_spark_invoice(
            &self,
            amount_sats: Option<u64>,
            description: Option<String>,
            expiry_time: Option<u64>,
        ) -> SparkResult<String> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::CreateSparkInvoice {
                    handle_id: self.handle_id,
                    amount_sats,
                    description,
                    expiry_time,
                },
            )
            .await?
            {
                SparkWorkerResponse::String(s) => Ok(s),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn get_spark_address(&self) -> SparkResult<String> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::GetSparkAddress {
                    handle_id: self.handle_id,
                },
            )
            .await?
            {
                SparkWorkerResponse::String(s) => Ok(s),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn check_lightning_address_available(&self, username: &str) -> SparkResult<bool> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::CheckLightningAddressAvailable {
                    handle_id: self.handle_id,
                    username: username.to_string(),
                },
            )
            .await?
            {
                SparkWorkerResponse::Bool(b) => Ok(b),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn register_lightning_address(
            &self,
            username: &str,
            description: Option<String>,
        ) -> SparkResult<SparkLightningAddress> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::RegisterLightningAddress {
                    handle_id: self.handle_id,
                    username: username.to_string(),
                    description,
                },
            )
            .await?
            {
                SparkWorkerResponse::LightningAddress(a) => Ok(a),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn delete_lightning_address(&self) -> SparkResult<()> {
            call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::DeleteLightningAddress {
                    handle_id: self.handle_id,
                },
            )
            .await?;
            Ok(())
        }

        pub async fn authorize_lightning_address_transfer(
            &self,
            transferee_pubkey: &str,
        ) -> SparkResult<SparkTransferAuth> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::AuthorizeLightningAddressTransfer {
                    handle_id: self.handle_id,
                    transferee_pubkey: transferee_pubkey.to_string(),
                },
            )
            .await?
            {
                SparkWorkerResponse::TransferAuth(a) => Ok(a),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn claim_lightning_address_transfer(
            &self,
            authorization: SparkTransferAuth,
            description: Option<String>,
        ) -> SparkResult<SparkLightningAddress> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::ClaimLightningAddressTransfer {
                    handle_id: self.handle_id,
                    authorization,
                    description,
                },
            )
            .await?
            {
                SparkWorkerResponse::LightningAddress(a) => Ok(a),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn get_bitcoin_deposit_address(&self, new_address: bool) -> SparkResult<String> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::GetBitcoinDepositAddress {
                    handle_id: self.handle_id,
                    new_address,
                },
            )
            .await?
            {
                SparkWorkerResponse::String(s) => Ok(s),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn fetch_claim_deposit_quote(
            &self,
            txid: &str,
            vout: u32,
        ) -> SparkResult<SparkClaimDepositQuote> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::FetchClaimDepositQuote {
                    handle_id: self.handle_id,
                    txid: txid.to_string(),
                    vout,
                },
            )
            .await?
            {
                SparkWorkerResponse::ClaimDepositQuote(q) => Ok(q),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn claim_deposit(
            &self,
            txid: &str,
            vout: u32,
            max_fee: SparkDepositMaxFee,
        ) -> SparkResult<String> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::ClaimDeposit {
                    handle_id: self.handle_id,
                    txid: txid.to_string(),
                    vout,
                    max_fee,
                },
            )
            .await?
            {
                SparkWorkerResponse::String(s) => Ok(s),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn refund_deposit(
            &self,
            txid: &str,
            vout: u32,
            destination_address: &str,
            fee_sat_per_vbyte: u64,
        ) -> SparkResult<String> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::RefundDeposit {
                    handle_id: self.handle_id,
                    txid: txid.to_string(),
                    vout,
                    destination_address: destination_address.to_string(),
                    fee_sat_per_vbyte,
                },
            )
            .await?
            {
                SparkWorkerResponse::String(s) => Ok(s),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn quote_full_drain_withdraw(
            &self,
            destination_address: &str,
            speed: SparkOnchainSpeed,
        ) -> SparkResult<SparkWithdrawQuote> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::QuoteFullDrainWithdraw {
                    handle_id: self.handle_id,
                    destination_address: destination_address.to_string(),
                    speed,
                },
            )
            .await?
            {
                SparkWorkerResponse::WithdrawQuote(q) => Ok(q),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn execute_quoted_withdraw(
            &self,
            confirmed: &SparkWithdrawQuote,
        ) -> SparkResult<SparkWithdrawOutcome> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::ExecuteQuotedWithdraw {
                    handle_id: self.handle_id,
                    confirmed: confirmed.clone(),
                },
            )
            .await?
            {
                SparkWorkerResponse::WithdrawOutcome(o) => Ok(o),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn optimize_leaves(&self) -> SparkResult<u32> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::OptimizeLeaves {
                    handle_id: self.handle_id,
                },
            )
            .await?
            {
                SparkWorkerResponse::U32(r) => Ok(r),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn set_private_mode(&self, enabled: bool) -> SparkResult<()> {
            call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::SetPrivateMode {
                    handle_id: self.handle_id,
                    enabled,
                },
            )
            .await?;
            Ok(())
        }

        pub async fn export_unilateral_exit_state(&self) -> SparkResult<SparkExitStateExport> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::ExportUnilateralExitState {
                    handle_id: self.handle_id,
                },
            )
            .await?
            {
                SparkWorkerResponse::ExitStateExport(exp) => Ok(exp),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn import_unilateral_exit_state(
            &self,
            exit_state: &str,
        ) -> SparkResult<SparkExitStateImportResult> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::ImportUnilateralExitState {
                    handle_id: self.handle_id,
                    exit_state: exit_state.to_string(),
                },
            )
            .await?
            {
                SparkWorkerResponse::ExitStateImport(res) => Ok(res),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn prepare_recover_funds(
            &self,
            destination: &str,
            fee_rate_sat_per_vbyte: u64,
            selection: SparkRecoverySelection,
        ) -> SparkResult<SparkPrepareRecoverFundsResult> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::PrepareRecoverFunds {
                    handle_id: self.handle_id,
                    destination: destination.to_string(),
                    fee_rate_sat_per_vbyte,
                    selection,
                },
            )
            .await?
            {
                SparkWorkerResponse::PrepareRecoverFunds(res) => Ok(*res),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn recover_funds(
            &self,
            prepared_json: &str,
            cooperative_only: bool,
        ) -> SparkResult<SparkRecoverFundsResult> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::RecoverFunds {
                    handle_id: self.handle_id,
                    prepared_json: prepared_json.to_string(),
                    cooperative_only,
                },
            )
            .await?
            {
                SparkWorkerResponse::RecoverFunds(res) => Ok(*res),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }

        pub async fn check_recover_funds(
            &self,
            recovery_json: &str,
        ) -> SparkResult<SparkCheckRecoverFundsResult> {
            match call_worker(
                Some(self.worker_gen),
                SparkWorkerRequest::CheckRecoverFunds {
                    handle_id: self.handle_id,
                    recovery_json: recovery_json.to_string(),
                },
            )
            .await?
            {
                SparkWorkerResponse::CheckRecoverFunds(res) => Ok(*res),
                other => Err(SparkError::Sdk(format!("unexpected worker response: {other:?}"))),
            }
        }
    }
}

#[cfg(all(not(feature = "spark_native"), not(target_arch = "wasm32")))]
mod imp {
    use nostrblue_spark::{
        SparkCheckRecoverFundsResult, SparkClaimDepositQuote, SparkDepositMaxFee, SparkError,
        SparkExitStateExport, SparkExitStateImportResult, SparkInitConfig, SparkLightningAddress,
        SparkNetwork, SparkOnchainSpeed, SparkParsedInput, SparkPayOutcome, SparkPaymentRow,
        SparkPaymentsPage, SparkPaymentsPageQuery, SparkPrepareRecoverFundsResult,
        SparkRecoverFundsResult, SparkRecoverySelection, SparkResult, SparkSendPreview,
        SparkTransferAuth, SparkWalletSnapshot, SparkWithdrawOutcome, SparkWithdrawQuote,
    };

    use super::SparkEventCallback;

    fn unsupported() -> SparkError {
        SparkError::Sdk(
            "Spark engine requires feature `spark_native` or wasm32 browser worker".into(),
        )
    }

    #[derive(Clone)]
    pub struct SparkEngineClient;

    impl SparkEngineClient {
        pub fn terminate_worker_sync(_reason: &str) {}

        pub async fn derive_identity_pubkey_hex(
            _mnemonic: &str,
            _network: SparkNetwork,
        ) -> SparkResult<String> {
            Err(unsupported())
        }

        pub async fn connect(
            _init: SparkInitConfig,
            _storage_key: String,
            _in_memory_storage: bool,
            _listener: Option<SparkEventCallback>,
        ) -> SparkResult<(Self, Option<String>)> {
            Err(unsupported())
        }

        pub async fn disconnect(&self, _listener_id: Option<&str>) -> SparkResult<()> {
            Ok(())
        }

        pub async fn sync_wallet(&self) -> SparkResult<()> {
            Err(unsupported())
        }

        pub async fn snapshot(&self, _ensure_synced: bool) -> SparkResult<SparkWalletSnapshot> {
            Err(unsupported())
        }

        pub async fn list_payments_page(
            &self,
            _query: SparkPaymentsPageQuery,
        ) -> SparkResult<SparkPaymentsPage> {
            Err(unsupported())
        }

        pub async fn pay_bolt11_verified(
            &self,
            _bolt11: &str,
            _amount_sats_override: Option<u64>,
            _idempotency_key: Option<String>,
            _timeout_secs: Option<u32>,
        ) -> SparkPayOutcome {
            SparkPayOutcome::Failed {
                before_send: true,
                reason: unsupported().to_string(),
            }
        }

        pub async fn parse_input(&self, _raw: &str) -> SparkResult<SparkParsedInput> {
            Err(unsupported())
        }

        pub async fn preview_send(
            &self,
            _input: &str,
            _amount_sats: Option<u64>,
            _comment: Option<String>,
            _fees_included: bool,
        ) -> SparkResult<SparkSendPreview> {
            Err(unsupported())
        }

        #[allow(clippy::too_many_arguments)]
        pub async fn execute_send(
            &self,
            _input: &str,
            _amount_sats: Option<u64>,
            _comment: Option<String>,
            _speed: SparkOnchainSpeed,
            _fees_included: bool,
            _quote_id: Option<String>,
            _idempotency_key: Option<String>,
        ) -> SparkResult<SparkPaymentRow> {
            Err(unsupported())
        }

        pub async fn get_payment(&self, _payment_id: &str) -> SparkResult<Option<SparkPaymentRow>> {
            Err(unsupported())
        }

        pub async fn claim_lnurl_withdraw(
            &self,
            _lnurl_input: &str,
            _amount_sats: u64,
        ) -> SparkResult<Option<SparkPaymentRow>> {
            Err(unsupported())
        }

        pub async fn create_bolt11_invoice(
            &self,
            _amount_sats: Option<u64>,
            _description: Option<String>,
            _expiry_secs: Option<u32>,
        ) -> SparkResult<String> {
            Err(unsupported())
        }

        pub async fn create_spark_invoice(
            &self,
            _amount_sats: Option<u64>,
            _description: Option<String>,
            _expiry_time: Option<u64>,
        ) -> SparkResult<String> {
            Err(unsupported())
        }

        pub async fn get_spark_address(&self) -> SparkResult<String> {
            Err(unsupported())
        }

        pub async fn check_lightning_address_available(&self, _username: &str) -> SparkResult<bool> {
            Err(unsupported())
        }

        pub async fn register_lightning_address(
            &self,
            _username: &str,
            _description: Option<String>,
        ) -> SparkResult<SparkLightningAddress> {
            Err(unsupported())
        }

        pub async fn delete_lightning_address(&self) -> SparkResult<()> {
            Err(unsupported())
        }

        pub async fn authorize_lightning_address_transfer(
            &self,
            _transferee_pubkey: &str,
        ) -> SparkResult<SparkTransferAuth> {
            Err(unsupported())
        }

        pub async fn claim_lightning_address_transfer(
            &self,
            _authorization: SparkTransferAuth,
            _description: Option<String>,
        ) -> SparkResult<SparkLightningAddress> {
            Err(unsupported())
        }

        pub async fn get_bitcoin_deposit_address(&self, _new_address: bool) -> SparkResult<String> {
            Err(unsupported())
        }

        pub async fn fetch_claim_deposit_quote(
            &self,
            _txid: &str,
            _vout: u32,
        ) -> SparkResult<SparkClaimDepositQuote> {
            Err(unsupported())
        }

        pub async fn claim_deposit(
            &self,
            _txid: &str,
            _vout: u32,
            _max_fee: SparkDepositMaxFee,
        ) -> SparkResult<String> {
            Err(unsupported())
        }

        pub async fn refund_deposit(
            &self,
            _txid: &str,
            _vout: u32,
            _destination_address: &str,
            _fee_sat_per_vbyte: u64,
        ) -> SparkResult<String> {
            Err(unsupported())
        }

        pub async fn quote_full_drain_withdraw(
            &self,
            _destination_address: &str,
            _speed: SparkOnchainSpeed,
        ) -> SparkResult<SparkWithdrawQuote> {
            Err(unsupported())
        }

        pub async fn execute_quoted_withdraw(
            &self,
            _confirmed: &SparkWithdrawQuote,
        ) -> SparkResult<SparkWithdrawOutcome> {
            Err(unsupported())
        }

        pub async fn optimize_leaves(&self) -> SparkResult<u32> {
            Err(unsupported())
        }

        pub async fn set_private_mode(&self, _enabled: bool) -> SparkResult<()> {
            Err(unsupported())
        }

        pub async fn export_unilateral_exit_state(&self) -> SparkResult<SparkExitStateExport> {
            Err(unsupported())
        }

        pub async fn import_unilateral_exit_state(
            &self,
            _exit_state: &str,
        ) -> SparkResult<SparkExitStateImportResult> {
            Err(unsupported())
        }

        pub async fn prepare_recover_funds(
            &self,
            _destination: &str,
            _fee_rate_sat_per_vbyte: u64,
            _selection: SparkRecoverySelection,
        ) -> SparkResult<SparkPrepareRecoverFundsResult> {
            Err(unsupported())
        }

        pub async fn recover_funds(
            &self,
            _prepared_json: &str,
            _cooperative_only: bool,
        ) -> SparkResult<SparkRecoverFundsResult> {
            Err(unsupported())
        }

        pub async fn check_recover_funds(
            &self,
            _recovery_json: &str,
        ) -> SparkResult<SparkCheckRecoverFundsResult> {
            Err(unsupported())
        }
    }
}

pub use imp::SparkEngineClient;

#[cfg(test)]
mod tests {
    use super::{
        SPARK_WORKER_EVENT_TYPE, SPARK_WORKER_FIELD_PAYLOAD, SPARK_WORKER_RESPONSE_TYPE,
    };

    /// Contract test ensuring `src/js/spark-worker.js` and `engine_client.rs`
    /// never drift on worker IPC envelope keys or IndexedDB schema names.
    #[test]
    fn spark_worker_ipc_contract_matches_js_worker() {
        let js_src = include_str!("../../../../../src/js/spark-worker.js");
        assert!(
            js_src.contains(SPARK_WORKER_FIELD_PAYLOAD),
            "JS worker missing payload field {SPARK_WORKER_FIELD_PAYLOAD}"
        );
        assert!(
            js_src.contains(&format!("'{SPARK_WORKER_EVENT_TYPE}'"))
                || js_src.contains(&format!("\"{SPARK_WORKER_EVENT_TYPE}\"")),
            "JS worker missing event type {SPARK_WORKER_EVENT_TYPE}"
        );
        assert!(
            js_src.contains(&format!("'{SPARK_WORKER_RESPONSE_TYPE}'"))
                || js_src.contains(&format!("\"{SPARK_WORKER_RESPONSE_TYPE}\"")),
            "JS worker missing response type {SPARK_WORKER_RESPONSE_TYPE}"
        );
        assert!(
            js_src.contains("nostrblue_spark_v1") && js_src.contains("'vault'"),
            "JS worker IndexedDB schema must match PlatformSparkBlobStore (nostrblue_spark_v1 / vault)"
        );
    }

    /// `W1-P1-08`: payment RPCs are classified as both payment and mutating, read-only RPCs
    /// remain unblocked, and worker timeouts never hard-terminate the shared worker when a
    /// payment timed out or unrelated requests remain in flight.
    #[test]
    fn spark_worker_rpc_classification_and_timeout_policy_protect_inflight_payments() {
        use super::{
            decide_worker_timeout_action, is_mutating_worker_rpc, is_payment_worker_rpc,
            WorkerTimeoutAction,
        };
        use nostrblue_spark::{SparkOnchainSpeed, SparkWorkerRequest};

        let pay_req = SparkWorkerRequest::PayBolt11Verified {
            handle_id: 1,
            bolt11: "lnbc100n1test".into(),
            amount_sats_override: None,
            idempotency_key: Some("idem-1".into()),
            timeout_secs: Some(30),
        };
        assert!(is_payment_worker_rpc(&pay_req));
        assert!(is_mutating_worker_rpc(&pay_req));

        let send_req = SparkWorkerRequest::ExecuteSend {
            handle_id: 1,
            input: "sp1test".into(),
            amount_sats: Some(1_000),
            comment: None,
            speed: SparkOnchainSpeed::Medium,
            fees_included: false,
            quote_id: None,
            idempotency_key: None,
        };
        assert!(is_payment_worker_rpc(&send_req));
        assert!(is_mutating_worker_rpc(&send_req));

        let sync_req = SparkWorkerRequest::SyncWallet { handle_id: 1 };
        assert!(!is_payment_worker_rpc(&sync_req));
        assert!(is_mutating_worker_rpc(&sync_req));

        let synced_snap = SparkWorkerRequest::Snapshot {
            handle_id: 1,
            ensure_synced: true,
        };
        assert!(!is_payment_worker_rpc(&synced_snap));
        assert!(is_mutating_worker_rpc(&synced_snap));

        let readonly_snap = SparkWorkerRequest::Snapshot {
            handle_id: 1,
            ensure_synced: false,
        };
        assert!(!is_payment_worker_rpc(&readonly_snap));
        assert!(!is_mutating_worker_rpc(&readonly_snap));

        let lookup_req = SparkWorkerRequest::GetPayment {
            handle_id: 1,
            payment_id: "pay-1".into(),
        };
        assert!(!is_payment_worker_rpc(&lookup_req));
        assert!(!is_mutating_worker_rpc(&lookup_req));

        // Timed-out payment RPC MUST remain ambiguous and NEVER terminate the worker.
        assert_eq!(
            decide_worker_timeout_action(true, 0, 0),
            WorkerTimeoutAction::KeepWorkerAliveAmbiguous
        );
        assert_eq!(
            decide_worker_timeout_action(true, 2, 1),
            WorkerTimeoutAction::KeepWorkerAliveAmbiguous
        );

        // Non-payment RPC timing out while ANY other request is in flight MUST keep worker alive.
        assert_eq!(
            decide_worker_timeout_action(false, 1, 0),
            WorkerTimeoutAction::KeepWorkerAlive
        );
        assert_eq!(
            decide_worker_timeout_action(false, 1, 1),
            WorkerTimeoutAction::KeepWorkerAlive
        );

        // Only an idle non-payment timeout with zero remaining in-flight RPCs may recycle the worker.
        assert_eq!(
            decide_worker_timeout_action(false, 0, 0),
            WorkerTimeoutAction::TerminateAndResetWorker
        );
    }
}
