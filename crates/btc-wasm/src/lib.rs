//! Lazy-loaded Web Worker WASM sidecar for `nostr.blue` Dual Bitcoin L1
//! (Funding Key BIP-84 Native SegWit v0 + NIP-BC BIP-341 Taproot + BIP-352 Silent Payments).
//!
//! Runs strictly inside `/btc-worker.js` so initial Web load pays 0 KB for `nostrblue-btc`
//! and HD discovery, PSBT verification/signing, Silent Payments ECDH, and Esplora REST
//! synchronization stay completely off the main UI thread.

use std::cell::RefCell;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use bitcoin::consensus::encode as consensus_encode;
use js_sys::{Function, Promise};
use nostrblue_btc::{
    build_rbf_bump, build_send_plan, build_sweep_plan, decode_psbt_any,
    derive_nostr_taproot_script_pubkey, finalize_psbt, inspect_and_verify_psbt,
    sign_and_finalize_send_plan, sign_psbt, Bip84Chain, Bip84WalletKeys, BroadcastOutcome,
    BtcError, BtcResult, BtcUtxo, BtcVaultState, EsploraClient, EsploraHttpTransport,
    FeeRateEstimates, NipBcSignerMode, NipBcTaprootKey, NipBcTaprootWatchOnly,
    OnchainZapVerification, PsbtVerifyPolicy, SendPlanPreview, SendRecipient, SignedBtcTx,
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
    emit_event: Function,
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

fn emit_worker_event(event: &serde_json::Value) {
    let Ok(json) = serde_json::to_string(event) else {
        return;
    };
    HOST.with(|c| {
        if let Some(h) = c.borrow().as_ref() {
            let _ = h.emit_event.call1(&JsValue::NULL, &JsValue::from_str(&json));
        }
    });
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
        sign_and_broadcast: bool,
        #[serde(default)]
        custom_esplora_url: Option<String>,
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
    emit_event: Function,
    idb_load: Function,
    idb_save: Function,
    idb_delete: Function,
    idb_delete_prefix: Function,
    esplora_fetch: Function,
) {
    console_error_panic_hook::set_once();
    HOST.with(|c| {
        *c.borrow_mut() = Some(HostCallbacks {
            emit_event,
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
                let key_mat = Zeroizing::new(watch.internal_pubkey.serialize().to_vec());
                if let Ok(Some(blob)) = idb_load_blob(&sk).await
                    && let Ok(v) = BtcVaultState::open(key_mat.as_slice(), VAULT_DOMAIN_TAG, &blob)
                {
                    guard.vault = v;
                }
                guard.storage_key = Some(sk);
                guard.vault_key_material = Some(key_mat);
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
                let key_mat = Zeroizing::new(key.internal_secret_bytes().to_vec());
                if let Ok(Some(blob)) = idb_load_blob(&sk).await
                    && let Ok(v) = BtcVaultState::open(key_mat.as_slice(), VAULT_DOMAIN_TAG, &blob)
                {
                    guard.vault = v;
                }
                guard.storage_key = Some(sk);
                guard.vault_key_material = Some(key_mat);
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
            if custom_esplora_url.is_some() {
                guard.vault.custom_esplora_url = custom_esplora_url;
            }
            let client = EsploraClient::new(
                WorkerFetchTransport,
                guard.vault.custom_esplora_url.clone(),
            )?;

            let sync_funding = wallet_mode.is_none() || wallet_mode == Some(WalletMode::FundingKeySegwit);
            let sync_nipbc = wallet_mode.is_none() || wallet_mode == Some(WalletMode::NipBcTaproot);

            if sync_funding && let Some(ref fk) = guard.funding_keys {
                let disc = client
                    .discover_bip84_wallet(fk, gap_limit.unwrap_or(DEFAULT_GAP_LIMIT))
                    .await?;
                guard.vault.funding_utxos = disc.utxos;
                guard.vault.funding_address_book.next_receive_index = guard
                    .vault
                    .funding_address_book
                    .next_receive_index
                    .max(disc.next_receive_index);
                guard.vault.funding_address_book.next_change_index = guard
                    .vault
                    .funding_address_book
                    .next_change_index
                    .max(disc.next_change_index);
                for pair in disc.used_indices {
                    guard.vault.funding_address_book.used_address_indices.insert(pair);
                }
                for pair in disc.spent_indices {
                    guard.vault.funding_address_book.spent_address_indices.insert(pair);
                }
                if disc.tip_height > guard.vault.tip_height {
                    guard.vault.tip_height = disc.tip_height;
                }
            }

            if sync_nipbc && let Some(ref signer) = guard.nipbc_signer {
                let (utxos, _txs, tip) = client.scan_nipbc_address(signer.watch_only()).await?;
                guard.vault.nipbc_utxos = utxos;
                if tip > guard.vault.tip_height {
                    guard.vault.tip_height = tip;
                }
            }

            let fee_estimates = client.fetch_fee_estimates().await.ok();
            guard.vault.last_sync_secs = Some(now_secs());
            guard.vault.apply_utxo_metadata();
            persist_vault_if_configured(&guard).await?;

            let snapshot = build_snapshot(&guard);
            emit_worker_event(&serde_json::json!({
                "type": "synced",
                "tip_height": snapshot.vault.tip_height,
                "funding_confirmed_sats": snapshot.funding_confirmed_sats,
                "nipbc_confirmed_sats": snapshot.nipbc_confirmed_sats,
            }));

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
        }
        | BtcWorkerRequest::ExecuteSweepNipbcToFunding {
            preview,
            custom_esplora_url,
            max_fee_sats,
            max_fee_rate_sat_vb,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            let policy = make_policy(&guard, max_fee_sats, max_fee_rate_sat_vb);
            let signed = sign_and_finalize_send_plan(
                &preview,
                guard.funding_keys.as_ref(),
                guard
                    .nipbc_signer
                    .as_ref()
                    .and_then(NipBcSignerMode::as_local_key),
                &policy,
            )?;

            // Write-ahead spend lock BEFORE network broadcast!
            let now = now_secs();
            guard
                .vault
                .spend_locks
                .lock_outpoints(&signed.txid, signed.spent_outpoints.clone(), now)?;
            if let Some(chg_idx) = preview.change_index {
                guard
                    .vault
                    .funding_address_book
                    .mark_used(Bip84Chain::Change, chg_idx);
            }
            persist_vault_if_configured(&guard).await?;

            let endpoint_override = custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
            let client = EsploraClient::new(WorkerFetchTransport, endpoint_override)?;

            match client.broadcast_tx(&signed.raw_hex, &signed.txid).await {
                Ok(outcome) => {
                    if matches!(outcome, BroadcastOutcome::Ambiguous { .. }) {
                        guard.vault.spend_locks.mark_ambiguous(&signed.txid);
                    }
                    persist_vault_if_configured(&guard).await?;
                    Ok(BtcWorkerResponse::BroadcastResult {
                        signed,
                        outcome,
                        snapshot: build_snapshot(&guard),
                    })
                }
                Err(BtcError::BroadcastRejected(msg)) => {
                    // Definitive mempool rejection -> safe to release write-ahead spend lock!
                    guard.vault.spend_locks.release_tx(&signed.txid);
                    persist_vault_if_configured(&guard).await?;
                    Err(BtcError::BroadcastRejected(msg))
                }
                Err(other) => {
                    guard.vault.spend_locks.mark_ambiguous(&signed.txid);
                    persist_vault_if_configured(&guard).await?;
                    Err(other)
                }
            }
        }
        BtcWorkerRequest::FinalizeAndBroadcastPsbt {
            psbt_input,
            sign_locally,
            custom_esplora_url,
            max_fee_sats,
            max_fee_rate_sat_vb,
        } => {
            let cell = state_cell();
            let mut guard = cell.lock().await;
            let mut psbt = decode_psbt_any(&psbt_input)?;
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

            let tx = finalize_psbt(&mut psbt)?;
            let txid = tx.compute_txid().to_string();
            let vbytes = tx.vsize().max(1);
            let raw_hex = consensus_encode::serialize_hex(&tx);
            let spent_outpoints: Vec<String> = summary
                .inputs
                .iter()
                .map(|i| format!("{}:{}", i.txid.to_ascii_lowercase(), i.vout))
                .collect();

            guard
                .vault
                .spend_locks
                .lock_outpoints(&txid, spent_outpoints.clone(), now_secs())?;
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
                    }
                    persist_vault_if_configured(&guard).await?;
                    Ok(BtcWorkerResponse::BroadcastResult {
                        signed,
                        outcome,
                        snapshot: build_snapshot(&guard),
                    })
                }
                Err(BtcError::BroadcastRejected(msg)) => {
                    guard.vault.spend_locks.release_tx(&txid);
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
            sign_and_broadcast,
            custom_esplora_url,
        } => {
            let cell = state_cell();
            let guard = cell.lock().await;
            let extra_utxos: Vec<BtcUtxo> = match wallet_mode {
                WalletMode::FundingKeySegwit => guard.vault.funding_utxos.clone(),
                WalletMode::NipBcTaproot => guard.vault.nipbc_utxos.clone(),
            };
            let preview = build_rbf_bump(
                &original_tx_hex,
                &original_inputs,
                wallet_mode,
                new_fee_rate_sat_vb,
                change_output_index,
                change_index,
                &extra_utxos,
                guard.funding_keys.as_ref(),
                guard.nipbc_signer.as_ref().map(NipBcSignerMode::watch_only),
            )?;
            if !sign_and_broadcast {
                return Ok(BtcWorkerResponse::Preview {
                    preview: Box::new(preview),
                });
            }
            let policy = make_policy(&guard, None, None);
            let signed = sign_and_finalize_send_plan(
                &preview,
                guard.funding_keys.as_ref(),
                guard
                    .nipbc_signer
                    .as_ref()
                    .and_then(NipBcSignerMode::as_local_key),
                &policy,
            )?;
            let endpoint_override = custom_esplora_url.or_else(|| guard.vault.custom_esplora_url.clone());
            let client = EsploraClient::new(WorkerFetchTransport, endpoint_override)?;
            let outcome = client.broadcast_tx(&signed.raw_hex, &signed.txid).await?;
            persist_vault_if_configured(&guard).await?;
            Ok(BtcWorkerResponse::BroadcastResult {
                signed,
                outcome,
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
