//! Lazy-loaded Web Worker WASM sidecar for `nostr.blue` Dual Bitcoin L1
//! (Funding Key BIP-84 Native SegWit v0 + NIP-BC BIP-341 Taproot + BIP-352 Silent Payments).
//!
//! Runs strictly inside `/btc-worker.js` so initial Web load pays 0 KB for `nostrblue-btc`
//! and HD discovery, PSBT verification/signing, Silent Payments ECDH, and Esplora REST
//! synchronization stay completely off the main UI thread.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use bitcoin::consensus::encode as consensus_encode;
use bitcoin::Transaction;
use js_sys::{Function, Promise};
use nostrblue_btc::{
    build_rbf_bump, build_send_plan, build_sweep_plan, combine_signed_psbt_with_expected,
    decode_psbt_any, derive_nostr_taproot_script_pubkey, finalize_psbt, inspect_and_verify_psbt,
    open_nipbc_vault_preserving_metadata, scan_and_sweep_legacy_mnemonic,
    sign_and_finalize_send_plan, sign_psbt, Bip84Chain, Bip84WalletKeys, BroadcastOutcome,
    BtcError, BtcResult, BtcUtxo, BtcVaultState, EsploraClient, EsploraHttpTransport, EsploraTx,
    FeeRateEstimates, LegacyMnemonicSweepResult, NipBcSignerMode, NipBcTaprootKey,
    NipBcTaprootWatchOnly, OnchainZapVerification, PsbtVerifyPolicy, SendPlanPreview,
    SendRecipient, SignedBtcTx, TxLookupStatus, UtxoDerivation, VerifiedOutputDerivation,
    WalletMode, DEFAULT_GAP_LIMIT,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use zeroize::Zeroizing;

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

const VAULT_DOMAIN_TAG: &str = "nostrblue-btc-vault-v1";

struct HostCallbacks {
    idb_load: Function,
    idb_save: Function,
    idb_delete: Function,
    idb_delete_prefix: Function,
    esplora_fetch: Function,
}

#[derive(Default)]
struct WorkerBtcState {
    storage_key: Option<String>,
    vault_key_material: Option<Zeroizing<Vec<u8>>>,
    funding_keys: Option<Bip84WalletKeys>,
    nipbc_signer: Option<NipBcSignerMode>,
    vault: BtcVaultState,
}

thread_local! {
    static HOST: RefCell<Option<HostCallbacks>> = const { RefCell::new(None) };
    static STATE: Arc<AsyncMutex<WorkerBtcState>> = Arc::new(AsyncMutex::new(WorkerBtcState::default()));
}

fn state_cell() -> Arc<AsyncMutex<WorkerBtcState>> {
    STATE.with(Arc::clone)
}

fn now_secs() -> u64 {
    (js_sys::Date::now() / 1000.0) as u64
}

fn sanitize_key(key: &str) -> String {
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

async fn idb_load_blob(key: &str) -> BtcResult<Option<Vec<u8>>> {
    let safe = sanitize_key(key);
    let func = HOST
        .with(|c| c.borrow().as_ref().map(|h| h.idb_load.clone()))
        .ok_or_else(|| BtcError::Storage("BTC worker IDB callbacks not initialized".into()))?;
    let val = func
        .call1(&JsValue::NULL, &JsValue::from_str(&safe))
        .map_err(|e| BtcError::Storage(format!("idbLoad call failed: {e:?}")))?;
    let res = JsFuture::from(Promise::from(val))
        .await
        .map_err(|e| BtcError::Storage(format!("idbLoad rejected: {e:?}")))?;
    if res.is_null() || res.is_undefined() {
        return Ok(None);
    }
    let b64 = res
        .as_string()
        .ok_or_else(|| BtcError::Storage("BTC vault blob was not base64".into()))?;
    let bytes = BASE64_STD
        .decode(b64.as_bytes())
        .map_err(|e| BtcError::Storage(format!("invalid base64 BTC vault blob: {e}")))?;
    Ok(Some(bytes))
}

async fn idb_save_blob(key: &str, data: &[u8]) -> BtcResult<()> {
    let safe = sanitize_key(key);
    let b64 = BASE64_STD.encode(data);
    let func = HOST
        .with(|c| c.borrow().as_ref().map(|h| h.idb_save.clone()))
        .ok_or_else(|| BtcError::Storage("BTC worker IDB callbacks not initialized".into()))?;
    let val = func
        .call2(
            &JsValue::NULL,
            &JsValue::from_str(&safe),
            &JsValue::from_str(&b64),
        )
        .map_err(|e| BtcError::Storage(format!("idbSave call failed: {e:?}")))?;
    JsFuture::from(Promise::from(val))
        .await
        .map_err(|e| BtcError::Storage(format!("idbSave rejected: {e:?}")))?;
    Ok(())
}

async fn idb_delete_blob(key: &str) -> BtcResult<()> {
    let safe = sanitize_key(key);
    let func = HOST
        .with(|c| c.borrow().as_ref().map(|h| h.idb_delete.clone()))
        .ok_or_else(|| BtcError::Storage("BTC worker IDB callbacks not initialized".into()))?;
    let val = func
        .call1(&JsValue::NULL, &JsValue::from_str(&safe))
        .map_err(|e| BtcError::Storage(format!("idbDelete call failed: {e:?}")))?;
    JsFuture::from(Promise::from(val))
        .await
        .map_err(|e| BtcError::Storage(format!("idbDelete rejected: {e:?}")))?;
    Ok(())
}

async fn idb_delete_prefix(prefix: &str) -> BtcResult<()> {
    let safe = sanitize_key(prefix);
    let func = HOST
        .with(|c| c.borrow().as_ref().map(|h| h.idb_delete_prefix.clone()))
        .ok_or_else(|| BtcError::Storage("BTC worker IDB callbacks not initialized".into()))?;
    let val = func
        .call1(&JsValue::NULL, &JsValue::from_str(&safe))
        .map_err(|e| BtcError::Storage(format!("idbDeletePrefix call failed: {e:?}")))?;
    JsFuture::from(Promise::from(val))
        .await
        .map_err(|e| BtcError::Storage(format!("idbDeletePrefix rejected: {e:?}")))?;
    Ok(())
}

async fn persist_vault_if_configured(holder: &WorkerBtcState) -> BtcResult<()> {
    if let (Some(storage_key), Some(key_material)) =
        (&holder.storage_key, &holder.vault_key_material)
    {
        let sealed = holder.vault.seal(key_material.as_slice(), VAULT_DOMAIN_TAG)?;
        idb_save_blob(storage_key, &sealed).await?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct JsFetchResponse {
    ok: bool,
    status: u16,
    #[serde(default)]
    text: String,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Clone, Copy, Default)]
struct WorkerFetchTransport;

#[async_trait::async_trait(?Send)]
impl EsploraHttpTransport for WorkerFetchTransport {
    async fn get_text(&self, url: &str) -> BtcResult<String> {
        call_js_fetch("GET", url, None).await
    }

    async fn post_text(&self, url: &str, body: &str) -> BtcResult<String> {
        call_js_fetch("POST", url, Some(body)).await
    }
}

async fn call_js_fetch(method: &str, url: &str, body: Option<&str>) -> BtcResult<String> {
    let func = HOST
        .with(|c| c.borrow().as_ref().map(|h| h.esplora_fetch.clone()))
        .ok_or_else(|| BtcError::Transport("BTC worker fetch bridge not initialized".into()))?;
    let body_js = match body {
        Some(b) => JsValue::from_str(b),
        None => JsValue::NULL,
    };
    let promise_val = func
        .call3(
            &JsValue::NULL,
            &JsValue::from_str(method),
            &JsValue::from_str(url),
            &body_js,
        )
        .map_err(|e| BtcError::Transport(format!("esploraFetch call failed: {e:?}")))?;
    let resolved = JsFuture::from(Promise::from(promise_val))
        .await
        .map_err(|e| BtcError::Transport(format!("esploraFetch rejected: {e:?}")))?;
    let raw_json = resolved
        .as_string()
        .ok_or_else(|| BtcError::Transport("esploraFetch did not return JSON string".into()))?;
    let parsed: JsFetchResponse = serde_json::from_str(&raw_json)
        .map_err(|e| BtcError::Transport(format!("invalid esploraFetch envelope: {e}")))?;

    if let Some(err) = parsed.error {
        return Err(BtcError::Transport(err));
    }
    if parsed.ok {
        return Ok(parsed.text);
    }
    if method == "GET" && parsed.status == 404 {
        return Err(BtcError::NotFound(format!(
            "GET {url} returned HTTP 404: {}",
            parsed.text.trim()
        )));
    }
    if method == "POST" && parsed.status == 400 {
        return Err(BtcError::BroadcastRejected(parsed.text.trim().to_string()));
    }
    Err(BtcError::Transport(format!(
        "{method} {url} failed with HTTP {}: {}",
        parsed.status,
        parsed.text.trim()
    )))
}

/// JSON RPC commands handled by the Bitcoin L1 Web Worker sidecar.
#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum BtcWorkerRequest {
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
        wallet_mode: Option<WalletMode>,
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
        wallet_mode: WalletMode,
        recipients: Vec<SendRecipient>,
        fee_rate_sat_vb: f64,
        #[serde(default = "default_true")]
        enable_rbf: bool,
    },
    SignAndBroadcast {
        preview: Box<SendPlanPreview>,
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
        wallet_mode: WalletMode,
        recipients: Vec<SendRecipient>,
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
        preview: Box<SendPlanPreview>,
        #[serde(default)]
        custom_esplora_url: Option<String>,
        #[serde(default)]
        max_fee_sats: Option<u64>,
        #[serde(default)]
        max_fee_rate_sat_vb: Option<f64>,
    },
    BumpFeeRbf {
        original_tx_hex: String,
        original_inputs: Vec<BtcUtxo>,
        wallet_mode: WalletMode,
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

/// Snapshot returned to the UI thread after state-reading / state-mutating RPC calls.
#[derive(Serialize)]
pub struct WorkerStateSnapshot {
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
    pub vault: BtcVaultState,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BtcWorkerResponse {
    State {
        snapshot: Box<WorkerStateSnapshot>,
        #[serde(skip_serializing_if = "Option::is_none")]
        fee_estimates: Option<FeeRateEstimates>,
    },
    Address {
        address: String,
        index: u32,
        reuse_warning: Option<String>,
        snapshot: Box<WorkerStateSnapshot>,
    },
    Preview {
        preview: Box<SendPlanPreview>,
    },
    BroadcastResult {
        signed: SignedBtcTx,
        outcome: BroadcastOutcome,
        snapshot: Box<WorkerStateSnapshot>,
    },
    ZapVerification {
        verification: OnchainZapVerification,
    },
    LegacySweepResult {
        result: Box<LegacyMnemonicSweepResult>,
        snapshot: Box<WorkerStateSnapshot>,
    },
    Wiped,
}

fn build_snapshot(holder: &WorkerBtcState) -> Box<WorkerStateSnapshot> {
    let (funding_confirmed_sats, funding_unconfirmed_sats) = holder.vault.funding_balance_sats();
    let (nipbc_confirmed_sats, nipbc_unconfirmed_sats) = holder.vault.nipbc_balance_sats();
    let funding_receive_address = holder.funding_keys.as_ref().and_then(|fk| {
        let idx = holder.vault.funding_address_book.peek_fresh_receive_index();
        fk.derive_address(Bip84Chain::External, idx)
            .ok()
            .map(|d| d.address)
    });

    Box::new(WorkerStateSnapshot {
        funding_initialized: holder.funding_keys.is_some(),
        funding_master_fingerprint: holder
            .funding_keys
            .as_ref()
            .map(Bip84WalletKeys::master_fingerprint_hex),
        funding_account_xpub: holder
            .funding_keys
            .as_ref()
            .map(Bip84WalletKeys::account_xpub),
        funding_receive_address,
        funding_confirmed_sats,
        funding_unconfirmed_sats,
        nipbc_initialized: holder.nipbc_signer.is_some(),
        nipbc_can_sign_locally: holder
            .nipbc_signer
            .as_ref()
            .is_some_and(NipBcSignerMode::can_sign_locally),
        nipbc_address: holder
            .nipbc_signer
            .as_ref()
            .map(|s| s.watch_only().address().to_string())
            .or_else(|| holder.vault.nipbc_address.clone()),
        nipbc_confirmed_sats,
        nipbc_unconfirmed_sats,
        vault: holder.vault.clone(),
    })
}

fn make_policy(
    holder: &WorkerBtcState,
    max_fee_sats: Option<u64>,
    max_fee_rate_sat_vb: Option<f64>,
) -> PsbtVerifyPolicy {
    let mut policy = PsbtVerifyPolicy {
        next_change_index: holder.vault.funding_address_book.next_change_index,
        next_receive_index: holder.vault.funding_address_book.next_receive_index,
        ..PsbtVerifyPolicy::default()
    };
    if let Some(m) = max_fee_sats {
        policy.max_fee_sats = m;
    }
    if let Some(r) = max_fee_rate_sat_vb {
        policy.max_fee_rate_sat_vb = r;
    }
    policy
}

/// Register JS worker callbacks once upon module initialization.
#[wasm_bindgen]
pub fn btc_wasm_init(
    _emit_event: Function,
    idb_load: Function,
    idb_save: Function,
    idb_delete: Function,
    idb_delete_prefix: Function,
    esplora_fetch: Function,
) {
    console_error_panic_hook::set_once();
    HOST.with(|c| {
        *c.borrow_mut() = Some(HostCallbacks {
            idb_load,
            idb_save,
            idb_delete,
            idb_delete_prefix,
            esplora_fetch,
        });
    });
}

/// Dispatch a single JSON-encoded [`BtcWorkerRequest`] and return a JSON-encoded [`BtcWorkerResponse`].
#[wasm_bindgen]
pub async fn btc_wasm_call(request_json: String) -> Result<String, JsValue> {
    let req: BtcWorkerRequest = serde_json::from_str(&request_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid BTC worker request: {e}")))?;

    let resp = dispatch_request(req)
        .await
        .map_err(|e| JsValue::from_str(&e.to_string()))?;

    serde_json::to_string(&resp)
        .map_err(|e| JsValue::from_str(&format!("Failed serializing BTC worker response: {e}")))
}

#[allow(clippy::too_many_arguments)]
async fn sign_and_broadcast_preview_locked(
    guard: &mut WorkerBtcState,
    preview: &SendPlanPreview,
    custom_esplora_url: Option<String>,
    max_fee_sats: Option<u64>,
    max_fee_rate_sat_vb: Option<f64>,
    replaces_txid: Option<&str>,
    is_self: bool,
) -> BtcResult<BtcWorkerResponse> {
    let policy = make_policy(guard, max_fee_sats, max_fee_rate_sat_vb);
    let signed = sign_and_finalize_send_plan(
        preview,
        guard.funding_keys.as_ref(),
        guard
            .nipbc_signer
            .as_ref()
            .and_then(NipBcSignerMode::as_local_key),
        &policy,
    )?;

    let norm_replaced = replaces_txid
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let prev_replaced_lock = norm_replaced
        .as_deref()
        .and_then(|old| guard.vault.spend_locks.entries.get(old).cloned());

    // Write-ahead spend lock BEFORE network broadcast!
    let now = now_secs();
    if let Some(ref old_txid) = norm_replaced {
        guard.vault.spend_locks.replace_tx_lock(
            old_txid,
            &signed.txid,
            signed.spent_outpoints.clone(),
            now,
        )?;
    } else {
        guard
            .vault
            .spend_locks
            .lock_outpoints(&signed.txid, signed.spent_outpoints.clone(), now)?;
    }
    if let Some(chg_idx) = preview.change_index {
        guard
            .vault
            .funding_address_book
            .mark_used(Bip84Chain::Change, chg_idx);
    }
    persist_vault_if_configured(guard).await?;

    let endpoint_override = custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
    let client = EsploraClient::new(WorkerFetchTransport, endpoint_override)?;

    match client.broadcast_tx(&signed.raw_hex, &signed.txid).await {
        Ok(outcome) => {
            if matches!(outcome, BroadcastOutcome::Ambiguous { .. }) {
                guard.vault.spend_locks.mark_ambiguous(&signed.txid);
            } else if let Some(ref old_txid) = norm_replaced {
                guard
                    .vault
                    .tx_history
                    .retain(|h| !(h.txid.eq_ignore_ascii_case(old_txid) && !h.confirmed));
            }
            guard.vault.record_local_broadcast_history(
                preview.wallet_mode,
                &signed.txid,
                preview.recipient_total_sats,
                signed.fee_sats,
                is_self,
                now_secs(),
            );
            persist_vault_if_configured(guard).await?;
            Ok(BtcWorkerResponse::BroadcastResult {
                signed,
                outcome,
                snapshot: build_snapshot(guard),
            })
        }
        Err(BtcError::BroadcastRejected(msg)) => {
            // Definitive mempool rejection -> release new lock and restore replaced RBF lock if any!
            guard.vault.spend_locks.release_tx(&signed.txid);
            if let Some(prev) = prev_replaced_lock {
                guard
                    .vault
                    .spend_locks
                    .entries
                    .insert(prev.txid.clone(), prev);
            }
            persist_vault_if_configured(guard).await?;
            Err(BtcError::BroadcastRejected(msg))
        }
        Err(other) => {
            guard.vault.spend_locks.mark_ambiguous(&signed.txid);
            guard.vault.record_local_broadcast_history(
                preview.wallet_mode,
                &signed.txid,
                preview.recipient_total_sats,
                signed.fee_sats,
                is_self,
                now_secs(),
            );
            persist_vault_if_configured(guard).await?;
            Err(other)
        }
    }
}

async fn dispatch_request(req: BtcWorkerRequest) -> BtcResult<BtcWorkerResponse> {
    match req {
        BtcWorkerRequest::InitFundingWallet {
            mnemonic,
            storage_key,
            custom_esplora_url,
        } => {
            let keys = Bip84WalletKeys::from_mnemonic(&mnemonic)?;
            let seed_vec = Zeroizing::new(keys.master_seed().to_vec());
            let loaded_vault = match idb_load_blob(&storage_key).await? {
                Some(blob) => BtcVaultState::open(seed_vec.as_slice(), VAULT_DOMAIN_TAG, &blob)
                    .unwrap_or_default(),
                None => BtcVaultState::default(),
            };

            let cell = state_cell();
            let mut guard = cell.lock().await;
            guard.storage_key = Some(storage_key);
            guard.vault_key_material = Some(seed_vec);
            guard.funding_keys = Some(keys);
            // Preserve NIP-BC state if already initialized in this worker session
            let existing_nipbc_pk = guard.vault.nipbc_pubkey_hex.clone();
            let existing_nipbc_addr = guard.vault.nipbc_address.clone();
            let existing_nipbc_utxos = guard.vault.nipbc_utxos.clone();
            guard.vault = loaded_vault;
            if guard.vault.nipbc_pubkey_hex.is_none() {
                guard.vault.nipbc_pubkey_hex = existing_nipbc_pk;
                guard.vault.nipbc_address = existing_nipbc_addr;
            }
            if guard.vault.nipbc_utxos.is_empty() && !existing_nipbc_utxos.is_empty() {
                guard.vault.nipbc_utxos = existing_nipbc_utxos;
            }
            if custom_esplora_url.is_some() {
                guard.vault.custom_esplora_url = custom_esplora_url;
            }
            guard.vault.apply_utxo_metadata();
            persist_vault_if_configured(&guard).await?;

            Ok(BtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        BtcWorkerRequest::InitNipbcWatchOnly {
            nostr_pubkey_hex,
            storage_key,
            custom_esplora_url,
        } => {
            let watch = NipBcTaprootWatchOnly::from_pubkey_hex(&nostr_pubkey_hex)?;
            let cell = state_cell();
            let mut guard = cell.lock().await;
            if guard.storage_key.is_none()
                && let Some(sk) = storage_key
            {
                let existing_blob = idb_load_blob(&sk).await.ok().flatten();
                let pub_bytes = watch.internal_pubkey.serialize();
                let outcome = open_nipbc_vault_preserving_metadata(
                    &pub_bytes,
                    None,
                    VAULT_DOMAIN_TAG,
                    existing_blob.as_deref(),
                );
                guard.vault = outcome.vault;
                if outcome.can_persist_to_slot {
                    guard.storage_key = Some(sk);
                    guard.vault_key_material = Some(outcome.canonical_key_material);
                }
            }
            guard.vault.nipbc_pubkey_hex = Some(watch.internal_pubkey_hex());
            guard.vault.nipbc_address = Some(watch.address().to_string());
            if custom_esplora_url.is_some() {
                guard.vault.custom_esplora_url = custom_esplora_url;
            }
            guard.nipbc_signer = Some(NipBcSignerMode::WatchOnly(watch));
            guard.vault.apply_utxo_metadata();
            persist_vault_if_configured(&guard).await?;

            Ok(BtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        BtcWorkerRequest::InitNipbcSigning {
            nostr_secret_key_hex,
            storage_key,
            custom_esplora_url,
        } => {
            let key = NipBcTaprootKey::from_nostr_secret_hex(&nostr_secret_key_hex)?;
            let cell = state_cell();
            let mut guard = cell.lock().await;
            if guard.storage_key.is_none()
                && let Some(sk) = storage_key
            {
                let existing_blob = idb_load_blob(&sk).await.ok().flatten();
                let pub_bytes = key.internal_pubkey().serialize();
                let outcome = open_nipbc_vault_preserving_metadata(
                    &pub_bytes,
                    Some(key.internal_secret_bytes()),
                    VAULT_DOMAIN_TAG,
                    existing_blob.as_deref(),
                );
                guard.vault = outcome.vault;
                if outcome.can_persist_to_slot {
                    guard.storage_key = Some(sk);
                    guard.vault_key_material = Some(outcome.canonical_key_material);
                }
            }
            guard.vault.nipbc_pubkey_hex = Some(key.watch_only().internal_pubkey_hex());
            guard.vault.nipbc_address = Some(key.address().to_string());
            if custom_esplora_url.is_some() {
                guard.vault.custom_esplora_url = custom_esplora_url;
            }
            guard.nipbc_signer = Some(NipBcSignerMode::LocalKey(key));
            guard.vault.apply_utxo_metadata();
            persist_vault_if_configured(&guard).await?;

            Ok(BtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        BtcWorkerRequest::SyncWallet {
            wallet_mode,
            custom_esplora_url,
            gap_limit,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            let state = &mut *guard;
            if custom_esplora_url.is_some() {
                state.vault.custom_esplora_url = custom_esplora_url;
            }
            let client = EsploraClient::new(
                WorkerFetchTransport,
                state.vault.custom_esplora_url.clone(),
            )?;

            let sync_funding = wallet_mode.is_none() || wallet_mode == Some(WalletMode::FundingKeySegwit);
            let sync_nipbc = wallet_mode.is_none() || wallet_mode == Some(WalletMode::NipBcTaproot);
            let mut all_seen_txs: Vec<EsploraTx> = Vec::new();

            if sync_funding && let Some(ref fk) = state.funding_keys {
                let disc = client
                    .discover_bip84_wallet(fk, gap_limit.unwrap_or(DEFAULT_GAP_LIMIT))
                    .await?;
                state.vault.funding_utxos = disc.utxos;
                state.vault.funding_address_book.next_receive_index = state
                    .vault
                    .funding_address_book
                    .next_receive_index
                    .max(disc.next_receive_index);
                state.vault.funding_address_book.next_change_index = state
                    .vault
                    .funding_address_book
                    .next_change_index
                    .max(disc.next_change_index);
                for pair in disc.used_indices {
                    state.vault.funding_address_book.used_address_indices.insert(pair);
                }
                for pair in disc.spent_indices {
                    state.vault.funding_address_book.spent_address_indices.insert(pair);
                }
                if disc.tip_height > state.vault.tip_height {
                    state.vault.tip_height = disc.tip_height;
                }

                let mut owned_scripts = HashSet::new();
                for idx in 0..state
                    .vault
                    .funding_address_book
                    .next_receive_index
                    .max(1)
                {
                    if let Ok(d) = fk.derive_address(Bip84Chain::External, idx) {
                        owned_scripts.insert(d.script_pubkey_hex.to_ascii_lowercase());
                    }
                }
                for idx in 0..state.vault.funding_address_book.next_change_index.max(1) {
                    if let Ok(d) = fk.derive_address(Bip84Chain::Change, idx) {
                        owned_scripts.insert(d.script_pubkey_hex.to_ascii_lowercase());
                    }
                }
                state.vault.merge_esplora_txs_into_history(
                    &disc.txs,
                    WalletMode::FundingKeySegwit,
                    &owned_scripts,
                );
                all_seen_txs.extend(disc.txs);
            }

            if sync_nipbc && let Some(ref signer) = state.nipbc_signer {
                let watch = signer.watch_only();
                let (utxos, txs, tip) = client.scan_nipbc_address(watch).await?;
                state.vault.nipbc_utxos = utxos;
                if tip > state.vault.tip_height {
                    state.vault.tip_height = tip;
                }
                let mut owned_scripts = HashSet::new();
                owned_scripts.insert(hex::encode(watch.script_pubkey().as_bytes()));
                state.vault.merge_esplora_txs_into_history(
                    &txs,
                    WalletMode::NipBcTaproot,
                    &owned_scripts,
                );
                all_seen_txs.extend(txs);
            }

            let seen_refs: Vec<&EsploraTx> = all_seen_txs.iter().collect();
            state.vault.reconcile_spend_locks(&seen_refs);

            let fee_estimates = client.fetch_fee_estimates().await.ok();
            state.vault.last_sync_secs = Some(now_secs());
            state.vault.apply_utxo_metadata();
            persist_vault_if_configured(state).await?;

            let snapshot = build_snapshot(state);
            Ok(BtcWorkerResponse::State {
                snapshot,
                fee_estimates,
            })
        }
        BtcWorkerRequest::GetState => {
            let cell = state_cell();
            let guard = cell.lock().await;
            Ok(BtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        BtcWorkerRequest::NextReceiveAddress { allocate } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            let idx = if allocate {
                guard.vault.funding_address_book.allocate_next_receive()
            } else {
                guard.vault.funding_address_book.peek_fresh_receive_index()
            };
            let fk = guard.funding_keys.as_ref().ok_or_else(|| {
                BtcError::InvalidArgument("Funding Key BTC wallet is not initialized".into())
            })?;
            let derived = fk.derive_address(Bip84Chain::External, idx)?;
            let reuse_warning = guard
                .vault
                .funding_address_book
                .check_reuse_warning(Bip84Chain::External, idx)
                .map(str::to_string);
            if allocate {
                persist_vault_if_configured(&guard).await?;
            }
            Ok(BtcWorkerResponse::Address {
                address: derived.address,
                index: idx,
                reuse_warning,
                snapshot: build_snapshot(&guard),
            })
        }
        BtcWorkerRequest::PreviewSend {
            wallet_mode,
            recipients,
            fee_rate_sat_vb,
            enable_rbf,
        }
        | BtcWorkerRequest::BuildUnsignedPsbt {
            wallet_mode,
            recipients,
            fee_rate_sat_vb,
            enable_rbf,
        } => {
            let cell = state_cell();
            let guard = cell.lock().await;
            let utxos = match wallet_mode {
                WalletMode::FundingKeySegwit => &guard.vault.funding_utxos,
                WalletMode::NipBcTaproot => &guard.vault.nipbc_utxos,
            };
            let chg_idx = guard.vault.funding_address_book.peek_fresh_change_index();
            let preview = build_send_plan(
                wallet_mode,
                utxos,
                &guard.vault.spend_locks,
                &recipients,
                fee_rate_sat_vb,
                enable_rbf,
                chg_idx,
                guard.funding_keys.as_ref(),
                guard.nipbc_signer.as_ref().map(NipBcSignerMode::watch_only),
                guard
                    .nipbc_signer
                    .as_ref()
                    .and_then(NipBcSignerMode::as_local_key),
            )?;
            Ok(BtcWorkerResponse::Preview {
                preview: Box::new(preview),
            })
        }
        BtcWorkerRequest::SignAndBroadcast {
            preview,
            custom_esplora_url,
            max_fee_sats,
            max_fee_rate_sat_vb,
            replaces_txid,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            sign_and_broadcast_preview_locked(
                &mut guard,
                &preview,
                custom_esplora_url,
                max_fee_sats,
                max_fee_rate_sat_vb,
                replaces_txid.as_deref(),
                false,
            )
            .await
        }
        BtcWorkerRequest::ExecuteSweepNipbcToFunding {
            preview,
            custom_esplora_url,
            max_fee_sats,
            max_fee_rate_sat_vb,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            sign_and_broadcast_preview_locked(
                &mut guard,
                &preview,
                custom_esplora_url,
                max_fee_sats,
                max_fee_rate_sat_vb,
                None,
                true,
            )
            .await
        }
        BtcWorkerRequest::FinalizeAndBroadcastPsbt {
            psbt_input,
            sign_locally,
            expected_unsigned_psbt,
            replaces_txid,
            custom_esplora_url,
            max_fee_sats,
            max_fee_rate_sat_vb,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            let decoded = decode_psbt_any(&psbt_input)?;
            let mut psbt = if let Some(ref expected_str) = expected_unsigned_psbt {
                let expected = decode_psbt_any(expected_str)?;
                combine_signed_psbt_with_expected(&decoded, &expected)?
            } else {
                decoded
            };
            let policy = make_policy(&guard, max_fee_sats, max_fee_rate_sat_vb);
            let summary = if sign_locally {
                sign_psbt(
                    &mut psbt,
                    guard.funding_keys.as_ref(),
                    guard
                        .nipbc_signer
                        .as_ref()
                        .and_then(NipBcSignerMode::as_local_key),
                    &policy,
                )?
            } else {
                inspect_and_verify_psbt(
                    &mut psbt,
                    guard.funding_keys.as_ref(),
                    guard.nipbc_signer.as_ref().map(NipBcSignerMode::watch_only),
                    &policy,
                )?
            };

            let wallet_mode = if summary
                .inputs
                .iter()
                .any(|i| matches!(i.verified_derivation, Some(UtxoDerivation::NipBcTaproot)))
            {
                WalletMode::NipBcTaproot
            } else {
                WalletMode::FundingKeySegwit
            };

            let tx = finalize_psbt(&mut psbt)?;
            let txid = tx.compute_txid().to_string();
            let vbytes = tx.vsize().max(1);
            let raw_hex = consensus_encode::serialize_hex(&tx);
            let spent_outpoints: Vec<String> = summary
                .inputs
                .iter()
                .map(|i| format!("{}:{}", i.txid.to_ascii_lowercase(), i.vout))
                .collect();

            let norm_replaced = replaces_txid
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let prev_replaced_lock = norm_replaced
                .as_deref()
                .and_then(|old| guard.vault.spend_locks.entries.get(old).cloned());

            let now = now_secs();
            if let Some(ref old_txid) = norm_replaced {
                guard.vault.spend_locks.replace_tx_lock(
                    old_txid,
                    &txid,
                    spent_outpoints.clone(),
                    now,
                )?;
            } else {
                guard
                    .vault
                    .spend_locks
                    .lock_outpoints(&txid, spent_outpoints.clone(), now)?;
            }
            for out in &summary.outputs {
                if let Some(VerifiedOutputDerivation::Bip84 {
                    chain: Bip84Chain::Change,
                    index,
                }) = out.verified_derivation
                {
                    guard
                        .vault
                        .funding_address_book
                        .mark_used(Bip84Chain::Change, index);
                }
            }
            persist_vault_if_configured(&guard).await?;

            let endpoint_override = custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
            let client = EsploraClient::new(WorkerFetchTransport, endpoint_override)?;
            let signed = SignedBtcTx {
                txid: txid.clone(),
                raw_hex: raw_hex.clone(),
                fee_sats: summary.fee_sats,
                vbytes,
                effective_fee_rate: (summary.fee_sats as f64) / (vbytes as f64),
                spent_outpoints,
            };
            match client.broadcast_tx(&raw_hex, &txid).await {
                Ok(outcome) => {
                    if matches!(outcome, BroadcastOutcome::Ambiguous { .. }) {
                        guard.vault.spend_locks.mark_ambiguous(&txid);
                    } else if let Some(ref old_txid) = norm_replaced {
                        guard.vault.tx_history.retain(|h| {
                            !(h.txid.eq_ignore_ascii_case(old_txid) && !h.confirmed)
                        });
                    }
                    let is_self = summary.external_spend_sats == 0;
                    guard.vault.record_local_broadcast_history(
                        wallet_mode,
                        &txid,
                        summary.external_spend_sats,
                        summary.fee_sats,
                        is_self,
                        now_secs(),
                    );
                    persist_vault_if_configured(&guard).await?;
                    Ok(BtcWorkerResponse::BroadcastResult {
                        signed,
                        outcome,
                        snapshot: build_snapshot(&guard),
                    })
                }
                Err(BtcError::BroadcastRejected(msg)) => {
                    guard.vault.spend_locks.release_tx(&txid);
                    if let Some(prev) = prev_replaced_lock {
                        guard
                            .vault
                            .spend_locks
                            .entries
                            .insert(prev.txid.clone(), prev);
                    }
                    persist_vault_if_configured(&guard).await?;
                    Err(BtcError::BroadcastRejected(msg))
                }
                Err(other) => {
                    guard.vault.spend_locks.mark_ambiguous(&txid);
                    persist_vault_if_configured(&guard).await?;
                    Err(other)
                }
            }
        }
        BtcWorkerRequest::PreviewSweepNipbcToFunding { fee_rate_sat_vb } => {
            let cell = state_cell();
            let guard = cell.lock().await;
            let fk = guard.funding_keys.as_ref().ok_or_else(|| {
                BtcError::InvalidArgument(
                    "Funding Key BTC wallet must be initialized to receive sweep".into(),
                )
            })?;
            let watch = guard
                .nipbc_signer
                .as_ref()
                .map(NipBcSignerMode::watch_only)
                .ok_or_else(|| {
                    BtcError::InvalidArgument("NIP-BC Taproot wallet is not initialized".into())
                })?;
            let dest_idx = guard.vault.funding_address_book.peek_fresh_receive_index();
            let dest_addr = fk.derive_address(Bip84Chain::External, dest_idx)?.address;
            let preview = build_sweep_plan(
                WalletMode::NipBcTaproot,
                &guard.vault.nipbc_utxos,
                &guard.vault.spend_locks,
                &dest_addr,
                fee_rate_sat_vb,
                Some(fk),
                Some(watch),
            )?;
            Ok(BtcWorkerResponse::Preview {
                preview: Box::new(preview),
            })
        }
        BtcWorkerRequest::BumpFeeRbf {
            original_tx_hex,
            original_inputs,
            wallet_mode,
            new_fee_rate_sat_vb,
            change_output_index,
            change_index,
            uses_silent_payment,
            sign_and_broadcast,
            custom_esplora_url,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            let extra_utxos: Vec<BtcUtxo> = match wallet_mode {
                WalletMode::FundingKeySegwit => &guard.vault.funding_utxos,
                WalletMode::NipBcTaproot => &guard.vault.nipbc_utxos,
            }
            .iter()
            .filter(|u| !u.frozen && !guard.vault.spend_locks.is_locked(&u.outpoint_key()))
            .cloned()
            .collect();
            let fallback_change_index = (wallet_mode == WalletMode::FundingKeySegwit)
                .then(|| guard.vault.funding_address_book.peek_fresh_change_index());
            let preview = build_rbf_bump(
                &original_tx_hex,
                &original_inputs,
                wallet_mode,
                new_fee_rate_sat_vb,
                change_output_index,
                change_index,
                fallback_change_index,
                uses_silent_payment,
                &extra_utxos,
                guard.funding_keys.as_ref(),
                guard.nipbc_signer.as_ref().map(NipBcSignerMode::watch_only),
            )?;
            if !sign_and_broadcast {
                return Ok(BtcWorkerResponse::Preview {
                    preview: Box::new(preview),
                });
            }
            let raw_orig = hex::decode(original_tx_hex.trim())
                .map_err(|e| BtcError::InvalidTransaction(format!("invalid original tx hex: {e}")))?;
            let orig_tx: Transaction = consensus_encode::deserialize(&raw_orig)
                .map_err(|e| BtcError::InvalidTransaction(format!("invalid original tx: {e}")))?;
            let orig_txid = orig_tx.compute_txid().to_string();
            let max_fee = Some(preview.fee_sats);
            sign_and_broadcast_preview_locked(
                &mut guard,
                &preview,
                custom_esplora_url,
                max_fee,
                None,
                Some(&orig_txid),
                false,
            )
            .await
        }
        BtcWorkerRequest::ReleaseSpendLock {
            txid,
            force,
            custom_esplora_url,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            let norm_txid = txid.trim().to_ascii_lowercase();
            let Some(entry) = guard.vault.spend_locks.entries.get(&norm_txid).cloned() else {
                return Ok(BtcWorkerResponse::State {
                    snapshot: build_snapshot(&guard),
                    fee_estimates: None,
                });
            };
            if !entry.ambiguous && !force {
                return Err(BtcError::UtxoLocked(
                    "Only ambiguous spend locks can be released manually; run Sync to reconcile normal pending transactions.".into(),
                ));
            }
            let endpoint_override =
                custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
            let client = EsploraClient::new(WorkerFetchTransport, endpoint_override)?;
            match client.check_tx_status(&norm_txid).await? {
                TxLookupStatus::Confirmed { .. } => {
                    guard.vault.spend_locks.release_tx(&norm_txid);
                    persist_vault_if_configured(&guard).await?;
                    Ok(BtcWorkerResponse::State {
                        snapshot: build_snapshot(&guard),
                        fee_estimates: None,
                    })
                }
                TxLookupStatus::InMempool => {
                    if let Some(lock_entry) = guard.vault.spend_locks.entries.get_mut(&norm_txid) {
                        lock_entry.ambiguous = false;
                    }
                    persist_vault_if_configured(&guard).await?;
                    Err(BtcError::UtxoLocked(
                        "Transaction is currently in the Bitcoin mempool (unconfirmed). Ambiguous flag cleared, but inputs stay locked until confirmed.".into(),
                    ))
                }
                TxLookupStatus::NotFound => {
                    let live_outpoints: HashSet<String> = guard
                        .vault
                        .funding_utxos
                        .iter()
                        .chain(guard.vault.nipbc_utxos.iter())
                        .map(BtcUtxo::outpoint_key)
                        .collect();
                    if !force
                        && !entry
                            .outpoints
                            .iter()
                            .all(|op| live_outpoints.contains(op))
                    {
                        return Err(BtcError::UtxoLocked(
                            "Transaction returned HTTP 404 on Esplora, but not all locked UTXOs appear unspent in the current snapshot. Run Sync first to verify UTXO status.".into(),
                        ));
                    }
                    guard.vault.spend_locks.release_tx(&norm_txid);
                    guard.vault.tx_history.retain(|h| {
                        !(h.txid.eq_ignore_ascii_case(&norm_txid) && !h.confirmed)
                    });
                    persist_vault_if_configured(&guard).await?;
                    Ok(BtcWorkerResponse::State {
                        snapshot: build_snapshot(&guard),
                        fee_estimates: None,
                    })
                }
            }
        }
        BtcWorkerRequest::ScanAndSweepLegacyMnemonic {
            mnemonic,
            fee_rate_sat_vb,
            execute,
            gap_limit,
            custom_esplora_url,
            max_fee_sats,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            let fk = guard.funding_keys.as_ref().ok_or_else(|| {
                BtcError::InvalidArgument(
                    "Active Funding Key BTC wallet must be initialized to receive a legacy sweep."
                        .into(),
                )
            })?;
            let dest_idx = guard.vault.funding_address_book.peek_fresh_receive_index();
            let dest_addr = fk.derive_address(Bip84Chain::External, dest_idx)?.address;
            let endpoint_override =
                custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
            let client = EsploraClient::new(WorkerFetchTransport, endpoint_override)?;
            let result = scan_and_sweep_legacy_mnemonic(
                &client,
                &mnemonic,
                &dest_addr,
                fee_rate_sat_vb,
                gap_limit.unwrap_or(DEFAULT_GAP_LIMIT),
                execute,
                max_fee_sats,
            )
            .await?;
            if execute && let Some(ref signed) = result.signed {
                guard
                    .vault
                    .funding_address_book
                    .mark_used(Bip84Chain::External, dest_idx);
                guard.vault.record_local_incoming_history(
                    WalletMode::FundingKeySegwit,
                    &signed.txid,
                    result.sweepable_sats,
                    signed.fee_sats,
                    now_secs(),
                );
                persist_vault_if_configured(&guard).await?;
            }
            Ok(BtcWorkerResponse::LegacySweepResult {
                result: Box::new(result),
                snapshot: build_snapshot(&guard),
            })
        }
        BtcWorkerRequest::SetUtxoFrozen { outpoint, frozen } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            guard.vault.set_utxo_frozen(&outpoint, frozen);
            persist_vault_if_configured(&guard).await?;
            Ok(BtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        BtcWorkerRequest::SetUtxoLabel { outpoint, label } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            guard.vault.set_utxo_label(&outpoint, label);
            persist_vault_if_configured(&guard).await?;
            Ok(BtcWorkerResponse::State {
                snapshot: build_snapshot(&guard),
                fee_estimates: None,
            })
        }
        BtcWorkerRequest::VerifyOnchainZapTx {
            txid,
            recipient_pubkey_hex,
            min_sats,
            custom_esplora_url,
        } => {
            let spk = derive_nostr_taproot_script_pubkey(&recipient_pubkey_hex)?;
            let spk_hex = hex::encode(spk);
            let endpoint_override = if custom_esplora_url.is_some() {
                custom_esplora_url
            } else {
                let cell = state_cell();
                let guard = cell.lock().await;
                guard.vault.custom_esplora_url.clone()
            };
            let client = EsploraClient::new(WorkerFetchTransport, endpoint_override)?;
            let verification = client
                .verify_onchain_zap_tx(&txid, &spk_hex, min_sats)
                .await?;
            Ok(BtcWorkerResponse::ZapVerification { verification })
        }
        BtcWorkerRequest::WipeVault {
            storage_key,
            storage_prefix,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            if let Some(prefix) = storage_prefix {
                idb_delete_prefix(&prefix).await?;
            }
            if let Some(key) = storage_key.or_else(|| guard.storage_key.clone()) {
                idb_delete_blob(&key).await?;
            }
            *guard = WorkerBtcState::default();
            Ok(BtcWorkerResponse::Wiped)
        }
    }
}
