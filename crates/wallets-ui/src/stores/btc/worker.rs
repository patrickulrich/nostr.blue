//! Platform-dispatched Dual Bitcoin L1 engine client & JSON RPC wire types:
//! - Desktop & FOSS Android (`feature = "btc_native"`): dispatches in-process to `super::native`.
//! - Web WASM (`target_arch = "wasm32"`, `not(feature = "btc_native")`): lazily spawns
//!   `/btc-worker.js` ONLY on first call, keeping `nostrblue-btc` out of `main.wasm` and
//!   running HD discovery, PSBT verification, Silent Payments, and Esplora REST off-thread.
//! - Host non-native test builds (`--no-default-features --features web` on Linux):
//!   cleanly returns an error if invoked outside a browser worker.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

/// Wire mirror of `nostrblue_btc::WalletMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireWalletMode {
    FundingKeySegwit,
    NipBcTaproot,
}

/// Wire mirror of `nostrblue_btc::Bip84Chain`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireBip84Chain {
    External,
    Change,
}

/// Wire mirror of `nostrblue_btc::UtxoDerivation`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireUtxoDerivation {
    Bip84 { chain: WireBip84Chain, index: u32 },
    NipBcTaproot,
}

/// Wire mirror of `nostrblue_btc::BtcUtxo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireBtcUtxo {
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
    pub script_pubkey_hex: String,
    pub address: String,
    pub confirmed: bool,
    pub block_height: Option<u64>,
    pub derivation: WireUtxoDerivation,
    #[serde(default)]
    pub frozen: bool,
    #[serde(default)]
    pub label: Option<String>,
}

impl WireBtcUtxo {
    pub fn outpoint_key(&self) -> String {
        format!("{}:{}", self.txid.to_ascii_lowercase(), self.vout)
    }
}

/// Wire mirror of `nostrblue_btc::SendRecipient`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireSendRecipient {
    pub address: String,
    pub amount_sats: u64,
}

/// Wire mirror of `nostrblue_btc::PlannedOutput`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WirePlannedOutput {
    pub original_target: String,
    pub resolved_address: String,
    pub script_pubkey_hex: String,
    pub amount_sats: u64,
    pub is_silent_payment: bool,
}

/// Wire mirror of `nostrblue_btc::SendPlanPreview`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireSendPlanPreview {
    pub wallet_mode: WireWalletMode,
    pub selected_inputs: Vec<WireBtcUtxo>,
    pub resolved_outputs: Vec<WirePlannedOutput>,
    pub total_input_sats: u64,
    pub recipient_total_sats: u64,
    pub change_sats: u64,
    pub change_address: Option<String>,
    pub change_index: Option<u32>,
    pub fee_sats: u64,
    pub vbytes: usize,
    pub effective_fee_rate: f64,
    pub absorbed_dust_sats: u64,
    pub is_rbf_enabled: bool,
    pub uses_silent_payment: bool,
    pub unsigned_psbt_base64: String,
}

/// Wire mirror of `nostrblue_btc::SignedBtcTx`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireSignedBtcTx {
    pub txid: String,
    pub raw_hex: String,
    pub fee_sats: u64,
    pub vbytes: usize,
    pub effective_fee_rate: f64,
    pub spent_outpoints: Vec<String>,
}

/// Wire mirror of `nostrblue_btc::BroadcastOutcome`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WireBroadcastOutcome {
    ConfirmedBroadcast { txid: String, endpoint: String },
    Ambiguous { txid: String, reason: String },
}

/// Wire mirror of `nostrblue_btc::FeeRateEstimates`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireFeeRateEstimates {
    pub slow_sat_vb: f64,
    pub normal_sat_vb: f64,
    pub fast_sat_vb: f64,
    pub minimum_sat_vb: f64,
}

/// Wire mirror of `nostrblue_btc::SpendLockEntry`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireSpendLockEntry {
    pub txid: String,
    pub outpoints: Vec<String>,
    pub locked_at_secs: u64,
    pub ambiguous: bool,
}

/// Wire mirror of `nostrblue_btc::SpendLockTable`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireSpendLockTable {
    #[serde(default)]
    pub entries: BTreeMap<String, WireSpendLockEntry>,
}

impl WireSpendLockTable {
    pub fn locked_outpoints(&self) -> HashSet<String> {
        self.entries
            .values()
            .flat_map(|e| e.outpoints.iter().cloned())
            .collect()
    }
}

/// Wire mirror of `nostrblue_btc::Bip84AddressBookState`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireBip84AddressBookState {
    pub next_receive_index: u32,
    pub next_change_index: u32,
    #[serde(default)]
    pub spent_address_indices: BTreeSet<(u32, u32)>,
    #[serde(default)]
    pub used_address_indices: BTreeSet<(u32, u32)>,
}

impl WireBip84AddressBookState {
    pub fn is_used(&self, chain: u32, index: u32) -> bool {
        self.used_address_indices.contains(&(chain, index))
            || self.spent_address_indices.contains(&(chain, index))
    }

    pub fn peek_fresh_receive_index(&self) -> u32 {
        let mut idx = self.next_receive_index;
        while self.is_used(0, idx) {
            idx = idx.saturating_add(1);
        }
        idx
    }
}

/// Wire mirror of `nostrblue_btc::BtcTxDirection`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireBtcTxDirection {
    Incoming,
    Outgoing,
    SelfTransfer,
}

/// Wire mirror of `nostrblue_btc::BtcTxHistoryEntry`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireBtcTxHistoryEntry {
    pub txid: String,
    pub wallet_mode: WireWalletMode,
    pub direction: WireBtcTxDirection,
    pub net_sats: i64,
    pub fee_sats: u64,
    pub confirmed: bool,
    pub block_height: Option<u64>,
    pub block_time: Option<u64>,
    #[serde(default)]
    pub memo: Option<String>,
}

/// Wire mirror of `nostrblue_btc::BtcVaultState`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireBtcVaultState {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub funding_address_book: WireBip84AddressBookState,
    #[serde(default)]
    pub funding_utxos: Vec<WireBtcUtxo>,
    #[serde(default)]
    pub nipbc_pubkey_hex: Option<String>,
    #[serde(default)]
    pub nipbc_address: Option<String>,
    #[serde(default)]
    pub nipbc_utxos: Vec<WireBtcUtxo>,
    #[serde(default)]
    pub spend_locks: WireSpendLockTable,
    #[serde(default)]
    pub utxo_labels: BTreeMap<String, String>,
    #[serde(default)]
    pub frozen_utxos: BTreeSet<String>,
    #[serde(default)]
    pub tx_history: Vec<WireBtcTxHistoryEntry>,
    #[serde(default)]
    pub custom_esplora_url: Option<String>,
    #[serde(default)]
    pub tip_height: u64,
    #[serde(default)]
    pub last_sync_secs: Option<u64>,
}

/// Wire mirror of `nostrblue_btc_wasm::WorkerStateSnapshot`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireWorkerStateSnapshot {
    pub funding_initialized: bool,
    pub funding_master_fingerprint: Option<String>,
    pub funding_account_xpub: Option<String>,
    pub funding_receive_address: Option<String>,
    pub funding_confirmed_sats: u64,
    pub funding_unconfirmed_sats: u64,
    pub nipbc_initialized: bool,
    pub nipbc_can_sign_locally: bool,
    pub nipbc_address: Option<String>,
    pub nipbc_confirmed_sats: u64,
    pub nipbc_unconfirmed_sats: u64,
    pub vault: WireBtcVaultState,
}

/// Wire mirror of `nostrblue_btc::OnchainZapVerification`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireOnchainZapVerification {
    pub txid: String,
    pub paid_sats: u64,
    pub meets_min_sats: bool,
    pub confirmed: bool,
    pub confirmations: u64,
    pub block_height: Option<u64>,
    pub spv_verified: bool,
}

/// Wire mirror of `nostrblue_btc::LegacyMnemonicSweepResult`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireLegacyMnemonicSweepResult {
    pub master_fingerprint: String,
    pub utxo_count: usize,
    pub total_found_sats: u64,
    pub sweepable_sats: u64,
    pub fee_sats: u64,
    pub destination_address: String,
    #[serde(default)]
    pub preview: Option<WireSendPlanPreview>,
    #[serde(default)]
    pub signed: Option<WireSignedBtcTx>,
    #[serde(default)]
    pub outcome: Option<WireBroadcastOutcome>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Wire mirror of `nostrblue_btc_wasm::BtcWorkerRequest`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum WireBtcWorkerRequest {
    InitFundingWallet {
        mnemonic: String,
        storage_key: String,
        #[serde(default)]
        custom_esplora_url: Option<String>,
    },
    InitNipbcWatchOnly {
        nostr_pubkey_hex: String,
        #[serde(default)]
        storage_key: Option<String>,
        #[serde(default)]
        custom_esplora_url: Option<String>,
    },
    InitNipbcSigning {
        nostr_secret_key_hex: String,
        #[serde(default)]
        storage_key: Option<String>,
        #[serde(default)]
        custom_esplora_url: Option<String>,
    },
    SyncWallet {
        #[serde(default)]
        wallet_mode: Option<WireWalletMode>,
        #[serde(default)]
        custom_esplora_url: Option<String>,
        #[serde(default)]
        gap_limit: Option<u32>,
    },
    GetState,
    NextReceiveAddress {
        #[serde(default)]
        allocate: bool,
    },
    PreviewSend {
        wallet_mode: WireWalletMode,
        recipients: Vec<WireSendRecipient>,
        fee_rate_sat_vb: f64,
        #[serde(default = "default_true")]
        enable_rbf: bool,
    },
    SignAndBroadcast {
        preview: Box<WireSendPlanPreview>,
        #[serde(default)]
        custom_esplora_url: Option<String>,
        #[serde(default)]
        max_fee_sats: Option<u64>,
        #[serde(default)]
        max_fee_rate_sat_vb: Option<f64>,
        #[serde(default)]
        replaces_txid: Option<String>,
    },
    BuildUnsignedPsbt {
        wallet_mode: WireWalletMode,
        recipients: Vec<WireSendRecipient>,
        fee_rate_sat_vb: f64,
        #[serde(default = "default_true")]
        enable_rbf: bool,
    },
    FinalizeAndBroadcastPsbt {
        psbt_input: String,
        #[serde(default)]
        sign_locally: bool,
        #[serde(default)]
        expected_unsigned_psbt: Option<String>,
        #[serde(default)]
        replaces_txid: Option<String>,
        #[serde(default)]
        custom_esplora_url: Option<String>,
        #[serde(default)]
        max_fee_sats: Option<u64>,
        #[serde(default)]
        max_fee_rate_sat_vb: Option<f64>,
    },
    PreviewSweepNipbcToFunding {
        fee_rate_sat_vb: f64,
    },
    ExecuteSweepNipbcToFunding {
        preview: Box<WireSendPlanPreview>,
        #[serde(default)]
        custom_esplora_url: Option<String>,
        #[serde(default)]
        max_fee_sats: Option<u64>,
        #[serde(default)]
        max_fee_rate_sat_vb: Option<f64>,
    },
    BumpFeeRbf {
        original_tx_hex: String,
        original_inputs: Vec<WireBtcUtxo>,
        wallet_mode: WireWalletMode,
        new_fee_rate_sat_vb: f64,
        #[serde(default)]
        change_output_index: Option<usize>,
        #[serde(default)]
        change_index: Option<u32>,
        #[serde(default)]
        uses_silent_payment: bool,
        #[serde(default)]
        sign_and_broadcast: bool,
        #[serde(default)]
        custom_esplora_url: Option<String>,
    },
    ReleaseSpendLock {
        txid: String,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        custom_esplora_url: Option<String>,
    },
    ScanAndSweepLegacyMnemonic {
        mnemonic: String,
        fee_rate_sat_vb: f64,
        #[serde(default)]
        execute: bool,
        #[serde(default)]
        gap_limit: Option<u32>,
        #[serde(default)]
        custom_esplora_url: Option<String>,
        #[serde(default)]
        max_fee_sats: Option<u64>,
    },
    SetUtxoFrozen {
        outpoint: String,
        frozen: bool,
    },
    SetUtxoLabel {
        outpoint: String,
        label: Option<String>,
    },
    VerifyOnchainZapTx {
        txid: String,
        recipient_pubkey_hex: String,
        min_sats: u64,
        #[serde(default)]
        custom_esplora_url: Option<String>,
    },
    WipeVault {
        #[serde(default)]
        storage_key: Option<String>,
        #[serde(default)]
        storage_prefix: Option<String>,
    },
}

fn default_true() -> bool {
    true
}

/// Wire mirror of `nostrblue_btc_wasm::BtcWorkerResponse`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireBtcWorkerResponse {
    State {
        snapshot: Box<WireWorkerStateSnapshot>,
        #[serde(default)]
        fee_estimates: Option<WireFeeRateEstimates>,
    },
    Address {
        address: String,
        index: u32,
        reuse_warning: Option<String>,
        snapshot: Box<WireWorkerStateSnapshot>,
    },
    Preview {
        preview: Box<WireSendPlanPreview>,
    },
    BroadcastResult {
        signed: WireSignedBtcTx,
        outcome: WireBroadcastOutcome,
        snapshot: Box<WireWorkerStateSnapshot>,
    },
    ZapVerification {
        verification: WireOnchainZapVerification,
    },
    LegacySweepResult {
        result: Box<WireLegacyMnemonicSweepResult>,
        snapshot: Box<WireWorkerStateSnapshot>,
    },
    Wiped,
}

#[cfg_attr(
    not(all(not(feature = "btc_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
const BTC_WORKER_TIMEOUT_SECS: u64 = 90;

#[cfg_attr(
    not(all(not(feature = "btc_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
const BTC_WORKER_SYNC_TIMEOUT_SECS: u64 = 180;

#[cfg_attr(
    not(all(not(feature = "btc_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
fn worker_timeout_secs(req: &WireBtcWorkerRequest) -> u64 {
    match req {
        WireBtcWorkerRequest::SyncWallet { .. }
        | WireBtcWorkerRequest::ScanAndSweepLegacyMnemonic { .. } => BTC_WORKER_SYNC_TIMEOUT_SECS,
        _ => BTC_WORKER_TIMEOUT_SECS,
    }
}

#[cfg_attr(
    not(all(not(feature = "btc_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
fn is_non_fatal_timeout_request(req: &WireBtcWorkerRequest) -> bool {
    matches!(
        req,
        WireBtcWorkerRequest::SyncWallet { .. }
            | WireBtcWorkerRequest::VerifyOnchainZapTx { .. }
            | WireBtcWorkerRequest::ScanAndSweepLegacyMnemonic { execute: false, .. }
    )
}

/// Dispatch one BTC L1 engine call (native `nostrblue-btc` on desktop/mobile; lazy `/btc-worker.js` on Web).
pub async fn call_btc_engine(req: WireBtcWorkerRequest) -> Result<WireBtcWorkerResponse, String> {
    imp::call(req).await
}

/// Synchronously terminate any active Web Worker or clear native in-memory BTC keys/state (logout/lock).
pub fn shutdown_sync() {
    imp::shutdown_sync();
}

#[cfg(feature = "btc_native")]
mod imp {
    use super::{WireBtcWorkerRequest, WireBtcWorkerResponse};

    pub async fn call(req: WireBtcWorkerRequest) -> Result<WireBtcWorkerResponse, String> {
        crate::stores::btc::native::call(req).await
    }

    pub fn shutdown_sync() {
        crate::stores::btc::native::shutdown_sync();
    }
}

#[cfg(all(not(feature = "btc_native"), target_arch = "wasm32"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use dioxus::prelude::WritableExt;
    use futures::channel::oneshot;
    use futures::FutureExt;
    use js_sys::{Object, Reflect};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};
    use zeroize::Zeroizing;

    use super::{
        is_non_fatal_timeout_request, worker_timeout_secs, WireBtcWorkerRequest,
        WireBtcWorkerResponse,
    };
    use crate::stores::btc::signals::{BtcOnChainStoreStateStoreExt, BTC_ONCHAIN_WALLET};

    const BTC_WORKER_SCRIPT_PATH: &str = "/btc-worker.js";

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

    thread_local! {
        static WORKER: RefCell<Option<WorkerState>> = const { RefCell::new(None) };
    }

    fn terminate_and_reset_worker(
        reason: &str,
        expected_gen: Option<u64>,
        mark_wallet_error: bool,
    ) {
        let (terminated, drained): (bool, Vec<oneshot::Sender<Result<String, String>>>) =
            WORKER.with(|c| {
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
        for tx in drained {
            let _ = tx.send(Err(reason.to_string()));
        }
        if terminated && mark_wallet_error && dioxus::core::Runtime::try_current().is_some() {
            let store = BTC_ONCHAIN_WALLET.resolve();
            store.syncing().set(false);
            store.last_error().set(Some(reason.to_string()));
        }
    }

    pub fn shutdown_sync() {
        terminate_and_reset_worker("BTC L1 wallet session reset", None, false);
    }

    fn ensure_worker() -> Result<u64, String> {
        WORKER.with(|cell| {
            if let Some(st) = cell.borrow().as_ref() {
                return Ok(st.worker_gen);
            }
            let worker_gen = NEXT_WORKER_GEN.fetch_add(1, Ordering::SeqCst);
            let opts = WorkerOptions::new();
            opts.set_type(WorkerType::Module);
            let worker = Worker::new_with_options(BTC_WORKER_SCRIPT_PATH, &opts)
                .map_err(|e| format!("Failed to start {BTC_WORKER_SCRIPT_PATH}: {e:?}"))?;

            let on_message = Closure::wrap(Box::new(move |ev: MessageEvent| {
                let is_current = WORKER.with(|c| {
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
                if msg_type == "event" {
                    let owner_matches = WORKER.with(|c| {
                        c.borrow().as_ref().is_some_and(|st| {
                            st.worker_gen == worker_gen
                                && match (&st.owner_pubkey, active_owner_pubkey_hex()) {
                                    (Some(a), Some(b)) => *a == b,
                                    (None, _) => true,
                                    (Some(_), None) => false,
                                }
                        })
                    });
                    if owner_matches
                        && let Some(event_json) = Reflect::get(&data, &JsValue::from_str("eventJson"))
                            .ok()
                            .and_then(|v| v.as_string())
                    {
                        log::debug!("BTC worker event (handled via RPC snapshots): {event_json}");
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
                    let tx = WORKER.with(|c| {
                        c.borrow_mut()
                            .as_mut()
                            .filter(|st| st.worker_gen == worker_gen)
                            .and_then(|st| st.pending.remove(&req_id))
                    });
                    if let Some(tx) = tx {
                        let res = if ok {
                            Ok(result_str.unwrap_or_default())
                        } else {
                            Err(error_str.unwrap_or_else(|| "BTC worker error".into()))
                        };
                        let _ = tx.send(res);
                    }
                }
            }) as Box<dyn FnMut(MessageEvent)>);

            let on_error = Closure::wrap(Box::new(move |ev: ErrorEvent| {
                let msg = ev.message();
                terminate_and_reset_worker(
                    &format!("BTC worker crashed: {msg}"),
                    Some(worker_gen),
                    true,
                );
            }) as Box<dyn FnMut(ErrorEvent)>);

            let on_message_error = Closure::wrap(Box::new(move |_ev: MessageEvent| {
                terminate_and_reset_worker(
                    "BTC worker message deserialization error",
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
                owner_pubkey: active_owner_pubkey_hex(),
                next_id: 1,
                pending: HashMap::new(),
                _on_message: on_message,
                _on_error: on_error,
                _on_message_error: on_message_error,
            });
            Ok(worker_gen)
        })
    }

    pub async fn call(req: WireBtcWorkerRequest) -> Result<WireBtcWorkerResponse, String> {
        let active_owner = active_owner_pubkey_hex();
        let owner_mismatch = WORKER.with(|cell| {
            let slot = cell.borrow();
            let Some(st) = slot.as_ref() else {
                return false;
            };
            match (&st.owner_pubkey, &active_owner) {
                (Some(worker_owner), Some(cur)) => worker_owner != cur,
                (Some(_), None) => !matches!(req, WireBtcWorkerRequest::WipeVault { .. }),
                _ => false,
            }
        });
        if owner_mismatch {
            log::warn!("BTC L1 Web Worker owner mismatch; terminating stale worker");
            terminate_and_reset_worker("BTC worker reset after account change", None, false);
        }

        let worker_gen = ensure_worker()?;
        if let Some(cur) = active_owner {
            WORKER.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut()
                    && st.worker_gen == worker_gen
                    && st.owner_pubkey.is_none()
                {
                    st.owner_pubkey = Some(cur);
                }
            });
        }

        let timeout_secs = worker_timeout_secs(&req);
        let non_fatal_timeout = is_non_fatal_timeout_request(&req);
        let payload_json = Zeroizing::new(
            serde_json::to_string(&req)
                .map_err(|e| format!("Failed serializing BTC worker request: {e}"))?,
        );

        let (tx, rx) = oneshot::channel();
        let req_id = WORKER.with(|cell| -> Result<u64, String> {
            let mut slot = cell.borrow_mut();
            let st = slot
                .as_mut()
                .filter(|st| st.worker_gen == worker_gen)
                .ok_or_else(|| "BTC worker unavailable".to_string())?;
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1).max(1);
            st.pending.insert(id, tx);

            let msg = Object::new();
            let _ = Reflect::set(&msg, &JsValue::from_str("id"), &JsValue::from_f64(id as f64));
            let _ = Reflect::set(
                &msg,
                &JsValue::from_str("payloadJson"),
                &JsValue::from_str(payload_json.as_str()),
            );
            if let Err(e) = st.worker.post_message(&msg) {
                st.pending.remove(&id);
                return Err(format!("Failed posting message to BTC worker: {e:?}"));
            }
            Ok(id)
        })?;
        drop(payload_json);

        let timeout = crate::platform::timer::sleep(Duration::from_secs(timeout_secs));
        let raw_json = futures::select! {
            res = rx.fuse() => {
                match res {
                    Ok(inner) => inner?,
                    Err(_) => {
                        let msg = "BTC worker channel closed unexpectedly".to_string();
                        terminate_and_reset_worker(&msg, Some(worker_gen), true);
                        return Err(msg);
                    }
                }
            }
            _ = timeout.fuse() => {
                WORKER.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut()
                        && st.worker_gen == worker_gen
                    {
                        st.pending.remove(&req_id);
                    }
                });
                let msg = format!("BTC worker timed out after {timeout_secs}s");
                if non_fatal_timeout {
                    if dioxus::core::Runtime::try_current().is_some() {
                        let store = BTC_ONCHAIN_WALLET.resolve();
                        store.syncing().set(false);
                        store.last_error().set(Some(msg.clone()));
                    }
                } else {
                    terminate_and_reset_worker(&msg, Some(worker_gen), true);
                }
                return Err(msg);
            }
        };

        serde_json::from_str(&raw_json)
            .map_err(|e| format!("Failed deserializing BTC worker response: {e}"))
    }
}

#[cfg(all(not(feature = "btc_native"), not(target_arch = "wasm32")))]
mod imp {
    use super::{WireBtcWorkerRequest, WireBtcWorkerResponse};

    pub async fn call(_req: WireBtcWorkerRequest) -> Result<WireBtcWorkerResponse, String> {
        Err("Bitcoin L1 engine requires btc_native or wasm32 browser worker".to_string())
    }

    pub fn shutdown_sync() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_wire_requests_and_responses_match_btc_wasm_json_schema() {
        let req = WireBtcWorkerRequest::PreviewSend {
            wallet_mode: WireWalletMode::FundingKeySegwit,
            recipients: vec![WireSendRecipient {
                address: "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu".to_string(),
                amount_sats: 25_000,
            }],
            fee_rate_sat_vb: 8.5,
            enable_rbf: true,
        };
        let json = serde_json::to_string(&req).expect("serialize request");
        assert!(json.contains(r#""cmd":"preview_send""#));
        assert!(json.contains(r#""wallet_mode":"funding_key_segwit""#));
        let roundtrip: WireBtcWorkerRequest = serde_json::from_str(&json).expect("deserialize");
        assert!(matches!(
            roundtrip,
            WireBtcWorkerRequest::PreviewSend {
                wallet_mode: WireWalletMode::FundingKeySegwit,
                enable_rbf: true,
                ..
            }
        ));

        let resp_json = r#"{"kind":"wiped"}"#;
        let resp: WireBtcWorkerResponse = serde_json::from_str(resp_json).expect("wiped");
        assert!(matches!(resp, WireBtcWorkerResponse::Wiped));

        assert_eq!(
            worker_timeout_secs(&WireBtcWorkerRequest::SyncWallet {
                wallet_mode: None,
                custom_esplora_url: None,
                gap_limit: None,
            }),
            180
        );
        assert!(is_non_fatal_timeout_request(
            &WireBtcWorkerRequest::SyncWallet {
                wallet_mode: None,
                custom_esplora_url: None,
                gap_limit: None,
            }
        ));
        assert!(!is_non_fatal_timeout_request(&req));

        let release_req = WireBtcWorkerRequest::ReleaseSpendLock {
            txid: "aa".repeat(32),
            force: false,
            custom_esplora_url: None,
        };
        let rel_json = serde_json::to_string(&release_req).expect("serialize release");
        assert!(rel_json.contains(r#""cmd":"release_spend_lock""#));

        let legacy_req = WireBtcWorkerRequest::ScanAndSweepLegacyMnemonic {
            mnemonic: "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about".to_string(),
            fee_rate_sat_vb: 5.0,
            execute: false,
            gap_limit: Some(20),
            custom_esplora_url: None,
            max_fee_sats: None,
        };
        let leg_json = serde_json::to_string(&legacy_req).expect("serialize legacy sweep");
        assert!(leg_json.contains(r#""cmd":"scan_and_sweep_legacy_mnemonic""#));
        assert_eq!(worker_timeout_secs(&legacy_req), 180);
        assert!(is_non_fatal_timeout_request(&legacy_req));
    }
}
